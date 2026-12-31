"""Re-verify the existing MiniCPM5-1B base snapshot and FP16 OpenVINO export.

No redownload, no reconversion: this script only recomputes hashes and
compares them against the manifests produced by the original prep run.

  * base:    <ROOT>/model      vs <ROOT>/logs/model-manifest.json
             (size + sha256 per file; LFS oid sha256 recorded there)
  * FP16 IR: <ROOT>/ov/FP16/*  vs <ROOT>/logs/ov-fp16-manifest-sha256.txt
             (sha256sum-style lines "<sha256> *<path>")

Writes <ROOT>/logs/verify-base-fp16.json and exits non-zero on any mismatch.
Standard library only; run with the prep venv python or any Python 3.

Usage:  python verify_base_and_fp16.py [ROOT]
"""
import hashlib
import json
import os
import sys

DEFAULT_ROOT = os.path.join(
    os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))),
    "model-prep",
    "MiniCPM5-1B",
)


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 22), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_base(root):
    manifest_path = os.path.join(root, "logs", "model-manifest.json")
    with open(manifest_path, encoding="utf-8") as fh:
        manifest = json.load(fh)
    model_dir = os.path.join(root, "model")
    results = []
    failures = []
    for entry in manifest["files"]:
        rel = entry["file"]
        path = os.path.join(model_dir, rel.replace("/", os.sep))
        if not os.path.isfile(path):
            results.append({"file": rel, "exists": False})
            failures.append((rel, "missing"))
            continue
        size = os.path.getsize(path)
        digest = sha256_file(path)
        ok_size = size == entry["size"]
        ok_sha = digest == entry["sha256"]
        results.append({
            "file": rel, "exists": True, "size": size, "sha256": digest,
            "expected_size": entry["size"], "expected_sha256": entry["sha256"],
            "size_ok": ok_size, "sha256_ok": ok_sha,
        })
        if not (ok_size and ok_sha):
            failures.append((rel, "size" if not ok_size else "sha256"))
    return {
        "repo": manifest.get("repo"),
        "revision": manifest.get("revision"),
        "manifest": manifest_path,
        "files": results,
        "failures": failures,
    }


def verify_fp16(root):
    sha_path = os.path.join(root, "logs", "ov-fp16-manifest-sha256.txt")
    ir_dir = os.path.join(root, "ov", "FP16")
    expected = {}
    with open(sha_path, encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            digest, rel = line.split(None, 1)
            expected[rel.lstrip("*").lstrip("./").replace("\\", "/")] = digest
    results = []
    failures = []
    for rel in sorted(expected):
        path = os.path.join(ir_dir, rel.replace("/", os.sep))
        if not os.path.isfile(path):
            results.append({"file": rel, "exists": False})
            failures.append((rel, "missing"))
            continue
        digest = sha256_file(path)
        ok = digest == expected[rel]
        results.append({
            "file": rel, "exists": True, "size": os.path.getsize(path),
            "sha256": digest, "expected_sha256": expected[rel], "sha256_ok": ok,
        })
        if not ok:
            failures.append((rel, "sha256"))
    on_disk = {
        os.path.relpath(os.path.join(r, f), ir_dir).replace(os.sep, "/")
        for r, _dirs, files in os.walk(ir_dir) for f in files
    }
    extra = sorted(on_disk - set(expected))
    return {
        "manifest": sha_path,
        "files": results,
        "extra_on_disk": extra,
        "failures": failures,
    }


def main():
    root = sys.argv[1] if len(sys.argv) > 1 else DEFAULT_ROOT
    base = verify_base(root)
    fp16 = verify_fp16(root)

    print("base: %s @ %s" % (base["repo"], base["revision"]))
    for r in base["files"]:
        if not r.get("exists"):
            print("  %-38s MISSING" % r["file"])
        else:
            tag = "ok" if (r["size_ok"] and r["sha256_ok"]) else "MISMATCH"
            print("  %-38s size=%-12d sha256=%s %s" %
                  (r["file"], r["size"], r["sha256"][:16], tag))
    print("ov/FP16:")
    for r in fp16["files"]:
        if not r.get("exists"):
            print("  %-38s MISSING" % r["file"])
        else:
            print("  %-38s size=%-12d sha256=%s %s" %
                  (r["file"], r["size"], r["sha256"][:16],
                   "ok" if r["sha256_ok"] else "MISMATCH"))
    if fp16["extra_on_disk"]:
        print("ov/FP16 extra files not in manifest:", fp16["extra_on_disk"])

    failures = ["base/%s (%s)" % (rel, reason)
                for rel, reason in base["failures"]] + \
               ["ov/FP16/%s (%s)" % (rel, reason)
                for rel, reason in fp16["failures"]]
    out = {
        "root": root,
        "base": base,
        "fp16": fp16,
        "failures": failures,
        "all_checks_passed": not failures,
    }
    log_path = os.path.join(root, "logs", "verify-base-fp16.json")
    os.makedirs(os.path.dirname(log_path), exist_ok=True)
    with open(log_path, "w", encoding="utf-8") as fh:
        json.dump(out, fh, indent=2, ensure_ascii=False)
    print("report ->", log_path)
    if failures:
        print("FAILURES:", failures)
        sys.exit(1)
    print("ALL CHECKS PASSED")


if __name__ == "__main__":
    main()