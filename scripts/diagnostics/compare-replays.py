#!/usr/bin/env python3
"""M21 before/after replay comparison (ASCII only).

Compares mem_load pipe CSVs (phases A-E) and replay-tail-latency CSVs:
  - per-phase candidate latency p50/p95/p99/max + >100ms share
  - top1/count candidate agreement for identical (phase, seq) rows
  - fingerprint per-key latency stratification

Usage:
  compare-replays.py memload BEFORE.csv AFTER.csv
  compare-replays.py fingerprint BEFORE.csv AFTER.csv
"""

import argparse
import csv
import math
import sys
from collections import defaultdict


def percentile(values, q):
    values = sorted(values)
    n = len(values)
    if n == 0:
        return None
    rank = max(1, min(n, math.ceil(q * n)))
    return values[rank - 1]


def load_memload(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        return list(csv.DictReader(fh))


def compare_memload(before, after):
    print(f"{'phase':6} {'set':7} {'n':>4} {'p50':>9} {'p95':>9} {'p99':>9} "
          f"{'max':>9} {'>100ms':>7}")
    for phase in "ABCDE":
        sets = {}
        for name, rows in (("before", before), ("after", after)):
            lats = [float(r["latency_ms"]) for r in rows
                    if r["phase"] == phase and r["req_type"] == "candidates"
                    and r["err"] == "0" and r["latency_ms"]]
            sets[name] = lats
        for name, lats in sets.items():
            if not lats:
                continue
            over = sum(1 for v in lats if v > 100)
            print(f"{phase:6} {name:7} {len(lats):>4} "
                  f"{percentile(lats, 0.5):>9.2f} {percentile(lats, 0.95):>9.2f} "
                  f"{percentile(lats, 0.99):>9.2f} {max(lats):>9.2f} "
                  f"{over:>4}/{len(lats)}")
    # candidate agreement on identical (phase, seq)
    key = lambda r: (r["phase"], r["seq"])
    bmap = {key(r): r for r in before if r["req_type"] == "candidates" and r["err"] == "0"}
    amap = {key(r): r for r in after if r["req_type"] == "candidates" and r["err"] == "0"}
    common = sorted(set(bmap) & set(amap))
    top_mismatch = [k for k in common if bmap[k]["top1"] != amap[k]["top1"]]
    count_mismatch = [k for k in common if bmap[k]["count"] != amap[k]["count"]]
    print(f"candidate rows compared: {len(common)} "
          f"top1 mismatches: {len(top_mismatch)} count mismatches: {len(count_mismatch)}")
    for k in top_mismatch[:8]:
        print(f"  top1 {k}: before={bmap[k]['top1']!r} after={amap[k]['top1']!r} "
              f"keys_len={bmap[k]['keys_len']}")
    for k in count_mismatch[:8]:
        print(f"  count {k}: before={bmap[k]['count']} after={amap[k]['count']} "
              f"keys_len={bmap[k]['keys_len']}")


def load_fingerprint(path):
    with open(path, encoding="utf-8", errors="replace") as fh:
        return list(csv.DictReader(fh))


def compare_fingerprint(before, after):
    by_key = defaultdict(lambda: ([], []))
    for r in before:
        if r["op"] == "candidates" and r["err"] == "0":
            by_key[r["keys"]][0].append(float(r["latency_ms"]))
    for r in after:
        if r["op"] == "candidates" and r["err"] == "0":
            by_key[r["keys"]][1].append(float(r["latency_ms"]))
    print(f"{'key':40} {'n':>3} {'before p50/max':>18} {'after p50/max':>18}")
    for keys, (b, a) in sorted(by_key.items()):
        b_txt = f"{percentile(b, 0.5):.2f}/{max(b):.2f}" if b else "-"
        a_txt = f"{percentile(a, 0.5):.2f}/{max(a):.2f}" if a else "-"
        print(f"{keys[:40]:40} {max(len(b), len(a)):>3} {b_txt:>18} {a_txt:>18}")
    for name, pool in (("before", [v[0] for v in by_key.values()]),
                       ("after", [v[1] for v in by_key.values()])):
        lats = [v for lst in pool for v in lst]
        if lats:
            over = sum(1 for v in lats if v > 100)
            print(f"fingerprint {name}: n={len(lats)} "
                  f"p50={percentile(lats, 0.5):.2f} p95={percentile(lats, 0.95):.2f} "
                  f"p99={percentile(lats, 0.99):.2f} "
                  f"max={max(lats):.2f} >100ms={over}/{len(lats)}")


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("mode", choices=["memload", "fingerprint"])
    ap.add_argument("before")
    ap.add_argument("after")
    args = ap.parse_args()
    if args.mode == "memload":
        compare_memload(load_memload(args.before), load_memload(args.after))
    else:
        compare_fingerprint(load_fingerprint(args.before),
                            load_fingerprint(args.after))
    return 0


if __name__ == "__main__":
    sys.exit(main())