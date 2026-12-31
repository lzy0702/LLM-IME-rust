#!/usr/bin/env python3
"""Synthetic-data self-test for the compare.py analysis (P2 review fixes).

Verifies without any backend run:
1. engine slope units: JSON fields are explicit bytes-per-100-iter; the
   Markdown renders MB. A 1 MiB/iteration ramp must display 100.0MB per
   100 iters (the pre-fix bug printed the raw byte count with an "MB"
   suffix, 2^20 too large).
2. engine error evidence chain: CSV "err" column > console summary
   ("done errors=N") > run-memload exit code; no evidence -> unknown
   (None), never a silent 0.
3. phase D window: a single idle-end marker is expanded back to the
   preceding phase's end so the ~30 s idle gap is analysed instead of
   collapsing to one sample timestamp.
4. r2 regressions: expansion is strictly D-only — a short (<1 s) multipoint
   E keeps its exact observed window, and a multipoint D (<1 s span) is not
   expanded either.

Usage: python selftest-compare.py   (exit 0 = all checks pass)
"""
import os
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compare  # noqa: E402

REQ_HEADER = ("epoch_ms,beijing,phase,seq,req_type,session,keys_len,text_len,"
              "latency_ms,count,top1,err,ctx_tokens")
SAM_HEADER = ("epoch_ms,beijing,private_bytes,working_set_bytes,handles,threads,"
              "gpu_dedicated_bytes,gpu_shared_bytes,avail_mb,committed_mb")
ENG_HEADER = ("epoch_ms,beijing,iter,op,private_bytes,working_set_bytes,"
              "n_past,latency_ms")
ENG_HEADER_ERR = ENG_HEADER + ",err"

FAILURES = []


def check(name, cond, detail=""):
    if cond:
        print("PASS %s" % name)
    else:
        FAILURES.append(name)
        print("FAIL %s %s" % (name, detail))


def write(path, header, rows):
    with open(path, "w", encoding="utf-8", newline="") as fh:
        fh.write(header + "\n")
        for r in rows:
            fh.write(",".join(str(x) for x in r) + "\n")


def req_row(epoch, phase, seq, **kw):
    base = dict(req_type="candidates", session="s", keys_len=2, text_len=0,
                latency_ms=1.0, count=1, top1="x", err=0, ctx_tokens=-1)
    base.update(kw)
    return [epoch, "2026-12-13 00:00:00.000", phase, seq, base["req_type"],
            base["session"], base["keys_len"], base["text_len"],
            base["latency_ms"], base["count"], base["top1"], base["err"],
            base["ctx_tokens"]]


def sam_row(epoch, priv=524288000):
    return [epoch, "2026-12-13 00:00:00.000", priv, priv, 100, 20,
            -1, -1, 1000, 2000]


def eng_row(i, priv, err=None):
    row = [1000 + i * 10, "2026-12-13 00:00:00.000", i, "eval", priv, priv,
           10, 5.0]
    if err is not None:
        row.append(err)
    return row


def main():
    wd = tempfile.mkdtemp(prefix="memload-selftest-")

    # --- 1. slope units: 1 MiB/iter ramp must render as 100.0MB/100iter ---
    lab = "units"
    write(os.path.join(wd, "requests-%s.csv" % lab), REQ_HEADER,
          [req_row(1000 + i, "A", i) for i in range(3)])
    write(os.path.join(wd, "sampler-%s.csv" % lab), SAM_HEADER,
          [sam_row(1000 + i * 1300) for i in range(3)])
    write(os.path.join(wd, "engine-%s.csv" % lab), ENG_HEADER,
          [eng_row(i, 1000000000 + i * 1048576) for i in range(120)])
    data = compare.analyze_label(wd, lab)
    eng = data.get("engine") or {}
    warm = eng.get("slope_bytes_per_100iter_warm")
    check("units.json-slope-bytes", warm is not None and abs(warm - 104857600.0) < 1048576.0,
          "warm=%r (expected ~104857600 bytes/100iter)" % warm)
    md = compare.compare(data, data)
    check("units.markdown-mb", "warm=100.0MB" in md, md[md.find("## Engine"):md.find("## Engine") + 400])
    eng_section = md[md.find("## Engine"):]
    check("units.markdown-no-raw-bytes", "1048576" not in eng_section, eng_section[:400])
    check("units.errors-unknown", eng.get("errors") is None and eng.get("errors_source") == "unknown",
          repr((eng.get("errors"), eng.get("errors_source"))))
    check("units.markdown-errors-unknown", "errors=(unknown)" in md)

    # --- 2. engine error evidence chain ---
    # 2a. CSV err column wins.
    lab = "errcol"
    write(os.path.join(wd, "requests-%s.csv" % lab), REQ_HEADER,
          [req_row(1000 + i, "A", i) for i in range(3)])
    write(os.path.join(wd, "engine-%s.csv" % lab), ENG_HEADER_ERR,
          [eng_row(i, 1000000000 + i, err=(1 if i < 3 else 0)) for i in range(10)])
    eng = (compare.analyze_label(wd, lab).get("engine")) or {}
    check("errcol.count", eng.get("errors") == 3 and eng.get("errors_source") == "engine-csv-err-column",
          repr((eng.get("errors"), eng.get("errors_source"))))

    # 2b. console summary beats run-info exit code.
    lab = "ev-console"
    write(os.path.join(wd, "requests-%s.csv" % lab), REQ_HEADER,
          [req_row(1000 + i, "A", i) for i in range(3)])
    write(os.path.join(wd, "engine-%s.csv" % lab), ENG_HEADER,
          [eng_row(i, 1000000000 + i) for i in range(5)])
    with open(os.path.join(wd, "engine-console-%s.log" % lab), "w") as fh:
        fh.write("noise\nmem_load engine: done errors=7 csv=x\n")
    with open(os.path.join(wd, "run-info-%s.json" % lab), "w") as fh:
        fh.write('{"exit_code": 2}')
    eng = (compare.analyze_label(wd, lab).get("engine")) or {}
    check("errcol.console", eng.get("errors") == 7 and eng.get("errors_source") == "engine-console-summary",
          repr((eng.get("errors"), eng.get("errors_source"))))

    # 2c. run-info rc=0 implies errors==0 when no other evidence exists.
    lab = "ev-rc0"
    write(os.path.join(wd, "requests-%s.csv" % lab), REQ_HEADER,
          [req_row(1000 + i, "A", i) for i in range(3)])
    write(os.path.join(wd, "engine-%s.csv" % lab), ENG_HEADER,
          [eng_row(i, 1000000000 + i) for i in range(5)])
    with open(os.path.join(wd, "run-info-%s.json" % lab), "w") as fh:
        fh.write('{"exit_code": 0}')
    eng = (compare.analyze_label(wd, lab).get("engine")) or {}
    check("errcol.rc0", eng.get("errors") == 0 and eng.get("errors_source") == "run-info-exit-code-0",
          repr((eng.get("errors"), eng.get("errors_source"))))

    # 2d. rc=2 alone: nonzero but count unknown -> None, not 0.
    lab = "ev-rc2"
    write(os.path.join(wd, "requests-%s.csv" % lab), REQ_HEADER,
          [req_row(1000 + i, "A", i) for i in range(3)])
    write(os.path.join(wd, "engine-%s.csv" % lab), ENG_HEADER,
          [eng_row(i, 1000000000 + i) for i in range(5)])
    with open(os.path.join(wd, "run-info-%s.json" % lab), "w") as fh:
        fh.write('{"exit_code": 2}')
    eng = (compare.analyze_label(wd, lab).get("engine")) or {}
    check("errcol.rc2-unknown", eng.get("errors") is None and "count-unknown" in (eng.get("errors_source") or ""),
          repr((eng.get("errors"), eng.get("errors_source"))))

    # --- 3. phase D window expansion (C end -> idle end) ---
    lab = "dwin"
    reqs = [req_row(100000 + i * 500, "C", i, req_type="commit", text_len=100)
            for i in range(11)]                       # C: 100000..105000
    reqs.append(req_row(140000, "D", 99, req_type="idle-end"))  # single marker
    reqs += [req_row(141000 + i * 1000, "E", 100 + i) for i in range(5)]
    write(os.path.join(wd, "requests-%s.csv" % lab), REQ_HEADER, reqs)
    write(os.path.join(wd, "sampler-%s.csv" % lab), SAM_HEADER,
          [sam_row(98000 + i * 1300) for i in range(38)])  # 98000..143700 @1.3s
    data = compare.analyze_label(wd, lab)
    wins = compare.phase_windows([{"phase": r[2], "epoch_ms": r[0]} for r in reqs])
    check("dwin.window-expanded", wins.get("D") == (105000.0, 140000.0),
          "windows[D]=%r (expected (105000, 140000) = C end -> idle end)" % (wins.get("D"),))
    idle = data["memory"].get("idle_D") or {}
    check("dwin.idle-has-samples", idle.get("n", 0) >= 15,
          "idle_D n=%r (pre-fix behavior: 1)" % idle.get("n"))
    check("dwin.flat-slope", idle.get("slope_per_min") is not None and abs(idle["slope_per_min"]) < 1.0,
          "slope=%r" % idle.get("slope_per_min"))
    pd = data["memory"].get("phase_D") or {}
    check("dwin.phase-d-same-window", pd.get("n") == idle.get("n"),
          "phase_D n=%r idle_D n=%r" % (pd.get("n"), idle.get("n")))
    pe = data["memory"].get("phase_E") or {}
    check("dwin.phase-e-not-expanded", pe.get("n", 0) >= 1 and pe.get("n", 0) < idle.get("n", 99),
          "phase_E n=%r" % pe.get("n"))
    pc = data["memory"].get("phase_C") or {}
    check("dwin.phase-c-intact", pc.get("n", 0) >= 1, "phase_C n=%r" % pc.get("n"))

    # --- 3b. short E (<1 s) keeps its exact observed window (r2 regression) ---
    lab = "shortE"
    reqs = [req_row(100000 + i * 500, "C", i, req_type="commit", text_len=100)
            for i in range(11)]                        # C: 100000..105000
    reqs.append(req_row(140000, "D", 99, req_type="idle-end"))
    reqs += [req_row(141000 + i * 300, "E", 100 + i) for i in range(3)]
    # E: 141000..141600, span 600 ms < 1 s, multipoint
    write(os.path.join(wd, "requests-%s.csv" % lab), REQ_HEADER, reqs)
    wins = compare.phase_windows([{"phase": r[2], "epoch_ms": r[0]} for r in reqs])
    check("shortE.window-exact", wins.get("E") == (141000.0, 141600.0),
          "windows[E]=%r (expected exact (141000, 141600); the pre-r2 fix "
          "rewrote t0 to the D idle-end)" % (wins.get("E"),))
    check("shortE.d-still-expanded", wins.get("D") == (105000.0, 140000.0),
          "windows[D]=%r" % (wins.get("D"),))
    check("shortE.c-intact", wins.get("C") == (100000.0, 105000.0),
          "windows[C]=%r" % (wins.get("C"),))

    # --- 3c. multipoint D (<1 s span) is NOT expanded ---
    lab = "multiD"
    reqs = [req_row(100000 + i * 500, "C", i, req_type="commit", text_len=100)
            for i in range(11)]
    reqs += [req_row(140000, "D", 99, req_type="idle-a"),
             req_row(140800, "D", 100, req_type="idle-end")]
    write(os.path.join(wd, "requests-%s.csv" % lab), REQ_HEADER, reqs)
    wins = compare.phase_windows([{"phase": r[2], "epoch_ms": r[0]} for r in reqs])
    check("multiD.not-expanded", wins.get("D") == (140000.0, 140800.0),
          "windows[D]=%r (expected exact (140000, 140800); multipoint D keeps "
          "its observed window)" % (wins.get("D"),))

    print()
    if FAILURES:
        print("SELFTEST FAILED: %d check(s) failed: %s" % (len(FAILURES), ", ".join(FAILURES)))
        return 1
    print("SELFTEST OK: all checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())