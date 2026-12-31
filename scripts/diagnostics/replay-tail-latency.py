#!/usr/bin/env python3
"""M21 tail-spike replay client: drives an llm_ime backend over the named pipe
with JSON-line requests (the pipe server auto-detects non-LIM1 frames as JSON)
and records per-request latency, candidate counts and the backend context token
count, so the v10 live fingerprint (decode-count plateaus + isolated >100ms
spikes) can be compared against a controlled replay on the same machine.

Line grammar of one request/response exchange:
  send  {"type":"candidates"|"commit","sessionId":...,"keys":...,"page":1,"pageSize":512}
  recv  one JSON line {"candidates":[...],"total":N,...} | {"error":...}

Scenarios:
  fingerprint  v10-like mix: repeated short keys (plateau determinism probe),
               long accumulated keys (completer-heavy), interleaved commits
               (KV growth). Repeats the whole plan --repeat times.
  trim         commit-heavy load past the 90%-context trim trigger with periodic
               candidate probes (H4: does a trim prefill delay the next request).
  cancel       R1 review item 4: in-flight cancellation load. Each request goes
               on a FRESH pipe connection; the PREVIOUS connection closes while
               the previous request is still decoding (frontend CancelIoEx +
               ClosePipe semantics), so the backend disconnect watcher cancels
               it. Recorded latency_i = send_i -> response_i, i.e. it absorbs
               the cancelled predecessor's serial-handler wait (worker_round_trip
               semantics). Run against LLM_IME_CANCEL_EPOCH=0 and default
               backends on the same data/prompt for the A/B.

Usage:
  replay-tail-latency.py --pipe llm_ime_m21 [--port 40011] [--host 127.0.0.1]
      [--scenario fingerprint] [--repeat 2] [--out OUT.csv]
"""

import argparse
import http.client
import json
import os
import statistics
import sys
import time

SENTENCES = [
    "今天天气很好，我们出去散步吧。",
    "这个项目需要在下周之前完成测试报告。",
    "人工智能技术正在快速发展，越来越多人开始关注它。",
    "他每天早上都去公园跑步，坚持已经很多年了。",
    "会议纪要已经发到群里，请大家及时查看并回复。",
    "这个问题困扰了我们很久，终于在今天找到了原因。",
]

# v10-fingerprint-shaped key plan (keys are approximations: the ring never
# dumped per-generation keys; alignment is validated by latency stratification).
SHORT_KEYS = ["ni", "hao", "bj", "d", "wo"]
LONG_KEYS = [
    "zhongguorengongzhineng",
    "jintiantianqihenhaoaosheng",
    "powershellmingling",
    "jintiantianqihenhaoaoshengdegaoxuqidu",
]


def beijing_stamp(epoch_ms):
    import datetime

    dt = datetime.datetime.utcfromtimestamp(epoch_ms / 1000.0) + datetime.timedelta(hours=8)
    return dt.strftime("%Y-%m-%d %H:%M:%S.") + f"{epoch_ms % 1000:03d}"


class PipeJsonClient:
    def __init__(self, pipe_name):
        path = pipe_name if pipe_name.startswith("\\\\") else "\\\\.\\pipe\\" + pipe_name
        self.fd = os.open(path, os.O_RDWR)

    def request(self, obj):
        data = (json.dumps(obj, ensure_ascii=False) + "\n").encode("utf-8")
        os.write(self.fd, data)
        buf = b""
        while not buf.endswith(b"\n"):
            chunk = os.read(self.fd, 65536)
            if not chunk:
                raise RuntimeError("pipe closed")
            buf += chunk
        return json.loads(buf.decode("utf-8"))

    def close(self):
        os.close(self.fd)


def ctx_tokens(host, port):
    try:
        conn = http.client.HTTPConnection(host, port, timeout=2)
        conn.request("GET", "/api/status")
        resp = conn.getresponse()
        body = resp.read().decode("utf-8")
        conn.close()
        return json.loads(body).get("contextTokenCount", -1)
    except Exception:
        return -1


def build_plan(scenario, repeat):
    plan = []
    for rep in range(repeat):
        if scenario == "fingerprint":
            for key in SHORT_KEYS:
                for _ in range(3):
                    plan.append(("candidates", key))
            for i, key in enumerate(LONG_KEYS):
                plan.append(("candidates", key))
                if i % 2 == 1:
                    plan.append(("commit", SENTENCES[i % len(SENTENCES)]))
            for key in LONG_KEYS:
                for _ in range(2):
                    plan.append(("candidates", key))
        else:  # trim
            for chunk in range(120):
                text = "".join(SENTENCES[(chunk * 2 + r) % len(SENTENCES)] for r in range(4))
                plan.append(("commit", text))
                if chunk % 5 == 4:
                    plan.append(("candidates", "jintiantianqihenhao"))
    return plan


def percentile(values, q):
    values = sorted(values)
    n = len(values)
    if n == 0:
        return None
    rank = -(-int(q * n * 1000) // 1000)
    rank = max(1, min(n, rank))
    return values[rank - 1]


def run_cancel(args):
    """In-flight cancellation replay (review R1 item 4).

    Plan = the fingerprint plan (same keys/commits, same prompt). Each request
    is sent on a fresh pipe connection; the previous connection is closed right
    after the new request is sent, while the previous request is still decoding
    on the serial handler. Latency_i therefore includes the cancelled
    predecessor's wait, matching the frontend worker_round_trip semantics.
    """
    path = args.pipe if args.pipe.startswith("\\\\") else "\\\\.\\pipe\\" + args.pipe
    plan = build_plan("fingerprint", args.repeat)
    rows = []
    # Deferred-read pipeline: request i-1 is sent on its own connection and
    # left UNREAD; iteration i sends request i, closes connection i-1 while
    # request i-1 is still decoding (cancel fires), drains i-1's response,
    # then reads request i's response. latency_i therefore includes the
    # cancelled predecessor's serial-handler wait (worker_round_trip semantics).
    pending_fd = None
    seq = 0
    last_ctx = -1
    since_status = 0
    for op, payload in plan:
        seq += 1
        fd = None
        # Transient EINVAL/PIPE_BUSY while the server re-listens a fresh
        # instance: retry briefly.
        for _ in range(200):
            try:
                fd = os.open(path, os.O_RDWR)
                break
            except OSError:
                time.sleep(0.05)
        if fd is None:
            raise RuntimeError("pipe open failed: " + path)
        if op == "candidates":
            req = {
                "type": "candidates",
                "sessionId": args.session,
                "keys": payload,
                "page": 1,
                "pageSize": 512,
            }
        else:
            req = {
                "type": "commit",
                "sessionId": args.session,
                "text": payload,
                "new": True,
                "learn": False,
            }
        epoch = int(time.time() * 1000)
        t0 = time.perf_counter()
        os.write(fd, (json.dumps(req, ensure_ascii=False) + "\n").encode("utf-8"))
        if pending_fd is not None:
            os.close(pending_fd)  # late disconnect: predecessor still decoding
        # Even iterations read their own response (latency_i includes the
        # cancelled predecessor's wait); odd iterations leave it unread so the
        # NEXT even iteration's close cancels it in flight.
        if seq % 2 == 0:
            buf = b""
            while not buf.endswith(b"\n"):
                chunk = os.read(fd, 65536)
                if not chunk:
                    raise RuntimeError("pipe closed")
                buf += chunk
            lat_ms = (time.perf_counter() - t0) * 1000.0
            resp = json.loads(buf.decode("utf-8"))
        pending_fd = fd  # closed (unread for odd) at the next iteration
        if seq % 2 == 0:
            count = -1
            if op == "candidates":
                cand = resp.get("candidates")
                count = len(cand) if isinstance(cand, list) else resp.get("total", -1)
            err = 1 if "error" in resp else 0
            if since_status >= 10 or seq == len(plan):
                since_status = 0
                last_ctx = ctx_tokens(args.host, args.port)
            since_status += 1
            rows.append(
                {
                    "epoch": epoch,
                    "beijing": beijing_stamp(epoch),
                    "seq": seq,
                    "op": op,
                    "keys": payload if op == "candidates" else "",
                    "keys_len": len(payload.encode("utf-8")),
                    "latency_ms": round(lat_ms, 3),
                    "count": count,
                    "err": err,
                    "ctx_tokens": last_ctx,
                }
            )
    if pending_fd is not None:
        os.close(pending_fd)
    header = "epoch_ms,beijing,seq,op,keys,keys_len,latency_ms,count,err,ctx_tokens\n"
    with open(args.out, "w", encoding="utf-8", newline="") as fh:
        fh.write(header)
        for r in rows:
            keys = r["keys"].replace(",", ";")
            fh.write(
                f"{r['epoch']},{r['beijing']},{r['seq']},{r['op']},{keys},{r['keys_len']},"
                f"{r['latency_ms']},{r['count']},{r['err']},{r['ctx_tokens']}\n"
            )
    cand_rows = [r for r in rows if r["op"] == "candidates" and r["err"] == 0]
    lats = [r["latency_ms"] for r in cand_rows]
    print(f"replay scenario=cancel repeat={args.repeat} requests={len(rows)} "
          f"candidates={len(cand_rows)} out={args.out}")
    if lats:
        print(f"candidates latency_ms p50={percentile(lats, 0.5)} "
              f"p95={percentile(lats, 0.95)} p99={percentile(lats, 0.99)} "
              f"max={max(lats)}")
        over = [r for r in cand_rows if r["latency_ms"] > 100]
        print(f"candidates >100ms: {len(over)}/{len(cand_rows)}")
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--pipe", required=True)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=40011)
    ap.add_argument("--scenario", choices=["fingerprint", "trim", "cancel"],
                    default="fingerprint")
    ap.add_argument("--repeat", type=int, default=2)
    ap.add_argument("--session", default="m21-replay")
    ap.add_argument("--out", default="replay-tail-latency.csv")
    args = ap.parse_args()

    if args.scenario == "cancel":
        return run_cancel(args)
    plan = build_plan(args.scenario, args.repeat)
    client = PipeJsonClient(args.pipe)
    rows = []
    seq = 0
    last_ctx = -1
    since_status = 0
    for op, payload in plan:
        seq += 1
        epoch = int(time.time() * 1000)
        t0 = time.perf_counter()
        if op == "candidates":
            resp = client.request(
                {
                    "type": "candidates",
                    "sessionId": args.session,
                    "keys": payload,
                    "page": 1,
                    "pageSize": 512,
                }
            )
        else:
            resp = client.request(
                {
                    "type": "commit",
                    "sessionId": args.session,
                    "text": payload,
                    "new": True,
                    "learn": False,
                }
            )
        lat_ms = (time.perf_counter() - t0) * 1000.0
        count = -1
        if op == "candidates":
            cand = resp.get("candidates")
            count = len(cand) if isinstance(cand, list) else resp.get("total", -1)
        err = 1 if "error" in resp else 0
        if since_status >= 10 or seq == len(plan):
            since_status = 0
            last_ctx = ctx_tokens(args.host, args.port)
        since_status += 1
        rows.append(
            {
                "epoch": epoch,
                "beijing": beijing_stamp(epoch),
                "seq": seq,
                "op": op,
                "keys": payload if op == "candidates" else "",
                "keys_len": len(payload.encode("utf-8")),
                "latency_ms": round(lat_ms, 3),
                "count": count,
                "err": err,
                "ctx_tokens": last_ctx,
            }
        )

    client.close()
    header = "epoch_ms,beijing,seq,op,keys,keys_len,latency_ms,count,err,ctx_tokens\n"
    with open(args.out, "w", encoding="utf-8", newline="") as fh:
        fh.write(header)
        for r in rows:
            keys = r["keys"].replace(",", ";")
            fh.write(
                f"{r['epoch']},{r['beijing']},{r['seq']},{r['op']},{keys},{r['keys_len']},"
                f"{r['latency_ms']},{r['count']},{r['err']},{r['ctx_tokens']}\n"
            )

    cand_rows = [r for r in rows if r["op"] == "candidates" and r["err"] == 0]
    lats = [r["latency_ms"] for r in cand_rows]
    print(f"replay scenario={args.scenario} repeat={args.repeat} requests={len(rows)} "
          f"candidates={len(cand_rows)} out={args.out}")
    if lats:
        print(f"candidates latency_ms p50={percentile(lats, 0.5)} "
              f"p95={percentile(lats, 0.95)} p99={percentile(lats, 0.99)} "
              f"max={max(lats)}")
        over = [r for r in cand_rows if r["latency_ms"] > 100]
        print(f"candidates >100ms: {len(over)}/{len(cand_rows)}")
        by_key = {}
        for r in cand_rows:
            by_key.setdefault(r["keys"], []).append(r["latency_ms"])
        for key, vals in sorted(by_key.items(), key=lambda kv: -max(kv[1])):
            print(f"  key={key!r} n={len(vals)} p50={percentile(vals, 0.5)} "
                  f"max={max(vals)}")
    ctx = [r["ctx_tokens"] for r in rows if r["ctx_tokens"] is not None and r["ctx_tokens"] > 0]
    if ctx:
        print(f"ctx_tokens last={ctx[-1]} max={max(ctx)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())