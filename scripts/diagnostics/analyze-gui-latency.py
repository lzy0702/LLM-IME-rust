#!/usr/bin/env python3
"""Parse LLM IME latency dump reports from a frontend.log and pool the
per-generation chain phases into p50/p95/max statistics.

Line grammar (WriteDiagnostic prefixes each line with a UTC timestamp):
  <ts> LLM IME latency dump id=N events=N retained_events=N open=N
         evicted_raw=N late_terminal=N
  <ts> LLM IME latency chain scope=N generation=N outcome=<o>
         [result_render=1] [repaints=N] [loading=N] unit=us pid=N
         tidUI=N tidWorker=N [phase=us]... [commitwait=N fresh=0|1]
  <ts> LLM IME latency summary unit=us chains=N open=N evicted_raw=N
         outcome current=N stale=N cancelled=N error=N
  <ts> LLM IME latency phase <name> n=N p50=N p95=N max=N [fresh=N timeout=N]

Percentiles mirror LatencyTrace::NearestRankPercentile: rank = ceil(q*n),
index = min(n-1, rank-1) over the ascending-sorted values.

Usage:
  analyze-gui-latency.py LOG [LOG ...] [--json OUT.json] [--md OUT.md]
      [--label dump_id:Name,...]
"""

import argparse
import json
import math
import re
import sys
from collections import Counter, defaultdict

TS_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z ")
KV_RE = re.compile(r"(\w+)=([^\s]+)")

PHASES = [
    "keydown_to_enqueue",
    "enqueue_to_worker",
    "worker_round_trip",
    "worker_to_posted",
    "posted_to_dispatch",
    "dispatch_to_setcontent",
    "setcontent_to_showat",
    "showat_to_firstpaint",
    "firstpaint_to_enddraw",
    "keydown_to_enddraw",
]
OUTCOMES = ("open", "current", "stale", "cancelled", "error")


def nearest_rank(values, quantile):
    values = sorted(values)
    n = len(values)
    if n == 0:
        return None
    rank = math.ceil(quantile * n)
    return values[min(n - 1, rank - 1)]


def stats(values):
    return {
        "n": len(values),
        "p50": nearest_rank(values, 0.5),
        "p95": nearest_rank(values, 0.95),
        "p99": nearest_rank(values, 0.99),
        "max": max(values) if values else None,
        "min": min(values) if values else None,
    }


def parse_kv(text):
    return {k: v for k, v in KV_RE.findall(text)}


def parse_logs(paths):
    dumps = []  # list of dicts: header kv + chains + summary + phases
    current = None
    for path in paths:
        with open(path, encoding="utf-8", errors="replace") as handle:
            for raw in handle:
                line = raw.rstrip("\r\n")
                line = TS_RE.sub("", line)
                if not line.startswith("LLM IME latency "):
                    continue
                body = line[len("LLM IME latency ") :]
                kind, _, rest = body.partition(" ")
                if kind == "dump":
                    kv = parse_kv(rest)
                    current = {
                        "file": path,
                        "header": kv,
                        "chains": [],
                        "summary": None,
                        "phases": [],
                    }
                    dumps.append(current)
                elif current is None:
                    continue
                elif kind == "chain":
                    current["chains"].append(parse_kv(rest))
                elif kind == "summary":
                    current["summary"] = parse_kv(rest)
                elif kind == "phase":
                    kv = parse_kv(rest)
                    current["phases"].append(kv)
    return dumps


def pool_chains(dumps):
    """Unique (pid, scope, generation) terminal chains across dumps."""
    seen = {}
    duplicates = []
    for dump in dumps:
        dump_id = dump["header"].get("id")
        for chain in dump["chains"]:
            key = (
                chain.get("pid"),
                chain.get("scope"),
                chain.get("generation"),
            )
            if key in seen:
                duplicates.append({"dump_id": dump_id, "key": key})
            else:
                seen[key] = {"dump_id": dump_id, "chain": chain}
    return seen, duplicates


def chain_phase_values(chain, phase):
    value = chain.get(phase)
    if value is None:
        return None
    try:
        return int(value)
    except ValueError:
        return None


def compute(chains_by_key):
    chains = [entry["chain"] for entry in chains_by_key.values()]
    # R2 review F1: phases and shares must come from ONE outcome set -
    # current-only (the chains carrying keydown_to_enddraw); cancelled is
    # reported separately, never mixed into the current medians/shares.
    current = [c for c in chains if c.get("outcome") == "current"]
    cancelled = [c for c in chains if c.get("outcome") == "cancelled"]

    def phase_stats(pool):
        out = {}
        for phase in PHASES:
            values = [
                v
                for v in (chain_phase_values(c, phase) for c in pool)
                if v is not None
            ]
            out[phase] = stats(values)
        return out

    result = {
        "chain_count": len(chains),
        "outcomes": Counter(c.get("outcome") for c in chains),
        "repaint_chains": sum(1 for c in chains if c.get("repaints")),
        "loading_chains": sum(1 for c in chains if "loading" in c),
        "result_render_chains": sum(1 for c in chains if c.get("result_render")),
        "phases_all": phase_stats(chains),
        "phases_current": phase_stats(current),
        "phases_cancelled": phase_stats(cancelled),
        "commitwait": stats(
            [
                int(c["commitwait"])
                for c in chains
                if c.get("commitwait") is not None
            ]
        ),
        "commitwait_fresh": sum(
            1 for c in chains if c.get("commitwait") is not None and c.get("fresh") == "1"
        ),
        "commitwait_timeout": sum(
            1
            for c in chains
            if c.get("commitwait") is not None and c.get("fresh") == "0"
        ),
    }
    # Per-chain shares (same-chain denominator): worker share and the
    # per-phase median of phase/total ratios - the time-weighted complement
    # to the p50-of-phase shares.
    def chain_ratios(pool, phase):
        vals = []
        for c in pool:
            total = chain_phase_values(c, "keydown_to_enddraw")
            v = chain_phase_values(c, phase)
            if total and v is not None and total > 0:
                vals.append(round(v / total, 6))
        return vals

    result["per_chain_worker_share_current"] = stats(
        chain_ratios(current, "worker_round_trip")
    )
    result["per_chain_share_current_p50"] = {
        phase: (stats(chain_ratios(current, phase))["p50"]) for phase in PHASES
    }
    # Tail focus for peak-shaving direction: current chains over 100ms and
    # how many are worker-dominated (worker > half of total).
    over100 = [
        c
        for c in current
        if (chain_phase_values(c, "keydown_to_enddraw") or 0) > 100000
    ]
    dominated = [
        c
        for c in over100
        if (chain_phase_values(c, "worker_round_trip") or 0) * 2
        > (chain_phase_values(c, "keydown_to_enddraw") or 0)
    ]
    result["tail_current_over_100ms"] = {
        "n": len(over100),
        "worker_dominated": len(dominated),
        "top5": sorted(
            (
                {
                    "generation": c.get("generation"),
                    "total": chain_phase_values(c, "keydown_to_enddraw"),
                    "worker": chain_phase_values(c, "worker_round_trip"),
                }
                for c in over100
            ),
            key=lambda item: -(item["total"] or 0),
        )[:5],
    }
    return result


def anomalies(chains_by_key):
    out = []
    for key, entry in sorted(chains_by_key.items()):
        chain = entry["chain"]
        notes = []
        outcome = chain.get("outcome")
        if outcome != "current":
            notes.append(f"outcome={outcome}")
        if chain.get("repaints"):
            notes.append(f"repaints={chain['repaints']}")
        if "keydown_to_enddraw" not in chain:
            notes.append("no keydown_to_enddraw")
        # R2 review F2: the chain-line field is setcontent_to_showat (the
        # old set_content key never existed and flagged every current chain).
        if "setcontent_to_showat" not in chain and outcome == "current":
            notes.append("current without setcontent_to_showat")
        for phase in PHASES:
            value = chain_phase_values(chain, phase)
            if value is not None and value < 0:
                notes.append(f"negative {phase}={value}")
        if notes:
            out.append({"key": list(key), "dump_id": entry["dump_id"], "notes": notes})
    return out


def markdown(dumps, pooled, dup, anom, labels):
    lines = []
    lines.append("# GUI latency dump analysis")
    lines.append("")
    lines.append("## Dump reports")
    lines.append("")
    lines.append(
        "| dump_id | file | events | retained | open | evicted_raw | late_terminal | chains | summary chains |"
    )
    lines.append("|---|---|---|---|---|---|---|---|---|")
    for dump in dumps:
        header = dump["header"]
        summary = dump["summary"] or {}
        lines.append(
            "| {id} | {file} | {events} | {retained} | {open} | {evicted} | {late} | {nchains} | {sumchains} |".format(
                id=header.get("id"),
                file=dump["file"].replace("\\", "/").split("/")[-1],
                events=header.get("events"),
                retained=header.get("retained_events"),
                open=header.get("open"),
                evicted=header.get("evicted_raw"),
                late=header.get("late_terminal"),
                nchains=len(dump["chains"]),
                sumchains=summary.get("chains"),
            )
        )
    lines.append("")
    lines.append("## Pooled phase statistics (current-only terminal chains, us)")
    lines.append("")
    lines.append(
        "| phase | n | p50 | p95 | p99 | max | share_of_keydown_to_enddraw_p50 | per_chain_share_p50 |"
    )
    lines.append("|---|---|---|---|---|---|---|---|")
    total = pooled["phases_current"]["keydown_to_enddraw"]["p50"]
    for phase in PHASES:
        st = pooled["phases_current"][phase]
        share = ""
        if total and st["p50"] is not None:
            share = f"{100.0 * st['p50'] / total:.1f}%"
        per_chain = pooled["per_chain_share_current_p50"].get(phase)
        per_chain_s = f"{100.0 * per_chain:.1f}%" if per_chain is not None else ""
        lines.append(
            f"| {phase} | {st['n']} | {st['p50']} | {st['p95']} | {st['p99']} | "
            f"{st['max']} | {share} | {per_chain_s} |"
        )
    cw = pooled["commitwait"]
    lines.append(
        f"| commit_wait (policy) | {cw['n']} | {cw['p50']} | {cw['p95']} | {cw['p99']} | "
        f"{cw['max']} | fresh={pooled['commitwait_fresh']} "
        f"timeout={pooled['commitwait_timeout']} | |"
    )
    worker_share = pooled["per_chain_worker_share_current"]
    lines.append("")
    lines.append(
        f"- per-chain worker/total share (current): n={worker_share['n']} "
        f"p50={worker_share['p50']} p95={worker_share['p95']} max={worker_share['max']}"
    )
    lines.append("")
    lines.append("## Outcomes")
    lines.append("")
    lines.append(f"- chains pooled: {pooled['chain_count']}")
    for outcome in OUTCOMES:
        count = pooled["outcomes"].get(outcome, 0)
        if count:
            lines.append(f"- outcome {outcome}: {count}")
    lines.append(f"- result_render chains: {pooled['result_render_chains']}")
    lines.append(f"- loading chains: {pooled['loading_chains']}")
    lines.append(f"- chains with repaints: {pooled['repaint_chains']}")
    if pooled["outcomes"].get("cancelled"):
        lines.append("")
        lines.append("## Cancelled chains (separate set, us)")
        lines.append("")
        lines.append("| phase | n | p50 | p95 | p99 | max |")
        lines.append("|---|---|---|---|---|---|")
        for phase in PHASES:
            st = pooled["phases_cancelled"][phase]
            lines.append(
                f"| {phase} | {st['n']} | {st['p50']} | {st['p95']} | {st['p99']} | {st['max']} |"
            )
    tail = pooled.get("tail_current_over_100ms") or {}
    if tail.get("n"):
        lines.append("")
        lines.append("## Tail focus (current chains, peak-shaving direction)")
        lines.append("")
        lines.append(
            f"- current chains with keydown_to_enddraw > 100ms: {tail['n']} "
            f"(worker-dominated: {tail['worker_dominated']})"
        )
        for item in tail.get("top5", []):
            lines.append(
                f"- gen={item['generation']} total={item['total']}us worker={item['worker']}us"
            )
    if dup:
        lines.append(f"- duplicate (pid,scope,generation) across dumps: {len(dup)}")
    if labels:
        lines.append("")
        lines.append("## Dump labels")
        lines.append("")
        for dump_id, label in sorted(labels.items()):
            lines.append(f"- dump {dump_id}: {label}")
    if anom:
        lines.append("")
        lines.append("## Anomaly chains")
        lines.append("")
        for item in anom:
            lines.append(f"- key={item['key']} dump_id={item['dump_id']}: {', '.join(item['notes'])}")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", nargs="+")
    parser.add_argument("--json", dest="json_out")
    parser.add_argument("--md", dest="md_out")
    parser.add_argument(
        "--label",
        default="",
        help="comma-separated dump_id:Name pairs for scenario segmentation",
    )
    args = parser.parse_args()

    dumps = parse_logs(args.logs)
    if not dumps:
        print("no 'LLM IME latency' lines found", file=sys.stderr)
        return 1
    seen, dup = pool_chains(dumps)
    pooled = compute(seen)
    anom = anomalies(seen)
    labels = {}
    if args.label:
        for pair in args.label.split(","):
            dump_id, _, name = pair.partition(":")
            labels[dump_id] = name
    pooled["outcomes"] = dict(pooled["outcomes"])

    report = markdown(dumps, pooled, dup, anom, labels)
    if args.md_out:
        with open(args.md_out, "w", encoding="utf-8") as handle:
            handle.write(report)
    else:
        print(report)

    payload = {
        "dumps": [
            {
                "header": d["header"],
                "summary": d["summary"],
                "chain_count": len(d["chains"]),
                "phase_lines": d["phases"],
            }
            for d in dumps
        ],
        "pooled": pooled,
        "duplicates": dup,
        "anomalies": anom,
        "labels": labels,
    }
    if args.json_out:
        with open(args.json_out, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, indent=1, ensure_ascii=False)
    return 0


if __name__ == "__main__":
    sys.exit(main())