use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

pub type TokenId = i32;
pub type KvPos = i32;

/// Compute device class matching `DeviceKindName` in the C++ backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    #[default]
    Cpu,
    IGpu,
    Npu,
    DGpu,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Cpu => "cpu",
            DeviceKind::IGpu => "igpu",
            DeviceKind::Npu => "npu",
            DeviceKind::DGpu => "dgpu",
        }
    }
}

/// Option A backend selector: CPU, Vulkan, CUDA, or Metal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DeviceBackend {
    #[default]
    Cpu,
    Vulkan,
    Cuda,
    Metal,
}

impl DeviceBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceBackend::Cpu => "cpu",
            DeviceBackend::Vulkan => "vulkan",
            DeviceBackend::Cuda => "cuda",
            DeviceBackend::Metal => "metal",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub kind: DeviceKind,
    pub backend: DeviceBackend,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openvino_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub available: bool,
}

impl Default for DeviceInfo {
    fn default() -> Self {
        Self::mock_cpu()
    }
}

impl DeviceInfo {
    pub fn mock_cpu() -> Self {
        Self {
            kind: DeviceKind::Cpu,
            backend: DeviceBackend::Cpu,
            name: "mock-cpu".to_string(),
            openvino_device: None,
            note: None,
            available: true,
        }
    }
}

/// Cooperative cancellation token bound to a single `QueryCandidates` request.
/// Triggered when `disconnected` is set or `watermark >= generation`.
#[derive(Debug, Clone)]
pub struct CancelToken {
    watermark: Arc<AtomicU64>,
    generation: u64,
    disconnected: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new(watermark: Arc<AtomicU64>, generation: u64, disconnected: Arc<AtomicBool>) -> Self {
        Self {
            watermark,
            generation,
            disconnected,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
            || self.watermark.load(Ordering::Acquire) >= self.generation
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// Abstract inference engine interface decoupling linguistic/session logic from C FFI.
pub trait InferenceEngine: Send {
    fn n_vocab(&self) -> usize;
    fn n_ctx(&self) -> u32;
    fn n_batch(&self) -> u32;
    fn n_seq_max(&self) -> u32;
    fn device_info(&self) -> &DeviceInfo;
    fn tokens_evaluated(&self) -> u64;

    fn tokenize(&self, text: &str, add_special: bool, parse_special: bool) -> Vec<TokenId>;
    fn detokenize(&self, tokens: &[TokenId]) -> String;
    /// Returns raw token bytes without UTF-8 lossy replacement for continuation-byte alignment.
    fn token_piece_bytes(&self, token: TokenId) -> Vec<u8>;
    fn build_prompt(&self, system_prompt: &str) -> Vec<TokenId>;

    /// Atomic chunked decode returning full-vocabulary next-token probabilities.
    /// Rolls KV back to `base` and returns `None` on cancellation, overflow, or failure.
    fn eval_next(&mut self, tokens: &[TokenId], cancel: Option<&CancelToken>) -> Option<Vec<f32>>;

    fn n_past(&self) -> KvPos;
    fn set_n_past(&mut self, pos: KvPos);
    fn memory_clear(&mut self);
    /// Removes KV entries in `[p0, p1)`; `p1 < 0` means through the end, setting `n_past = p0`.
    fn seq_rm(&mut self, p0: KvPos, p1: KvPos);
    fn save_seq_state(&mut self) -> Vec<u8>;
    /// Clears memory and sets `n_past = 0` on entry and on failure.
    fn load_seq_state(&mut self, data: &[u8]) -> bool;
}

const MOCK_KV_MAGIC: &[u8; 8] = b"MOCKKV01";

type ChunkHook = Box<dyn FnMut(usize, &[TokenId]) + Send>;

/// Deterministic in-memory `InferenceEngine` for unit and integration tests.
pub struct MockInferenceEngine {
    pieces: Vec<Vec<u8>>,
    piece_to_id: HashMap<Vec<u8>, TokenId>,
    n_ctx: u32,
    n_batch: u32,
    n_seq_max: u32,
    device: DeviceInfo,
    kv_tokens: Vec<TokenId>,
    n_past: KvPos,
    tokens_evaluated: u64,
    next_probs: Option<Vec<f32>>,
    fail_on_eval: bool,
    fail_on_chunk: Option<usize>,
    on_chunk: Option<ChunkHook>,
}

impl MockInferenceEngine {
    pub fn new(n_ctx: u32, n_batch: u32) -> Self {
        Self {
            pieces: Vec::new(),
            piece_to_id: HashMap::new(),
            n_ctx,
            n_batch: n_batch.max(1),
            n_seq_max: 1,
            device: DeviceInfo::mock_cpu(),
            kv_tokens: Vec::new(),
            n_past: 0,
            tokens_evaluated: 0,
            next_probs: None,
            fail_on_eval: false,
            fail_on_chunk: None,
            on_chunk: None,
        }
    }

    pub fn with_vocab(pieces: Vec<Vec<u8>>, n_ctx: u32, n_batch: u32) -> Self {
        let mut engine = Self::new(n_ctx, n_batch);
        for piece in pieces {
            engine.register_token_bytes(piece);
        }
        engine
    }

    pub fn register_token_bytes(&mut self, bytes: Vec<u8>) -> TokenId {
        if let Some(&id) = self.piece_to_id.get(&bytes) {
            return id;
        }
        let id = self.pieces.len() as TokenId;
        self.piece_to_id.insert(bytes.clone(), id);
        self.pieces.push(bytes);
        id
    }

    pub fn register_token_str(&mut self, s: &str) -> TokenId {
        self.register_token_bytes(s.as_bytes().to_vec())
    }

    pub fn set_device_info(&mut self, info: DeviceInfo) {
        self.device = info;
    }

    pub fn set_next_probs(&mut self, probs: Vec<f32>) {
        self.next_probs = Some(probs);
    }

    pub fn set_fail_eval_next(&mut self, fail: bool) {
        self.fail_on_eval = fail;
    }

    pub fn set_fail_on_chunk(&mut self, chunk_index: Option<usize>) {
        self.fail_on_chunk = chunk_index;
    }

    pub fn set_on_chunk<F>(&mut self, hook: F)
    where
        F: FnMut(usize, &[TokenId]) + Send + 'static,
    {
        self.on_chunk = Some(Box::new(hook));
    }

    pub fn clear_on_chunk(&mut self) {
        self.on_chunk = None;
    }

    pub fn kv_tokens(&self) -> &[TokenId] {
        &self.kv_tokens
    }

    fn default_probs(&self) -> Vec<f32> {
        let n = self.pieces.len();
        if n == 0 {
            return Vec::new();
        }
        vec![1.0_f32 / n as f32; n]
    }
}

impl Default for MockInferenceEngine {
    fn default() -> Self {
        Self::new(4096, 512)
    }
}

impl InferenceEngine for MockInferenceEngine {
    fn n_vocab(&self) -> usize {
        self.pieces.len()
    }

    fn n_ctx(&self) -> u32 {
        self.n_ctx
    }

    fn n_batch(&self) -> u32 {
        self.n_batch
    }

    fn n_seq_max(&self) -> u32 {
        self.n_seq_max
    }

    fn device_info(&self) -> &DeviceInfo {
        &self.device
    }

    fn tokens_evaluated(&self) -> u64 {
        self.tokens_evaluated
    }

    fn tokenize(&self, text: &str, _add_special: bool, _parse_special: bool) -> Vec<TokenId> {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let mut matched: Option<(usize, TokenId)> = None;
            let max_len = (bytes.len() - i).min(64);
            for len in (1..=max_len).rev() {
                if let Some(&id) = self.piece_to_id.get(&bytes[i..i + len]) {
                    matched = Some((len, id));
                    break;
                }
            }
            if let Some((len, id)) = matched {
                out.push(id);
                i += len;
            } else {
                i += 1;
            }
        }
        out
    }

    fn detokenize(&self, tokens: &[TokenId]) -> String {
        let mut bytes = Vec::new();
        for &tok in tokens {
            bytes.extend_from_slice(&self.token_piece_bytes(tok));
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn token_piece_bytes(&self, token: TokenId) -> Vec<u8> {
        if token < 0 {
            return Vec::new();
        }
        self.pieces
            .get(token as usize)
            .cloned()
            .unwrap_or_default()
    }

    fn build_prompt(&self, system_prompt: &str) -> Vec<TokenId> {
        self.tokenize(system_prompt, true, true)
    }

    fn eval_next(&mut self, tokens: &[TokenId], cancel: Option<&CancelToken>) -> Option<Vec<f32>> {
        if tokens.is_empty() {
            return None;
        }
        let base = self.n_past.max(0);
        if (base as usize).saturating_add(tokens.len()) > self.n_ctx as usize {
            return None;
        }
        if self.fail_on_eval {
            return None;
        }

        let batch = self.n_batch.max(1) as usize;
        for (chunk_idx, chunk) in tokens.chunks(batch).enumerate() {
            if let Some(hook) = self.on_chunk.as_mut() {
                hook(chunk_idx, chunk);
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                self.seq_rm(base, -1);
                return None;
            }
            if self.fail_on_chunk == Some(chunk_idx) {
                self.seq_rm(base, -1);
                return None;
            }
            self.kv_tokens.extend_from_slice(chunk);
            self.n_past = self.n_past.saturating_add(chunk.len() as KvPos);
            self.tokens_evaluated = self.tokens_evaluated.saturating_add(chunk.len() as u64);
        }

        if let Some(probs) = &self.next_probs {
            Some(probs.clone())
        } else {
            Some(self.default_probs())
        }
    }

    fn n_past(&self) -> KvPos {
        self.n_past
    }

    fn set_n_past(&mut self, pos: KvPos) {
        self.n_past = pos.max(0);
    }

    fn memory_clear(&mut self) {
        self.kv_tokens.clear();
        self.n_past = 0;
    }

    fn seq_rm(&mut self, p0: KvPos, p1: KvPos) {
        let start = p0.max(0) as usize;
        if p1 < 0 {
            if start < self.kv_tokens.len() {
                self.kv_tokens.truncate(start);
            }
            self.n_past = start as KvPos;
        } else {
            let end = (p1 as usize).min(self.kv_tokens.len());
            if start < end {
                self.kv_tokens.drain(start..end);
            }
            if self.n_past > start as KvPos {
                self.n_past = start as KvPos;
            }
        }
    }

    fn save_seq_state(&mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + self.kv_tokens.len() * 4);
        out.extend_from_slice(MOCK_KV_MAGIC);
        let len = self.kv_tokens.len() as u32;
        out.extend_from_slice(&len.to_le_bytes());
        let mut checksum: u32 = 0;
        for &tok in &self.kv_tokens {
            let bytes = tok.to_le_bytes();
            out.extend_from_slice(&bytes);
            checksum = checksum.wrapping_mul(31).wrapping_add(tok as u32);
        }
        out.extend_from_slice(&checksum.to_le_bytes());
        out
    }

    fn load_seq_state(&mut self, data: &[u8]) -> bool {
        self.memory_clear();
        if data.len() < 16 || &data[..8] != MOCK_KV_MAGIC {
            return false;
        }
        let len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        let expected_size = match len.checked_mul(4).and_then(|n| n.checked_add(16)) {
            Some(sz) => sz,
            None => return false,
        };
        if data.len() != expected_size {
            return false;
        }
        let mut tokens = Vec::with_capacity(len);
        let mut checksum: u32 = 0;
        let mut offset = 12;
        for _ in 0..len {
            let tok = i32::from_le_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ]);
            checksum = checksum.wrapping_mul(31).wrapping_add(tok as u32);
            tokens.push(tok);
            offset += 4;
        }
        let stored_checksum = u32::from_le_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]);
        if stored_checksum != checksum {
            return false;
        }
        self.kv_tokens = tokens;
        // Contract: caller must explicitly call set_n_past() after load_seq_state().
        self.n_past = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_backend_serializes_option_a_lowercase() {
        assert_eq!(serde_json::to_string(&DeviceBackend::Cpu).unwrap(), "\"cpu\"");
        assert_eq!(
            serde_json::to_string(&DeviceBackend::Vulkan).unwrap(),
            "\"vulkan\""
        );
        assert_eq!(
            serde_json::to_string(&DeviceBackend::Cuda).unwrap(),
            "\"cuda\""
        );
        assert_eq!(
            serde_json::to_string(&DeviceBackend::Metal).unwrap(),
            "\"metal\""
        );
        assert_eq!(DeviceBackend::Metal.as_str(), "metal");
        assert_eq!(serde_json::to_string(&DeviceKind::IGpu).unwrap(), "\"igpu\"");
        assert_eq!(serde_json::to_string(&DeviceKind::DGpu).unwrap(), "\"dgpu\"");

        let info = DeviceInfo {
            kind: DeviceKind::IGpu,
            backend: DeviceBackend::Vulkan,
            name: "Intel Iris Xe".to_string(),
            openvino_device: None,
            note: None,
            available: true,
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("openvino_device"));
        assert!(!json.contains("note"));
        assert!(json.contains("\"backend\":\"vulkan\""));
    }

    #[test]
    fn cancel_token_triggers_on_watermark_or_disconnect() {
        let watermark = Arc::new(AtomicU64::new(0));
        let disconnected = Arc::new(AtomicBool::new(false));
        let token = CancelToken::new(Arc::clone(&watermark), 5, Arc::clone(&disconnected));
        assert!(!token.is_cancelled());

        watermark.store(4, Ordering::Release);
        assert!(!token.is_cancelled());

        watermark.store(5, Ordering::Release);
        assert!(token.is_cancelled());

        watermark.store(0, Ordering::Release);
        assert!(!token.is_cancelled());

        disconnected.store(true, Ordering::Release);
        assert!(token.is_cancelled());
    }

    #[test]
    fn mock_engine_chunked_cancel_and_failure_roll_back_kv() {
        let mut engine = MockInferenceEngine::with_vocab(
            vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec()],
            32,
            2,
        );
        assert!(engine.eval_next(&[0], None).is_some());
        assert_eq!(engine.n_past(), 1);

        let watermark = Arc::new(AtomicU64::new(0));
        let wm_hook = Arc::clone(&watermark);
        let disconnected = Arc::new(AtomicBool::new(false));
        let cancel = CancelToken::new(watermark, 1, disconnected);
        engine.set_on_chunk(move |chunk_idx, _| {
            if chunk_idx == 1 {
                wm_hook.store(1, Ordering::Release);
            }
        });

        let res = engine.eval_next(&[0, 1, 2, 3], Some(&cancel));
        assert!(res.is_none());
        assert_eq!(engine.n_past(), 1);
        assert_eq!(engine.kv_tokens(), &[0]);

        engine.clear_on_chunk();
        engine.set_fail_eval_next(true);
        assert!(engine.eval_next(&[1, 2], None).is_none());
        assert_eq!(engine.n_past(), 1);
        assert_eq!(engine.kv_tokens(), &[0]);

        engine.set_fail_eval_next(false);
        engine.set_fail_on_chunk(Some(1));
        assert!(engine.eval_next(&[1, 2, 3], None).is_none());
        assert_eq!(engine.n_past(), 1);
        assert_eq!(engine.kv_tokens(), &[0]);
    }

    #[test]
    fn mock_engine_kv_snapshot_roundtrip_and_corruption() {
        let mut engine = MockInferenceEngine::with_vocab(vec![b"x".to_vec(), b"y".to_vec()], 16, 4);
        assert!(engine.eval_next(&[0, 1, 0], None).is_some());
        let snap = engine.save_seq_state();
        engine.memory_clear();
        assert_eq!(engine.n_past(), 0);
        assert!(engine.kv_tokens().is_empty());

        assert!(engine.load_seq_state(&snap));
        assert_eq!(engine.n_past(), 0);
        assert_eq!(engine.kv_tokens(), &[0, 1, 0]);
        engine.set_n_past(3);
        assert_eq!(engine.n_past(), 3);

        let mut corrupt = snap.clone();
        if let Some(last) = corrupt.last_mut() {
            *last ^= 0xFF;
        }
        assert!(!engine.load_seq_state(&corrupt));
        assert_eq!(engine.n_past(), 0);
        assert!(engine.kv_tokens().is_empty());

        assert!(!engine.load_seq_state(&snap[..8]));
        assert_eq!(engine.n_past(), 0);
        assert!(engine.kv_tokens().is_empty());
    }
}
