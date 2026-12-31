// Zero-dependency Node.js client for the LIM2 binary framed postcard-v1 protocol.
// Wire format matches crates/llm-ime-proto/src/lim2.rs and settings.rs byte-for-byte:
//   Header: [b"LIM2", u32 LE payload_len] (8 bytes; payload_len <= 4 MiB)
//   Payload: postcard v1 (ULEB128 varints, UTF-8 length-prefixed strings, 0-based enum tags)

import net from "node:net";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const LIM2_MAGIC = Buffer.from("LIM2", "ascii");
export const LIM2_PROTO_VERSION = 1;
export const MAX_FRAME_BYTES = 4 * 1024 * 1024;
const HEADER_BYTES = 8;

const PUNCT_STYLES = ["full", "half", "auto"];
const CHARSET_MODES = ["off", "simplified", "traditional"];
const RPC_ERROR_CODES = [
  "InvalidRequest",
  "VersionMismatch",
  "InvalidSettingsPatch",
  "PermissionDenied",
  "EngineFailure",
  "Internal",
];

function enumIndex(list, value, name) {
  const idx = list.indexOf(value);
  if (idx < 0) {
    throw new Error(`Invalid ${name}: ${String(value)}`);
  }
  return idx;
}

class PostcardWriter {
  constructor() {
    this.bytes = [];
  }

  writeU8(v) {
    if (!Number.isInteger(v) || v < 0 || v > 0xff) {
      throw new RangeError(`u8 out of range: ${v}`);
    }
    this.bytes.push(v);
  }

  writeBool(v) {
    this.bytes.push(v ? 1 : 0);
  }

  writeVarintBigInt(value) {
    let v = BigInt(value);
    if (v < 0n) {
      throw new RangeError(`varint must be non-negative: ${v}`);
    }
    while (v >= 0x80n) {
      this.bytes.push(Number((v & 0x7fn) | 0x80n));
      v >>= 7n;
    }
    this.bytes.push(Number(v));
  }

  writeU16(v) {
    const n = Number(v);
    if (!Number.isInteger(n) || n < 0 || n > 0xffff) {
      throw new RangeError(`u16 out of range: ${v}`);
    }
    this.writeVarintBigInt(n);
  }

  writeU64(v) {
    const b = typeof v === "bigint" ? v : BigInt(v);
    if (b < 0n || b > 0xffffffffffffffffn) {
      throw new RangeError(`u64 out of range: ${v}`);
    }
    this.writeVarintBigInt(b);
  }

  writeString(s) {
    const buf = Buffer.from(String(s), "utf-8");
    this.writeVarintBigInt(buf.length);
    for (let i = 0; i < buf.length; i++) {
      this.bytes.push(buf[i]);
    }
  }

  writeOption(value, writeInner) {
    if (value === null || value === undefined) {
      this.writeU8(0);
    } else {
      this.writeU8(1);
      writeInner(value);
    }
  }

  writePageKeys(pk) {
    this.writeBool(pk.commaPeriod);
    this.writeBool(pk.minusEqual);
    this.writeBool(pk.brackets);
    this.writeBool(pk.pageUpDown);
  }

  writeFrontendSettingsPatch(patch) {
    const p = patch || {};
    this.writeOption(p.fuzzy, (v) => this.writeBool(v));
    this.writeOption(p.jianpin, (v) => this.writeBool(v));
    this.writeOption(p.autoCorrect, (v) => this.writeBool(v));
    this.writeOption(p.shuangpin, (v) => this.writeBool(v));
    this.writeOption(p.camelCaseEnglish, (v) => this.writeBool(v));
    this.writeOption(p.charset, (v) =>
      this.writeVarintBigInt(enumIndex(CHARSET_MODES, v, "CharsetMode")),
    );
    this.writeOption(p.punctStyle, (v) =>
      this.writeVarintBigInt(enumIndex(PUNCT_STYLES, v, "PunctStyle")),
    );
    this.writeOption(p.pageSize, (v) => this.writeU8(v));
    this.writeOption(p.fontSize, (v) => this.writeU8(v));
    this.writeOption(p.pageKeys, (v) => this.writePageKeys(v));
  }

  toBuffer() {
    return Buffer.from(this.bytes);
  }
}

class PostcardReader {
  constructor(buf) {
    this.buf = Buffer.isBuffer(buf) ? buf : Buffer.from(buf);
    this.offset = 0;
  }

  ensure(n) {
    if (this.offset + n > this.buf.length) {
      throw new Error(
        `Unexpected EOF in LIM2 payload at offset ${this.offset} (need ${n}, have ${this.buf.length - this.offset})`,
      );
    }
  }

  readU8() {
    this.ensure(1);
    return this.buf[this.offset++];
  }

  readBool() {
    const b = this.readU8();
    if (b === 0) return false;
    if (b === 1) return true;
    throw new Error(`Invalid bool byte in LIM2 payload: 0x${b.toString(16)}`);
  }

  readVarintBigInt(maxBits = 64) {
    let result = 0n;
    let shift = 0n;
    const maxShift = BigInt(maxBits);
    while (true) {
      if (shift >= maxShift + 7n) {
        throw new Error(`Varint overflow (maxBits=${maxBits})`);
      }
      const byte = this.readU8();
      const payload = BigInt(byte & 0x7f);
      if (shift + 7n > maxShift) {
        const remainingBits = maxShift - shift;
        if (payload >= 1n << remainingBits) {
          throw new Error(`Varint overflow (maxBits=${maxBits})`);
        }
      }
      result |= payload << shift;
      if ((byte & 0x80) === 0) {
        return result;
      }
      shift += 7n;
    }
  }

  readU64() {
    const v = this.readVarintBigInt(64);
    return v <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(v) : v;
  }

  readU32() {
    return Number(this.readVarintBigInt(32));
  }

  readU16() {
    return Number(this.readVarintBigInt(16));
  }

  readString() {
    const len = Number(this.readVarintBigInt(32));
    this.ensure(len);
    const s = this.buf.subarray(this.offset, this.offset + len).toString("utf-8");
    this.offset += len;
    return s;
  }

  readOption(readInner) {
    const tag = this.readU8();
    if (tag === 0) return null;
    if (tag === 1) return readInner();
    throw new Error(`Invalid Option tag in LIM2 payload: ${tag}`);
  }

  readEnumName(list, name) {
    const idx = Number(this.readVarintBigInt(32));
    if (idx < 0 || idx >= list.length) {
      throw new Error(`Unknown ${name} discriminant: ${idx}`);
    }
    return list[idx];
  }

  readPageKeys() {
    return {
      commaPeriod: this.readBool(),
      minusEqual: this.readBool(),
      brackets: this.readBool(),
      pageUpDown: this.readBool(),
    };
  }

  readFrontendSettings() {
    return {
      pageSize: this.readU8(),
      fontSize: this.readU8(),
      pageKeys: this.readPageKeys(),
      camelCaseEnglish: this.readBool(),
      punctStyle: this.readEnumName(PUNCT_STYLES, "PunctStyle"),
      charset: this.readEnumName(CHARSET_MODES, "CharsetMode"),
    };
  }

  readServerResp() {
    const variant = Number(this.readVarintBigInt(32));
    switch (variant) {
      case 0: // Welcome
        return {
          type: "Welcome",
          protoVer: this.readU16(),
          sessionId: this.readString(),
          settings: this.readFrontendSettings(),
        };
      case 1: {
        // Candidates
        const generation = this.readU64();
        const total = this.readU32();
        const count = Number(this.readVarintBigInt(32));
        const items = new Array(count);
        for (let i = 0; i < count; i++) {
          items[i] = {
            word: this.readString(),
            consumedKeys: this.readU16(),
          };
        }
        const punctStyle = this.readEnumName(PUNCT_STYLES, "PunctStyle");
        return { type: "Candidates", generation, total, items, punctStyle };
      }
      case 2: // Cancelled
        return { type: "Cancelled", generation: this.readU64() };
      case 3: // Committed
        return {
          type: "Committed",
          committedText: this.readOption(() => this.readString()),
          punctStyle: this.readEnumName(PUNCT_STYLES, "PunctStyle"),
        };
      case 4: // Settings
        return { type: "Settings", settings: this.readFrontendSettings() };
      case 5: // Ack
        return { type: "Ack" };
      default:
        throw new Error(`Unknown ServerResp discriminant: ${variant}`);
    }
  }

  readRpcError() {
    return {
      code: this.readEnumName(RPC_ERROR_CODES, "RpcErrorCode"),
      message: this.readString(),
    };
  }

  readServerPush() {
    const variant = Number(this.readVarintBigInt(32));
    switch (variant) {
      case 0: // SettingsChanged
        return {
          type: "SettingsChanged",
          settingsEpoch: this.readU64(),
          settings: this.readFrontendSettings(),
        };
      default:
        throw new Error(`Unknown ServerPush discriminant: ${variant}`);
    }
  }

  assertEnd() {
    if (this.offset !== this.buf.length) {
      throw new Error(
        `Trailing bytes in LIM2 payload: ${this.buf.length - this.offset}`,
      );
    }
  }
}

/**
 * Encodes a ClientFrame { reqId, msg } into a full LIM2 framed Buffer.
 */
export function encodeLim2ClientFrame(reqId, msg) {
  if (!msg || typeof msg !== "object" || typeof msg.type !== "string") {
    throw new TypeError("msg must be an object with a string `type`");
  }
  const w = new PostcardWriter();
  w.writeU64(reqId);

  switch (msg.type) {
    case "Hello":
      w.writeVarintBigInt(0);
      w.writeU16(msg.protoVer ?? LIM2_PROTO_VERSION);
      w.writeString(msg.sessionId ?? "");
      w.writeBool(Boolean(msg.warmup));
      break;
    case "QueryCandidates":
      w.writeVarintBigInt(1);
      w.writeString(msg.sessionId);
      w.writeU64(msg.generation);
      w.writeString(msg.rawKeys);
      w.writeU16(msg.limit ?? 512);
      break;
    case "CancelGeneration":
      w.writeVarintBigInt(2);
      w.writeString(msg.sessionId);
      w.writeU64(msg.upToGeneration);
      break;
    case "Commit":
      w.writeVarintBigInt(3);
      w.writeString(msg.sessionId);
      w.writeString(msg.text);
      w.writeBool(Boolean(msg.isNew));
      w.writeBool(Boolean(msg.update));
      w.writeBool(Boolean(msg.learn));
      break;
    case "ResetSession":
      w.writeVarintBigInt(4);
      w.writeString(msg.sessionId);
      break;
    case "GetSettings":
      w.writeVarintBigInt(5);
      break;
    case "PatchSettings":
      w.writeVarintBigInt(6);
      w.writeFrontendSettingsPatch(msg.patch);
      break;
    case "Ping":
      w.writeVarintBigInt(7);
      break;
    default:
      throw new Error(`Unknown ClientMsg type: ${msg.type}`);
  }

  const payload = w.toBuffer();
  if (payload.length > MAX_FRAME_BYTES) {
    throw new Error(`LIM2 frame too large: ${payload.length} > ${MAX_FRAME_BYTES}`);
  }
  const frame = Buffer.allocUnsafe(HEADER_BYTES + payload.length);
  LIM2_MAGIC.copy(frame, 0);
  frame.writeUInt32LE(payload.length, 4);
  payload.copy(frame, HEADER_BYTES);
  return frame;
}

/**
 * Decodes a ServerFrame from a postcard payload Buffer (without the 8-byte header).
 */
export function decodeLim2ServerFrame(payloadBuf) {
  if (payloadBuf.length > MAX_FRAME_BYTES) {
    throw new Error(`LIM2 payload too large: ${payloadBuf.length} > ${MAX_FRAME_BYTES}`);
  }
  const r = new PostcardReader(payloadBuf);
  const variant = Number(r.readVarintBigInt(32));
  let frame;
  switch (variant) {
    case 0: {
      // Response
      const reqId = r.readU64();
      const settingsEpoch = r.readU64();
      const resTag = r.readU8();
      if (resTag === 0) {
        frame = {
          kind: "Response",
          reqId,
          settingsEpoch,
          ok: r.readServerResp(),
        };
      } else if (resTag === 1) {
        frame = {
          kind: "Response",
          reqId,
          settingsEpoch,
          err: r.readRpcError(),
        };
      } else {
        throw new Error(`Invalid Result tag in ServerFrame::Response: ${resTag}`);
      }
      break;
    }
    case 1: // Push
      frame = {
        kind: "Push",
        push: r.readServerPush(),
      };
      break;
    default:
      throw new Error(`Unknown ServerFrame discriminant: ${variant}`);
  }
  r.assertEnd();
  return frame;
}

export class Lim2RpcError extends Error {
  constructor(code, message, reqId, settingsEpoch) {
    super(`LIM2 RPC error [${code}]: ${message}`);
    this.name = "Lim2RpcError";
    this.code = code;
    this.rpcMessage = message;
    this.reqId = reqId;
    this.settingsEpoch = settingsEpoch;
  }
}

/**
 * Persistent single-socket duplex client for the LIM2 named-pipe / Unix-socket protocol.
 * Automatically strips, caches, and notifies listeners of interleaved ServerFrame::Push(SettingsChanged).
 */
export class Lim2Client {
  constructor() {
    this.sock = null;
    this.recvBuf = Buffer.alloc(0);
    this.nextReqId = 1;
    this.pending = new Map();
    this.settingsListeners = new Set();
    this.latestSettings = null;
    this.settingsEpoch = 0;
    this.closed = false;
  }

  onSettingsChanged(listener) {
    this.settingsListeners.add(listener);
    return () => this.settingsListeners.delete(listener);
  }

  connect(pipePath, { timeoutMs = 10000 } = {}) {
    if (this.sock) {
      return Promise.reject(new Error("Lim2Client is already connected"));
    }
    this.closed = false;
    return new Promise((resolve, reject) => {
      let settled = false;
      const sock = net.connect(pipePath);
      this.sock = sock;

      const timer = setTimeout(() => {
        if (!settled) {
          settled = true;
          sock.destroy();
          this.sock = null;
          reject(new Error(`LIM2 connect timeout after ${timeoutMs}ms: ${pipePath}`));
        }
      }, timeoutMs);

      sock.on("connect", () => {
        if (typeof sock.setNoDelay === "function") {
          sock.setNoDelay(true);
        }
        clearTimeout(timer);
        if (!settled) {
          settled = true;
          resolve(this);
        }
      });

      sock.on("data", (chunk) => this._onData(chunk));

      sock.on("error", (err) => {
        clearTimeout(timer);
        if (!settled) {
          settled = true;
          this.sock = null;
          reject(err);
          return;
        }
        this._rejectAll(err);
      });

      sock.on("close", () => {
        clearTimeout(timer);
        this.sock = null;
        if (!this.closed) {
          this._rejectAll(new Error("LIM2 connection closed unexpectedly"));
        }
      });
    });
  }

  _onData(chunk) {
    this.recvBuf =
      this.recvBuf.length === 0 ? chunk : Buffer.concat([this.recvBuf, chunk]);

    while (this.recvBuf.length >= HEADER_BYTES) {
      if (
        this.recvBuf[0] !== LIM2_MAGIC[0] ||
        this.recvBuf[1] !== LIM2_MAGIC[1] ||
        this.recvBuf[2] !== LIM2_MAGIC[2] ||
        this.recvBuf[3] !== LIM2_MAGIC[3]
      ) {
        const err = new Error(
          `Bad LIM2 frame magic: ${this.recvBuf.subarray(0, 4).toString("hex")}`,
        );
        this._rejectAll(err);
        this.close();
        return;
      }

      const payloadLen = this.recvBuf.readUInt32LE(4);
      if (payloadLen > MAX_FRAME_BYTES) {
        const err = new Error(
          `LIM2 frame exceeds max size: ${payloadLen} > ${MAX_FRAME_BYTES}`,
        );
        this._rejectAll(err);
        this.close();
        return;
      }

      const totalLen = HEADER_BYTES + payloadLen;
      if (this.recvBuf.length < totalLen) {
        return;
      }

      const payload = this.recvBuf.subarray(HEADER_BYTES, totalLen);
      this.recvBuf =
        this.recvBuf.length === totalLen
          ? Buffer.alloc(0)
          : Buffer.from(this.recvBuf.subarray(totalLen));

      let frame;
      try {
        frame = decodeLim2ServerFrame(payload);
      } catch (err) {
        this._rejectAll(err);
        this.close();
        return;
      }

      if (frame.kind === "Push") {
        if (frame.push.type === "SettingsChanged") {
          this.settingsEpoch = frame.push.settingsEpoch;
          this.latestSettings = frame.push.settings;
          for (const listener of this.settingsListeners) {
            try {
              listener(frame.push);
            } catch {
              // Isolate listener errors from protocol loop.
            }
          }
        }
        continue;
      }

      const key = String(frame.reqId);
      const entry = this.pending.get(key);
      if (!entry) {
        continue;
      }
      this.pending.delete(key);
      clearTimeout(entry.timer);
      this.settingsEpoch = frame.settingsEpoch;

      if (frame.err) {
        entry.reject(
          new Lim2RpcError(
            frame.err.code,
            frame.err.message,
            frame.reqId,
            frame.settingsEpoch,
          ),
        );
      } else {
        if (frame.ok.type === "Welcome" || frame.ok.type === "Settings") {
          this.latestSettings = frame.ok.settings;
        }
        entry.resolve({
          reqId: frame.reqId,
          settingsEpoch: frame.settingsEpoch,
          ok: frame.ok,
          reqBytes: entry.reqBytes,
          respBytes: totalLen,
        });
      }
    }
  }

  _rejectAll(err) {
    for (const entry of this.pending.values()) {
      clearTimeout(entry.timer);
      entry.reject(err);
    }
    this.pending.clear();
  }

  sendRaw(msg, { timeoutMs = 15000 } = {}) {
    if (!this.sock || this.closed) {
      return Promise.reject(new Error("Lim2Client is not connected"));
    }
    const reqId = this.nextReqId++;
    const frame = encodeLim2ClientFrame(reqId, msg);
    const key = String(reqId);

    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        if (this.pending.delete(key)) {
          reject(new Error(`LIM2 request timeout (${msg.type}, reqId=${reqId})`));
        }
      }, timeoutMs);

      this.pending.set(key, {
        resolve,
        reject,
        timer,
        reqBytes: frame.length,
      });

      this.sock.write(frame, (err) => {
        if (err && this.pending.delete(key)) {
          clearTimeout(timer);
          reject(err);
        }
      });
    });
  }

  hello({ sessionId = "", warmup = false, protoVer = LIM2_PROTO_VERSION, timeoutMs } = {}) {
    return this.sendRaw({ type: "Hello", protoVer, sessionId, warmup }, { timeoutMs });
  }

  queryCandidates({ sessionId, generation, rawKeys, limit = 512, timeoutMs }) {
    return this.sendRaw(
      { type: "QueryCandidates", sessionId, generation, rawKeys, limit },
      { timeoutMs },
    );
  }

  cancelGeneration({ sessionId, upToGeneration, timeoutMs }) {
    return this.sendRaw(
      { type: "CancelGeneration", sessionId, upToGeneration },
      { timeoutMs },
    );
  }

  commit({ sessionId, text, isNew = true, update = true, learn = true, timeoutMs }) {
    return this.sendRaw(
      { type: "Commit", sessionId, text, isNew, update, learn },
      { timeoutMs },
    );
  }

  resetSession({ sessionId, timeoutMs }) {
    return this.sendRaw({ type: "ResetSession", sessionId }, { timeoutMs });
  }

  getSettings({ timeoutMs } = {}) {
    return this.sendRaw({ type: "GetSettings" }, { timeoutMs });
  }

  patchSettings(patch, { timeoutMs } = {}) {
    return this.sendRaw({ type: "PatchSettings", patch }, { timeoutMs });
  }

  ping({ timeoutMs } = {}) {
    return this.sendRaw({ type: "Ping" }, { timeoutMs });
  }

  close() {
    this.closed = true;
    this._rejectAll(new Error("Lim2Client closed"));
    if (this.sock) {
      this.sock.destroy();
      this.sock = null;
    }
  }
}

// CLI self-test entrypoint invoked by crates/llm-ime-proto/tests/lim2_golden.rs
function isMainModule() {
  if (!process.argv[1]) return false;
  return path.resolve(fileURLToPath(import.meta.url)) === path.resolve(process.argv[1]);
}

if (isMainModule()) {
  const mode = process.argv[2];
  const arg = process.argv[3];
  if (mode === "--selftest-encode") {
    const spec = JSON.parse(arg);
    const frame = encodeLim2ClientFrame(spec.reqId, spec.msg);
    process.stdout.write(frame.toString("hex"));
  } else if (mode === "--selftest-decode") {
    const payload = Buffer.from(arg, "hex");
    const decoded = decodeLim2ServerFrame(payload);
    process.stdout.write(
      JSON.stringify(decoded, (_k, v) => (typeof v === "bigint" ? v.toString() : v)),
    );
  } else {
    process.stderr.write(
      "Usage: node lim2-client.mjs --selftest-encode <json> | --selftest-decode <hex-payload>\n",
    );
    process.exitCode = 2;
  }
}
