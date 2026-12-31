"""Download official openbmb/MiniCPM5-1B-GGUF Q4_K_M and Q8_0 into the
existing F-drive prep cache and verify integrity.

  * Repo pinned at revision 5385560dd3e232bcc3577fd9442c332cad2facbd.
  * Files land in <ROOT>/gguf (local_dir, same pattern as <ROOT>/model);
    HF_HOME is pinned to <ROOT>/.hf-home so hub/xet scratch stays on F:.
  * Q4_K_M sha256 must equal the mission pin
    81b64d05a23b17b34c475f42b3e72fbde62d4b92cc34541f7a8031d0752deafa.
  * Q8_0 (no mission pin) is verified against the LFS pointer oid served
    at the pinned revision.
Writes logs/gguf-manifest.json; exits non-zero on any mismatch.

Usage:  python download_gguf.py [ROOT]
"""
import hashlib
import json
import os
import sys
import urllib.request

REPO = "openbmb/MiniCPM5-1B-GGUF"
REV = "5385560dd3e232bcc3577fd9442c332cad2facbd"
DEFAULT_ROOT = os.path.join(
    os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))),
    "model-prep",
    "MiniCPM5-1B",
)
Q4_K_M_PIN = "81b64d05a23b17b34c475f42b3e72fbde62d4b92cc34541f7a8031d0752deafa"
WANT = ["MiniCPM5-1B-Q4_K_M.gguf", "MiniCPM5-1B-Q8_0.gguf"]
EXPECTED_SIZE = {
    "MiniCPM5-1B-Q4_K_M.gguf": 688065920,
    "MiniCPM5-1B-Q8_0.gguf": 1153529216,
}

ROOT = sys.argv[1] if len(sys.argv) > 1 else DEFAULT_ROOT
OUT = os.path.join(ROOT, "gguf")
MANIFEST = os.path.join(ROOT, "logs", "gguf-manifest.json")
os.environ.setdefault("HF_HOME", os.path.join(ROOT, ".hf-home"))


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 22), b""):
            h.update(chunk)
    return h.hexdigest()


def fetch_lfs_oid(rel):
    url = "https://huggingface.co/%s/raw/%s/%s" % (REPO, REV, rel)
    req = urllib.request.Request(url, headers={"User-Agent": "model-prep"})
    with urllib.request.urlopen(req, timeout=60) as r:
        data = r.read(4096)
    if not data.startswith(b"version https://git-lfs.github.com/spec/v1"):
        raise RuntimeError("%s is not an LFS pointer at %s" % (rel, REV))
    for line in data.decode().splitlines():
        if line.startswith("oid sha256:"):
            return line.split(":", 1)[1].strip()
    raise RuntimeError("no oid in LFS pointer for %s" % rel)


def main():
    from huggingface_hub import snapshot_download
    print("snapshot_download %s @ %s -> %s" % (REPO, REV, OUT), flush=True)
    snapshot_download(REPO, revision=REV, allow_patterns=WANT, local_dir=OUT)
    print("download finished", flush=True)

    entries = []
    failures = []
    for rel in WANT:
        path = os.path.join(OUT, rel)
        size = os.path.getsize(path)
        digest = sha256_file(path)
        entry = {"file": rel, "size": size, "sha256": digest}
        ok_size = size == EXPECTED_SIZE[rel]
        entry["expected_size"] = EXPECTED_SIZE[rel]
        entry["size_ok"] = ok_size
        if rel == "MiniCPM5-1B-Q4_K_M.gguf":
            entry["expected_sha256_source"] = "mission pin"
            entry["expected_sha256"] = Q4_K_M_PIN
        else:
            oid = fetch_lfs_oid(rel)
            entry["expected_sha256_source"] = "LFS pointer oid @ %s" % REV
            entry["expected_sha256"] = oid
        entry["sha256_ok"] = digest == entry["expected_sha256"]
        entries.append(entry)
        if not ok_size:
            failures.append((rel, "size"))
        if not entry["sha256_ok"]:
            failures.append((rel, "sha256"))
        print("%-28s size=%-12d sha256=%s expected=%s %s" %
              (rel, size, digest[:16], entry["expected_sha256"][:16],
               "ok" if (ok_size and entry["sha256_ok"]) else "MISMATCH"),
              flush=True)

    result = {"repo": REPO, "revision": REV, "files": entries,
              "failures": failures}
    os.makedirs(os.path.dirname(MANIFEST), exist_ok=True)
    with open(MANIFEST, "w", encoding="utf-8") as fh:
        json.dump(result, fh, indent=2, ensure_ascii=False)
    print("manifest ->", MANIFEST)
    if failures:
        print("FAILURES:", failures)
        sys.exit(1)
    print("ALL CHECKS PASSED")


if __name__ == "__main__":
    main()