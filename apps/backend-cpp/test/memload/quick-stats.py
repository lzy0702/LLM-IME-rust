#!/usr/bin/env python3
"""Single-run quick stats: per-phase latency/errors + memory slope/plateau.

Usage: python quick-stats.py <workdir> <label>
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compare  # noqa: E402


def main():
    if len(sys.argv) != 3:
        print(__doc__)
        return 2
    workdir, label = sys.argv[1], sys.argv[2]
    data = compare.analyze_label(workdir, label)
    print("=== label:", label)
    for ph in sorted(data["phases"]):
        p = data["phases"][ph]
        print("phase %s: n=%s err=%s p50=%s p95=%s max=%s ms" % (
            ph, p["n"], p["errors"], p["latency_p50_ms"],
            p["latency_p95_ms"], p["latency_max_ms"]))
    for k in sorted(data.get("memory", {})):
        v = data["memory"][k]
        if isinstance(v, dict) and "slope_per_min" in v:
            print("mem %-24s n=%s first=%sMB last=%sMB max=%sMB slope=%sMB/min plateau=%sMB" % (
                k, v.get("n"), compare.mb(v.get("first")), compare.mb(v.get("last")),
                compare.mb(v.get("max")), compare.fmt_slope(v.get("slope_per_min")),
                compare.mb(v.get("plateau_mean_last10pct"))))
        else:
            print("mem %s: %s" % (k, v))
    eng = data.get("engine")
    if eng:
        errs = "unknown" if eng.get("errors") is None else eng.get("errors")
        print("engine: iters=%s errors=%s(source %s) start=%sMB end=%sMB max=%sMB "
              "slope/100it(warm)=%sMB rest=%sMB" % (
                  eng["n_iters"], errs, eng.get("errors_source") or "?",
                  compare.mb(eng["private_start"]),
                  compare.mb(eng["private_end"]), compare.mb(eng["private_max"]),
                  compare.mb(eng.get("slope_bytes_per_100iter_warm")),
                  compare.mb(eng.get("slope_bytes_per_100iter_rest"))))
        for op, st in eng.get("latency_ms_by_op", {}).items():
            print("  engine op %s: %s" % (op, st))
    return 0


if __name__ == "__main__":
    sys.exit(main())