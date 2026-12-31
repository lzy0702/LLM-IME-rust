#!/usr/bin/env python3
"""Synthetic-set tests + negative control for analyze-gui-latency.py.

M20 R2 review F1/F2: phase stats and shares must come from ONE outcome set
(current-only; cancelled separate), per-chain share p50 as the time-weighted
complement, tail focus (>100ms current chains, worker-dominated count), and
the anomaly key must be setcontent_to_showat (the old set_content key never
existed and flagged every current chain).

Hand-computed fixture (nearest-rank percentiles, rank = ceil(q*n)):
  current chains: g1 total=20000 worker=10000; g2 total=100001 worker=90000;
                  g3 total=5000 worker=2500 (setcontent_to_showat MISSING);
                  g5 total=8000 worker=4000 (posted_to_dispatch=-1)
  cancelled:      g4 worker=30000, no keydown_to_enddraw
  current worker sorted [2500,4000,10000,90000] n=4 -> p50 idx1 = 4000
  current total sorted [5000,8000,20000,100001] -> p50 = 8000
  share = 4000/8000 = 50.0%
  all-set worker sorted [2500,4000,10000,30000,90000] n=5 -> p50 = 10000
  per-chain worker shares [0.5,0.5,0.5,0.9] -> p50 = 0.5
  tail: >100ms = g2 only, worker-dominated (180000 > 100000)

Run: python test-analyze-gui-latency.py   (exit 0 = all assertions pass)
"""

import importlib.util
import os
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location(
    "analyze_gui_latency", os.path.join(HERE, "analyze-gui-latency.py"))
az = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(az)

FAILURES = []


def check(name, got, want):
    if got == want:
        print("PASS %s: %r" % (name, got))
    else:
        FAILURES.append(name)
        print("FAIL %s: got=%r want=%r" % (name, got, want))


def chain_line(generation, outcome, total, worker, setcontent=True):
    values = {
        "scope": "1",
        "generation": str(generation),
        "outcome": outcome,
        "unit": "us",
        "pid": "44396",
        "keydown_to_enqueue": "55",
        "enqueue_to_worker": "8",
        "worker_round_trip": str(worker),
        "worker_to_posted": "1",
        "posted_to_dispatch": "-1" if generation == 5 else "31",
        "dispatch_to_setcontent": "12",
        "showat_to_firstpaint": "2677",
        "firstpaint_to_enddraw": "738",
    }
    if outcome == "current" and setcontent:
        values["setcontent_to_showat"] = "668"
    if total is not None:
        values["keydown_to_enddraw"] = str(total)
    body = " ".join("%s=%s" % item for item in values.items())
    return "LLM IME latency chain " + body


LINES = [
    "LLM IME latency dump id=1 events=10 retained_events=0 open=0 "
    "evicted_raw=0 late_terminal=0",
    chain_line(1, "current", 20000, 10000),
    chain_line(2, "current", 100001, 90000),
    chain_line(3, "current", 5000, 2500, setcontent=False),
    chain_line(4, "cancelled", None, 30000),
    chain_line(5, "current", 8000, 4000),
    "LLM IME latency summary unit=us chains=5 open=0 evicted_raw=0 "
    "outcome current=4 cancelled=1",
]

with tempfile.NamedTemporaryFile(
    "w", suffix=".log", delete=False, encoding="utf-8"
) as handle:
    handle.write("\n".join(LINES) + "\n")
    tmp_path = handle.name

try:
    dumps = az.parse_logs([tmp_path])
    seen, dup = az.pool_chains(dumps)
    pooled = az.compute(seen)
    anom = az.anomalies(seen)
    md = az.markdown(dumps, pooled, dup, anom, {})

    check("pooled chain_count", pooled["chain_count"], 5)
    check("duplicates", len(dup), 0)
    check("outcomes current", pooled["outcomes"].get("current"), 4)
    check("outcomes cancelled", pooled["outcomes"].get("cancelled"), 1)

    cur_worker = pooled["phases_current"]["worker_round_trip"]
    check("current worker n", cur_worker["n"], 4)
    check("current worker p50", cur_worker["p50"], 4000)
    check("current worker p95", cur_worker["p95"], 90000)
    check("current worker p99", cur_worker["p99"], 90000)
    check("current worker max", cur_worker["max"], 90000)

    cur_total = pooled["phases_current"]["keydown_to_enddraw"]
    check("current total n", cur_total["n"], 4)
    check("current total p50", cur_total["p50"], 8000)
    check("current total p99", cur_total["p99"], 100001)

    all_worker = pooled["phases_all"]["worker_round_trip"]
    check("all-set worker p50 (mixed reference)", all_worker["p50"], 10000)

    check("per-chain worker share p50",
          pooled["per_chain_worker_share_current"]["p50"], 0.5)

    tail = pooled["tail_current_over_100ms"]
    check("tail n", tail["n"], 1)
    check("tail worker-dominated", tail["worker_dominated"], 1)
    check("tail top1 generation", tail["top5"][0]["generation"], "2")

    by_gen = {}
    for item in anom:
        gen = item["key"][2]
        by_gen.setdefault(gen, []).extend(item["notes"])
    check("g1 unflagged (negative control: old set_content key)",
          by_gen.get("1"), None)
    check("g2 unflagged (negative control)", by_gen.get("2"), None)
    check("g3 missing-setcontent flag",
          by_gen.get("3"), ["current without setcontent_to_showat"])
    check("g4 cancelled facts",
          sorted(by_gen.get("4", [])),
          sorted(["outcome=cancelled", "no keydown_to_enddraw"]))
    check("g5 negative phase flag",
          by_gen.get("5"), ["negative posted_to_dispatch=-1"])

    check("md current-only header",
          "current-only terminal chains" in md, True)
    check("md share column",
          "share_of_keydown_to_enddraw_p50" in md, True)
    check("md per-chain share column", "per_chain_share_p50" in md, True)
    check("md cancelled section", "## Cancelled chains" in md, True)
    check("md tail section", "## Tail focus" in md, True)
    check("md 50.0% share", "50.0%" in md, True)
    check("md per-chain share row", "0.5" in md, True)
finally:
    os.unlink(tmp_path)

if FAILURES:
    print("FAILURES=%d: %s" % (len(FAILURES), ", ".join(FAILURES)))
    sys.exit(1)
print("ALL ASSERTIONS PASSED")
sys.exit(0)