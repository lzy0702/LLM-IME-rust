#!/usr/bin/env python3
"""Compare the old/new memory+latency A/B runs produced by run-memload.ps1.

Usage: python compare.py <workdir> <old-label> <new-label>

Reads requests-<label>.csv, sampler-<label>.csv and engine-<label>.csv from
<workdir> and writes compare-<old>-vs-<new>.md / .json next to them.
Memory analysis distinguishes allocator/cache high-water (flat slope, stable
plateau) from a continuing leak (persistent positive slope, no plateau).
"""
import csv
import json
import os
import re
import sys


def load_csv(path):
    if not os.path.exists(path):
        return None
    with open(path, newline="", encoding="utf-8", errors="replace") as fh:
        return list(csv.DictReader(fh))


def fnum(row, key, default=-1.0):
    try:
        return float(row[key])
    except (KeyError, TypeError, ValueError):
        return default


def percentile(values, pct):
    if not values:
        return 0.0
    v = sorted(values)
    idx = min(len(v) - 1, int(round(pct / 100.0 * (len(v) - 1))))
    return v[idx]


def slope_per_min(xs, ys):
    """Least-squares slope in units-per-minute."""
    n = len(xs)
    if n < 3:
        return 0.0
    mx = sum(xs) / n
    my = sum(ys) / n
    num = sum((x - mx) * (y - my) for x, y in zip(xs, ys))
    den = sum((x - mx) ** 2 for x in xs)
    if den == 0:
        return 0.0
    return num / den * 60000.0  # xs are ms


def segment_stats(samples, skip_frac=0.15):
    """samples: [(epoch_ms, value)] -> high-water/leak indicators."""
    if len(samples) < 5:
        return {"n": len(samples)}
    samples = sorted(samples)
    cut = int(len(samples) * skip_frac)
    fit = samples[cut:] if len(samples) - cut >= 3 else samples
    xs = [s[0] for s in fit]
    ys = [s[1] for s in fit]
    vals = [s[1] for s in samples]
    tail_n = max(3, len(samples) // 10)
    plateau = sum(vals[-tail_n:]) / tail_n
    return {
        "n": len(samples),
        "first": vals[0],
        "last": vals[-1],
        "mean": sum(vals) / len(vals),
        "max": max(vals),
        "min": min(vals),
        "slope_per_min": slope_per_min(xs, ys),
        "plateau_mean_last10pct": plateau,
        "end_minus_start": vals[-1] - vals[0],
    }


def phase_windows(req_rows):
    """phase -> (t0_ms, t1_ms) from request timestamps.

    Only phase D is degenerate by design: it is recorded as a single
    "idle-end" marker, and the idle period actually spans the last request of
    the preceding phase (C) to that marker. Expansion is therefore strictly
    limited to ph == "D" with exactly one recorded point (raw t0 == t1);
    every other phase — including a short E spanning less than a second —
    and multipoint D keep their exact observed window.
    """
    windows = {}
    per_phase = {}
    for row in req_rows:
        ph = row.get("phase", "")
        epoch = fnum(row, "epoch_ms")
        if epoch < 0 or not ph:
            continue
        per_phase.setdefault(ph, []).append(epoch)
    for ph, epochs in per_phase.items():
        windows[ph] = (min(epochs), max(epochs))
    d_epochs = per_phase.get("D") or []
    if len(d_epochs) == 1:
        names = sorted(windows)
        di = names.index("D")
        if di > 0:
            t = d_epochs[0]
            prev_t1 = windows[names[di - 1]][1]
            if prev_t1 <= t:
                windows["D"] = (prev_t1, t)
    return windows


def engine_error_evidence(workdir, label, eng_rows):
    """(error_count_or_None, source) for one engine run — never a silent 0.

    Priority:
    1. per-row "err" column in the engine CSV, when present;
    2. the mem_load console summary line "mem_load engine: done errors=N"
       (engine-console-<label>.log, teed by run-memload.ps1);
    3. run-memload exit code: mem_load engine exits 1 iff errors>0 and
       run-memload maps a nonzero engine exit to exit_code 2, so rc==0 implies
       errors==0 while rc==2 only implies errors>0 (count unknown).
    """
    if eng_rows and any("err" in r for r in eng_rows):
        return sum(1 for r in eng_rows if r.get("err") == "1"), "engine-csv-err-column"
    console = os.path.join(workdir, "engine-console-%s.log" % label)
    if os.path.exists(console):
        with open(console, encoding="utf-8", errors="replace") as fh:
            m = re.search(r"done errors=(\d+)", fh.read())
        if m:
            return int(m.group(1)), "engine-console-summary"
    info = os.path.join(workdir, "run-info-%s.json" % label)
    if os.path.exists(info):
        try:
            with open(info, encoding="utf-8-sig") as fh:
                rc = json.load(fh).get("exit_code")
        except (ValueError, OSError):
            rc = None
        if rc == 0:
            return 0, "run-info-exit-code-0"
        if rc == 2:
            return None, "run-info-exit-code-2-engine-nonzero-count-unknown"
    return None, "unknown"


def slope_bytes_per_100iter(samples):
    """Least-squares private-bytes slope per 100 iterations (raw bytes)."""
    if len(samples) < 5:
        return None
    st = segment_stats([(i * 1000, v) for i, v in samples])
    v = st.get("slope_per_min")
    return None if v is None else v / 60.0 * 100.0


def fmtmb(v):
    return "(unknown)" if v is None else str(mb(v))


def analyze_label(workdir, label):
    req = load_csv(os.path.join(workdir, "requests-%s.csv" % label))
    sam = load_csv(os.path.join(workdir, "sampler-%s.csv" % label))
    eng = load_csv(os.path.join(workdir, "engine-%s.csv" % label))
    out = {"label": label, "phases": {}, "memory": {}, "top1": {}, "engine": None}
    if not req:
        return out
    windows = phase_windows(req)
    for ph, (t0, t1) in sorted(windows.items()):
        lat = [fnum(r, "latency_ms") for r in req
               if r.get("phase") == ph and fnum(r, "latency_ms") >= 0]
        errs = sum(1 for r in req if r.get("phase") == ph and r.get("err") == "1")
        n = sum(1 for r in req if r.get("phase") == ph)
        out["phases"][ph] = {
            "n": n, "errors": errs,
            "latency_p50_ms": round(percentile(lat, 50), 2),
            "latency_p95_ms": round(percentile(lat, 95), 2),
            "latency_max_ms": round(max(lat) if lat else 0.0, 2),
            "window_ms": [t0, t1],
        }
        for r in req:
            if r.get("phase") == ph and r.get("top1"):
                out["top1"].setdefault(ph, {})[r.get("seq")] = r["top1"]
    if sam:
        samples = [(fnum(r, "epoch_ms"), fnum(r, "private_bytes"))
                   for r in sam if fnum(r, "epoch_ms") >= 0]
        samples = [s for s in samples if s[0] > 0 and s[1] > 0]
        ws = [(fnum(r, "epoch_ms"), fnum(r, "working_set_bytes"))
              for r in sam if fnum(r, "epoch_ms") >= 0]
        ws = [s for s in ws if s[0] > 0 and s[1] > 0]
        handles = [fnum(r, "handles") for r in sam if fnum(r, "handles") >= 0]
        threads = [fnum(r, "threads") for r in sam if fnum(r, "threads") >= 0]
        out["memory"]["private_whole_run"] = segment_stats(samples)
        out["memory"]["working_set_whole_run"] = segment_stats(ws)
        out["memory"]["handles_max"] = max(handles) if handles else None
        out["memory"]["threads_max"] = max(threads) if threads else None
        for ph, (t0, t1) in windows.items():
            seg = [(t, v) for t, v in samples if t0 - 500 <= t <= t1 + 500]
            out["memory"]["phase_" + ph] = segment_stats(seg)
        # idle: the D window, and post-run tail (last 30s of samples)
        if "D" in windows:
            t0, t1 = windows["D"]
            seg = [(t, v) for t, v in samples if t0 - 500 <= t <= t1 + 500]
            out["memory"]["idle_D"] = segment_stats(seg)
        if samples:
            last_t = samples[-1][0]
            tail = [(t, v) for t, v in samples if t >= last_t - 30000]
            out["memory"]["post_tail_30s"] = segment_stats(tail)
    if eng:
        samples = [(fnum(r, "iter"), fnum(r, "private_bytes"))
                   for r in eng if fnum(r, "private_bytes") > 0]
        lat = {}
        for r in eng:
            op = r.get("op", "?")
            lat.setdefault(op, []).append(fnum(r, "latency_ms"))
        err_n, err_src = engine_error_evidence(workdir, label, eng)
        out["engine"] = {
            "n_iters": len(eng),
            "errors": err_n,
            "errors_source": err_src,
            "private_start": samples[0][1] if samples else None,
            "private_end": samples[-1][1] if samples else None,
            "private_max": max((v for _, v in samples), default=None),
            "slope_bytes_per_100iter_warm": slope_bytes_per_100iter(samples[:100]),
            "slope_bytes_per_100iter_rest": slope_bytes_per_100iter(samples[100:]),
            "latency_ms_by_op": {
                op: {"n": len(v), "p50": round(percentile(v, 50), 2),
                     "p95": round(percentile(v, 95), 2)}
                for op, v in sorted(lat.items())
            },
        }
    return out


def mb(v):
    return None if v is None else round(v / (1024.0 * 1024.0), 1)


def fmt_slope(v):
    return None if v is None else round(v / (1024.0 * 1024.0), 2)


def compare(old, new):
    lines = ["# Memory/latency comparison: %s vs %s" % (old["label"], new["label"]), ""]
    lines.append("## Per-phase latency / errors")
    lines.append("")
    lines.append("| phase | n (old/new) | err (old/new) | p50 ms (old/new) | p95 ms (old/new) | max ms (old/new) |")
    lines.append("|---|---|---|---|---|---|")
    for ph in sorted(set(list(old["phases"]) + list(new["phases"]))):
        o = old["phases"].get(ph, {})
        n = new["phases"].get(ph, {})
        lines.append("| %s | %s/%s | %s/%s | %s/%s | %s/%s | %s/%s |" % (
            ph, o.get("n", "-"), n.get("n", "-"), o.get("errors", "-"), n.get("errors", "-"),
            o.get("latency_p50_ms", "-"), n.get("latency_p50_ms", "-"),
            o.get("latency_p95_ms", "-"), n.get("latency_p95_ms", "-"),
            o.get("latency_max_ms", "-"), n.get("latency_max_ms", "-")))
    lines.append("")
    lines.append("## Backend private memory (MB)")
    lines.append("")
    lines.append("| window | old first/last/max | old slope MB/min | old plateau | new first/last/max | new slope MB/min | new plateau |")
    lines.append("|---|---|---|---|---|---|---|")
    keys = sorted(set(list(old.get("memory", {})) + list(new.get("memory", {}))))
    for k in keys:
        if k in ("handles_max", "threads_max"):
            continue
        o = old.get("memory", {}).get(k, {})
        n = new.get("memory", {}).get(k, {})
        lines.append("| %s | %s/%s/%s | %s | %s | %s/%s/%s | %s | %s |" % (
            k,
            mb(o.get("first")), mb(o.get("last")), mb(o.get("max")),
            fmt_slope(o.get("slope_per_min")), mb(o.get("plateau_mean_last10pct")),
            mb(n.get("first")), mb(n.get("last")), mb(n.get("max")),
            fmt_slope(n.get("slope_per_min")), mb(n.get("plateau_mean_last10pct"))))
    lines.append("")
    lines.append("handles max: old=%s new=%s ; threads max: old=%s new=%s" % (
        old.get("memory", {}).get("handles_max"), new.get("memory", {}).get("handles_max"),
        old.get("memory", {}).get("threads_max"), new.get("memory", {}).get("threads_max")))
    lines.append("")
    lines.append("## Top-1 candidate agreement (same deterministic workload)")
    lines.append("")
    for ph in sorted(set(list(old["top1"]) + list(new["top1"]))):
        o = old["top1"].get(ph, {})
        n = new["top1"].get(ph, {})
        common = set(o) & set(n)
        same = sum(1 for s in common if o[s] == n[s])
        lines.append("- phase %s: %d/%d seqs identical (%.1f%%)" % (
            ph, same, len(common), 100.0 * same / len(common) if common else 0.0))
        diffs = [(s, o[s], n[s]) for s in sorted(common, key=int) if o[s] != n[s]][:10]
        for s, a, b in diffs:
            lines.append("  - seq %s: old=%r new=%r" % (s, a, b))
    lines.append("")
    lines.append("## Engine (in-process llama/OpenVINO) private memory")
    lines.append("")
    for label, data in ((old["label"], old.get("engine")), (new["label"], new.get("engine"))):
        if not data:
            lines.append("- %s: (missing)" % label)
            continue
        errs = "(unknown)" if data.get("errors") is None else data.get("errors")
        lines.append(
            "- %s: iters=%s errors=%s (source: %s) start=%sMB end=%sMB max=%sMB "
            "slope/100it warm=%sMB rest=%sMB" % (
                label, data["n_iters"], errs, data.get("errors_source") or "?",
                fmtmb(data.get("private_start")), fmtmb(data.get("private_end")),
                fmtmb(data.get("private_max")),
                fmtmb(data.get("slope_bytes_per_100iter_warm")),
                fmtmb(data.get("slope_bytes_per_100iter_rest"))))
        for op, st in data.get("latency_ms_by_op", {}).items():
            lines.append("  - %s op latency: %s" % (op, st))
    return "\n".join(lines)


def main():
    if len(sys.argv) != 4:
        print(__doc__)
        return 2
    workdir, old_label, new_label = sys.argv[1], sys.argv[2], sys.argv[3]
    old = analyze_label(workdir, old_label)
    new = analyze_label(workdir, new_label)
    report = compare(old, new)
    base = os.path.join(workdir, "compare-%s-vs-%s" % (old_label, new_label))
    with open(base + ".md", "w", encoding="utf-8") as fh:
        fh.write(report + "\n")
    with open(base + ".json", "w", encoding="utf-8") as fh:
        json.dump({"old": old, "new": new}, fh, indent=2, ensure_ascii=False)
    print(report)
    print("\nwrote %s.md / .json" % base)
    return 0


if __name__ == "__main__":
    sys.exit(main())