# 将 Suzu GGUF 的 tokenizer.ggml.model 由 "llama" 改为 "none"，
# 使 llama.cpp 跳过 SPM 分词器解析（字符->编号由推理端自行映射），避免加载崩溃。
# 用法: python patch-suzu-gguf.py <in.gguf> <out.gguf> [model_type]
import struct, sys

src, dst = sys.argv[1], sys.argv[2]
new_model = sys.argv[3] if len(sys.argv) > 3 else "none"
data = open(src, "rb").read()
pos = 0
def rd(n):
    global pos
    b = data[pos:pos+n]; pos += n; return b
def rd_str():
    n = struct.unpack("<Q", rd(8))[0]; return rd(n).decode("utf-8")
magic = rd(4); ver, tcount, kvcount = struct.unpack("<IQQ", rd(20))
assert magic == b"GGUF"

# 读取每个 KV 的原始字节（key + type + value），便于重写
kvs = []
def val_bytes(t):
    start = pos
    if t in (0,1,7): rd(1)
    elif t in (2,3): rd(2)
    elif t in (4,5,6): rd(4)
    elif t == 8:
        n = struct.unpack("<Q", rd(8))[0]; rd(n)
    elif t == 9:
        at = struct.unpack("<I", rd(4))[0]; n = struct.unpack("<Q", rd(8))[0]
        for _ in range(n): val_bytes(at)
    elif t in (10,11,12): rd(8)
    return data[start:pos]

for _ in range(kvcount):
    k = rd_str(); t = struct.unpack("<I", rd(4))[0]
    vb = val_bytes(t)
    kvs.append((k, t, vb))

# 张量信息（原样保留）
tinfo_start = pos
for _ in range(tcount):
    rd_str()  # name
    nd = struct.unpack("<I", rd(4))[0]
    rd(8*nd)  # dims
    rd(4)     # type
    rd(8)     # offset
tinfo = data[tinfo_start:pos]

# 张量数据起点对齐
align = 32
for k,t,vb in kvs:
    if k == "general.alignment":
        align = struct.unpack("<I", vb)[0]
data_start = (pos + align - 1) // align * align
tensor_data = data[data_start:]

# 重写 KV：替换 tokenizer.ggml.model；gpt2 需补空 merges（字符级词表无合并规则）
extra_kv = []
if new_model == "gpt2":
    extra_kv.append(("tokenizer.ggml.merges", 9, struct.pack("<I", 8) + struct.pack("<Q", 0)))
out = bytearray()
out += b"GGUF" + struct.pack("<IQQ", ver, tcount, kvcount + len(extra_kv))
def w_str(s):
    b = s.encode("utf-8"); out.extend(struct.pack("<Q", len(b)) + b)
for k,t,vb in kvs:
    w_str(k); out.extend(struct.pack("<I", t))
    if k == "tokenizer.ggml.model":
        w_str(new_model)
    else:
        out.extend(vb)
for k,t,vb in extra_kv:
    w_str(k); out.extend(struct.pack("<I", t)); out.extend(vb)
out += tinfo
while len(out) % align: out.append(0)
out += tensor_data
open(dst, "wb").write(out)
print(f"patched tokenizer.ggml.model -> {new_model}; wrote {dst} ({len(out)} bytes)")
