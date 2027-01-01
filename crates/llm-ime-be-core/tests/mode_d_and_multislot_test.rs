use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use llm_ime_be_core::{
    BASE_PROMPT, BackendCore, CancelToken, CharIndex, CharsetConverter, CommitReq, DeviceBackend,
    DeviceInfo, DeviceKind, Dict, EnglishLexicon, InferenceEngine, KvPos, LinguisticAssets,
    PROMPT_USER_WORDS_CAP, TokenId, TrieBatchSpec, TrieNodeLogits, USER_PROMPT, UserLexicon,
    f16_to_f32, f32_to_f16, max_candidates_for_backend, max_trie_nodes_for_backend,
};
use llm_ime_be_core::trie_rescorer::{
    GPU_MAX_CANDIDATES, GPU_MAX_TRIE_NODES, GPU_MIXED_MAX_TRIE_NODES, max_trie_nodes_for_query,
};
use llm_ime_proto::BackendSettings;

const SLOT_SNAP_MAGIC: &[u8; 8] = b"MSLOTKV1";

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Default)]
struct EngineTelemetry {
    build_ime_calls: Vec<(String, String)>,
    eval_next_calls: usize,
    eval_trie_calls: usize,
    evaluated_trie_nodes: usize,
    seq_cp_calls: Vec<(i32, i32, KvPos, KvPos)>,
    save_slot_calls: Vec<i32>,
    load_slot_calls: Vec<i32>,
    cleared_branch_seqs: Vec<i32>,
    active_slot_switches: Vec<i32>,
}

/// Deterministic multi-slot + Tree-Attention mock implementing ONLY the shared `InferenceEngine`
/// trait contract (`0..context_slots` resident focus slots + `context_slots..total_seq_slots`
/// transient Mode D branch sequences).
struct MultiSlotTrieTestEngine {
    pieces: Vec<Vec<u8>>,
    piece_to_id: HashMap<Vec<u8>, TokenId>,
    n_ctx: u32,
    n_batch: u32,
    context_slots: u32,
    total_seq_slots: u32,
    hybrid_or_recurrent: bool,
    device: DeviceInfo,
    active_slot: i32,
    seqs: Vec<Vec<TokenId>>,
    slot_n_past: Vec<KvPos>,
    tokens_evaluated: u64,
    /// Conditional transition table: `(last_context_token_opt, next_token) -> logit_boost`.
    bigram_boosts: HashMap<(Option<TokenId>, TokenId), f32>,
    /// Substring context boosts: `(suffix_tokens, next_token) -> logit_boost`.
    suffix_boosts: Vec<(Vec<TokenId>, TokenId, f32)>,
    think_leak_on_prompt: Option<(TokenId, f32)>,
    prompt_len_marker: Option<usize>,
    telemetry: Arc<Mutex<EngineTelemetry>>,
}

impl MultiSlotTrieTestEngine {
    fn new(n_ctx: u32, context_slots: u32, total_seq_slots: u32, backend: DeviceBackend) -> Self {
        let total = total_seq_slots.max(context_slots).max(1) as usize;
        let mut eng = Self {
            pieces: Vec::new(),
            piece_to_id: HashMap::new(),
            n_ctx,
            n_batch: 512,
            context_slots: context_slots.clamp(1, 8),
            total_seq_slots: total as u32,
            hybrid_or_recurrent: false,
            device: DeviceInfo {
                kind: match backend {
                    DeviceBackend::Cpu => DeviceKind::Cpu,
                    DeviceBackend::Vulkan | DeviceBackend::Metal => DeviceKind::IGpu,
                    DeviceBackend::Cuda => DeviceKind::DGpu,
                },
                backend,
                name: format!("test-{}", backend.as_str()),
                openvino_device: None,
                note: None,
                available: true,
            },
            active_slot: 0,
            seqs: vec![Vec::new(); total],
            slot_n_past: vec![0; total],
            tokens_evaluated: 0,
            bigram_boosts: HashMap::new(),
            suffix_boosts: Vec::new(),
            think_leak_on_prompt: None,
            prompt_len_marker: None,
            telemetry: Arc::new(Mutex::new(EngineTelemetry::default())),
        };
        for b in 0u8..=255u8 {
            eng.register_token_bytes(vec![b]);
        }
        eng
    }

    fn register_token_bytes(&mut self, bytes: Vec<u8>) -> TokenId {
        if let Some(&id) = self.piece_to_id.get(&bytes) {
            return id;
        }
        let id = self.pieces.len() as TokenId;
        self.piece_to_id.insert(bytes.clone(), id);
        self.pieces.push(bytes);
        id
    }

    fn register_token_str(&mut self, s: &str) -> TokenId {
        self.register_token_bytes(s.as_bytes().to_vec())
    }

    fn add_suffix_boost(&mut self, suffix: &[TokenId], next: TokenId, delta_logit: f32) {
        self.suffix_boosts
            .push((suffix.to_vec(), next, delta_logit));
    }

    fn telemetry(&self) -> Arc<Mutex<EngineTelemetry>> {
        Arc::clone(&self.telemetry)
    }

    fn logits_for_history(&self, history: &[TokenId]) -> Vec<f32> {
        let n = self.pieces.len();
        let mut logits = vec![0.0_f32; n];

        // Optional `<think>` leak simulation when standing right at the initial prompt boundary.
        if let Some((think_tok, leak_logit)) = self.think_leak_on_prompt
            && self.prompt_len_marker == Some(history.len())
            && (think_tok as usize) < n
        {
            logits[think_tok as usize] += leak_logit;
        }

        let last = history.last().copied();
        for (&(prev_opt, next_tok), &boost) in &self.bigram_boosts {
            if prev_opt == last && (next_tok as usize) < n {
                logits[next_tok as usize] += boost;
            }
        }
        for (suffix, next_tok, boost) in &self.suffix_boosts {
            if history.ends_with(suffix) && (*next_tok as usize) < n {
                logits[*next_tok as usize] += *boost;
            }
        }
        logits
    }

    fn softmax(logits: &[f32]) -> Vec<f32> {
        let max_l = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let mut out = vec![0.0_f32; logits.len()];
        let mut sum = 0.0_f64;
        for (dst, &l) in out.iter_mut().zip(logits.iter()) {
            let e = (l - max_l).exp();
            *dst = e;
            sum += e as f64;
        }
        if sum > 0.0 {
            let inv = (1.0 / sum) as f32;
            for p in &mut out {
                *p *= inv;
            }
        }
        out
    }

    fn logsumexp(logits: &[f32]) -> f32 {
        let max_l = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let sum: f64 = logits.iter().map(|&l| (l - max_l).exp() as f64).sum();
        max_l + (sum.ln() as f32)
    }
}

impl InferenceEngine for MultiSlotTrieTestEngine {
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
        self.context_slots
    }

    fn context_slots(&self) -> u32 {
        self.context_slots
    }

    fn total_seq_slots(&self) -> u32 {
        self.total_seq_slots
    }

    fn is_hybrid_or_recurrent(&self) -> bool {
        self.hybrid_or_recurrent
    }

    fn device_info(&self) -> &DeviceInfo {
        &self.device
    }

    fn tokens_evaluated(&self) -> u64 {
        self.tokens_evaluated
    }

    fn active_slot(&self) -> i32 {
        self.active_slot
    }

    fn set_active_slot(&mut self, slot: i32) {
        assert!(
            slot >= 0 && (slot as u32) < self.context_slots,
            "active_slot {slot} out of resident range 0..{}",
            self.context_slots
        );
        self.active_slot = slot;
        self.telemetry
            .lock()
            .unwrap()
            .active_slot_switches
            .push(slot);
    }

    fn slot_n_past(&self, slot: i32) -> KvPos {
        self.slot_n_past.get(slot as usize).copied().unwrap_or(0)
    }

    fn set_slot_n_past(&mut self, slot: i32, pos: KvPos) {
        if let Some(dst) = self.slot_n_past.get_mut(slot as usize) {
            *dst = pos.max(0);
        }
    }

    fn seq_cp_slot(&mut self, src_slot: i32, dst_slot: i32, p0: KvPos, p1: KvPos) -> bool {
        if src_slot < 0
            || dst_slot < 0
            || (src_slot as usize) >= self.seqs.len()
            || (dst_slot as usize) >= self.seqs.len()
        {
            return false;
        }
        let start = p0.max(0) as usize;
        let src_vec = &self.seqs[src_slot as usize];
        let end = if p1 < 0 {
            src_vec.len()
        } else {
            (p1 as usize).min(src_vec.len())
        };
        if start > end {
            return false;
        }
        let slice = src_vec[start..end].to_vec();
        let dst_vec = &mut self.seqs[dst_slot as usize];
        if dst_vec.len() < start {
            return false;
        }
        dst_vec.truncate(start);
        dst_vec.extend_from_slice(&slice);
        self.slot_n_past[dst_slot as usize] = dst_vec.len() as KvPos;
        self.telemetry
            .lock()
            .unwrap()
            .seq_cp_calls
            .push((src_slot, dst_slot, p0, p1));
        true
    }

    fn seq_rm_slot(&mut self, slot: i32, p0: KvPos, p1: KvPos) {
        let Some(seq) = self.seqs.get_mut(slot as usize) else {
            return;
        };
        if p0 < 0 {
            seq.clear();
            self.slot_n_past[slot as usize] = 0;
            return;
        }
        let start = p0 as usize;
        if p1 < 0 {
            if start < seq.len() {
                seq.truncate(start);
            }
            self.slot_n_past[slot as usize] = start.min(seq.len()) as KvPos;
        } else {
            let end = (p1 as usize).min(seq.len());
            if start < end {
                seq.drain(start..end);
            }
            self.slot_n_past[slot as usize] = seq.len() as KvPos;
        }
    }

    fn clear_branch_seqs(&mut self, branch_seqs: &[i32]) {
        let resident = self.context_slots as i32;
        let mut tel = self.telemetry.lock().unwrap();
        for &s in branch_seqs {
            assert!(
                s >= resident,
                "clear_branch_seqs MUST NEVER touch resident slot {s} (< {resident})!"
            );
            if let Some(seq) = self.seqs.get_mut(s as usize) {
                seq.clear();
                self.slot_n_past[s as usize] = 0;
            }
            tel.cleared_branch_seqs.push(s);
        }
    }

    fn save_seq_state_slot(&mut self, slot: i32) -> Vec<u8> {
        self.telemetry.lock().unwrap().save_slot_calls.push(slot);
        let Some(tokens) = self.seqs.get(slot as usize) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(12 + tokens.len() * 4);
        out.extend_from_slice(SLOT_SNAP_MAGIC);
        out.extend_from_slice(&(tokens.len() as u32).to_le_bytes());
        for &t in tokens {
            out.extend_from_slice(&t.to_le_bytes());
        }
        out
    }

    fn load_seq_state_slot(&mut self, slot: i32, data: &[u8]) -> bool {
        self.telemetry.lock().unwrap().load_slot_calls.push(slot);
        if slot < 0 || (slot as usize) >= self.seqs.len() {
            return false;
        }
        self.seqs[slot as usize].clear();
        self.slot_n_past[slot as usize] = 0;
        if data.len() < 12 || &data[..8] != SLOT_SNAP_MAGIC {
            return false;
        }
        let len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        if data.len() != 12 + len * 4 {
            return false;
        }
        let mut toks = Vec::with_capacity(len);
        for i in 0..len {
            let off = 12 + i * 4;
            toks.push(i32::from_le_bytes([
                data[off],
                data[off + 1],
                data[off + 2],
                data[off + 3],
            ]));
        }
        self.slot_n_past[slot as usize] = toks.len() as KvPos;
        self.seqs[slot as usize] = toks;
        true
    }

    fn tokenize(&self, text: &str, _add_special: bool, _parse_special: bool) -> Vec<TokenId> {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < bytes.len() {
            let max_len = (bytes.len() - i).min(64);
            let mut matched = None;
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
        for &t in tokens {
            bytes.extend_from_slice(&self.token_piece_bytes(t));
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn token_piece_bytes(&self, token: TokenId) -> Vec<u8> {
        if token < 0 {
            return Vec::new();
        }
        self.pieces.get(token as usize).cloned().unwrap_or_default()
    }

    fn build_prompt(&self, system_prompt: &str) -> Vec<TokenId> {
        self.tokenize(system_prompt, true, true)
    }

    fn build_ime_prompt(&self, system_prompt: &str, user_prompt: &str) -> Vec<TokenId> {
        self.telemetry
            .lock()
            .unwrap()
            .build_ime_calls
            .push((system_prompt.to_string(), user_prompt.to_string()));
        let rendered = format!(
            "<|im_start|>system\n{system_prompt}<|im_end|>\n<|im_start|>user\n{user_prompt}<|im_end|>\n<|im_start|>assistant\n"
        );
        self.tokenize(&rendered, true, true)
    }

    fn eval_next(&mut self, tokens: &[TokenId], cancel: Option<&CancelToken>) -> Option<Vec<f32>> {
        if tokens.is_empty() || cancel.is_some_and(CancelToken::is_cancelled) {
            return None;
        }
        let slot = self.active_slot as usize;
        let base = self.slot_n_past[slot].max(0) as usize;
        if base + tokens.len() > self.n_ctx as usize {
            return None;
        }
        self.seqs[slot].truncate(base);
        self.seqs[slot].extend_from_slice(tokens);
        self.slot_n_past[slot] = self.seqs[slot].len() as KvPos;
        self.tokens_evaluated += tokens.len() as u64;
        self.telemetry.lock().unwrap().eval_next_calls += 1;

        let logits = self.logits_for_history(&self.seqs[slot]);
        Some(Self::softmax(&logits))
    }

    fn eval_trie_batch(
        &mut self,
        spec: &TrieBatchSpec,
        cancel: Option<&CancelToken>,
    ) -> Option<Vec<TrieNodeLogits>> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return None;
        }
        let resident = self.context_slots as i32;
        let total = self.total_seq_slots as i32;

        // 1. Apply branch copies: strictly verify dst_seq is transient (>= context_slots),
        // clear dst_seq first, and copy `[0, copy_end_pos)` from `src_seq`.
        for &(src_seq, dst_seq, copy_end_pos) in &spec.branch_copies {
            assert!(
                dst_seq >= resident && dst_seq < total,
                "branch dst_seq {dst_seq} must be in {resident}..{total}"
            );
            self.seq_rm_slot(dst_seq, -1, -1);
            assert!(
                self.seq_cp_slot(src_seq, dst_seq, 0, copy_end_pos),
                "seq_cp_slot({src_seq} -> {dst_seq}, 0..{copy_end_pos}) failed"
            );
        }

        // 2. Verify llama-batch coupled-sequence invariant (`seq_pos_max` equality before each
        // shared node AND topological ordering) while advancing branch sequences!
        let mut out = Vec::new();
        for (node_index, node) in spec.nodes.iter().enumerate() {
            assert!(
                !node.seq_ids.is_empty(),
                "TrieEvalNode {node_index} has empty seq_ids"
            );
            let first_seq = node.seq_ids[0];
            let expected_len = self.seqs[first_seq as usize].len();
            assert_eq!(
                expected_len as KvPos, node.pos,
                "TrieEvalNode {node_index} pos={} != seq[{}] len={}",
                node.pos, first_seq, expected_len
            );
            for &s in &node.seq_ids {
                assert!(
                    s >= resident && s < total,
                    "TrieEvalNode seq_id {s} violated transient bound >= {resident}"
                );
                assert_eq!(
                    self.seqs[s as usize].len(),
                    expected_len,
                    "llama-batch coupled seq divergence between {first_seq} and {s}!"
                );
                self.seqs[s as usize].push(node.token);
                self.slot_n_past[s as usize] = self.seqs[s as usize].len() as KvPos;
            }
            self.tokens_evaluated += 1;
            if node.want_logits {
                let logits = self.logits_for_history(&self.seqs[first_seq as usize]);
                let log_z = Self::logsumexp(&logits);
                out.push(TrieNodeLogits {
                    node_index,
                    log_z,
                    logits,
                });
            }
        }

        let mut tel = self.telemetry.lock().unwrap();
        tel.eval_trie_calls += 1;
        tel.evaluated_trie_nodes += spec.nodes.len();
        Some(out)
    }

    fn n_past(&self) -> KvPos {
        self.slot_n_past(self.active_slot)
    }

    fn set_n_past(&mut self, pos: KvPos) {
        self.set_slot_n_past(self.active_slot, pos);
    }

    fn memory_clear(&mut self) {
        for s in &mut self.seqs {
            s.clear();
        }
        self.slot_n_past.fill(0);
    }

    fn seq_rm(&mut self, p0: KvPos, p1: KvPos) {
        self.seq_rm_slot(self.active_slot, p0, p1);
    }

    fn save_seq_state(&mut self) -> Vec<u8> {
        self.save_seq_state_slot(self.active_slot)
    }

    fn load_seq_state(&mut self, data: &[u8]) -> bool {
        self.load_seq_state_slot(self.active_slot, data)
    }
}

fn build_test_assets() -> (Arc<LinguisticAssets>, TempDirGuard) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "llm_ime_mode_d_assets_{}_{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let y8105 = dir.join("8105.dict.yaml");
    let y41448 = dir.join("41448.dict.yaml");

    let chars = [
        ("人", "ren"),
        ("类", "lei"),
        ("设", "she"),
        ("计", "ji"),
        ("的", "de"),
        ("极", "ji"),
        ("限", "xian"),
        ("不", "bu"),
        ("在", "zai"),
        ("再", "zai"),
        ("公", "gong"),
        ("共", "gong"),
        ("式", "shi"),
        ("识", "shi"),
        ("目", "mu"),
        ("前", "qian"),
        ("感", "gan"),
        ("觉", "jue"),
        ("幕", "mu"),
        ("墙", "qiang"),
        ("按", "an"),
        ("脚", "jue"),
        ("今", "jin"),
        ("天", "tian"),
        ("气", "qi"),
        ("很", "hen"),
        ("好", "hao"),
        ("应", "ying"),
        ("该", "gai"),
        ("因", "yin"),
        ("端", "duan"),
        ("侧", "ce"),
        ("推", "tui"),
        ("理", "li"),
        ("论", "lun"),
        ("文", "wen"),
        ("谈", "tan"),
        ("判", "pan"),
        ("甲", "jia"),
        ("乙", "yi"),
        ("丙", "bing"),
        ("丁", "ding"),
        ("北", "bei"),
        ("京", "jing"),
        ("比", "bi"),
        ("较", "jiao"),
        ("涉", "she"),
        ("及", "ji"),
        ("社", "she"),
        ("稷", "ji"),
        ("工", "gong"),
        ("时", "shi"),
        ("排", "pai"),
        ("班", "ban"),
    ];
    let mut yaml = String::from("# test\n");
    for (c, py) in chars {
        yaml.push_str(&format!("{c}\t{py}\t1000\n"));
    }
    fs::write(&y8105, yaml).unwrap();
    fs::write(&y41448, "# empty\n").unwrap();

    let tsv = "\
人类\tren lei\t300000\n\
设计\tshe ji\t250000\n\
的\tde\t5000000\n\
极限\tji xian\t120000\n\
不再\tbu zai\t147000\n\
不在\tbu zai\t52\n\
公式\tgong shi\t55000\n\
共识\tgong shi\t45000\n\
幕墙\tmu qiang\t80000\n\
按脚\tan jue\t60000\n\
目前\tmu qian\t40000\n\
感觉\tgan jue\t50000\n\
今天\tjin tian\t400000\n\
天气\ttian qi\t300000\n\
天汽\ttian qi\t250000\n\
很好\then hao\t350000\n\
应该\tying gai\t800000\n\
论文\tlun wen\t100000\n\
谈判\ttan pan\t100000\n\
北京\tbei jing\t1204558\n\
比较\tbi jiao\t688857\n\
涉及\tshe ji\t210000\n\
社稷\tshe ji\t800\n\
工时\tgong shi\t42000\n\
排班\tpai ban\t80000\n\
";
    let dict = Dict::from_tsv(tsv);
    let ci = CharIndex::load_from_paths(&y8105, &y41448, |ch| dict.char_frequency(ch)).unwrap();
    let english = EnglishLexicon::from_str_list("gpu\nnvidia\npowershell\n");
    let assets = Arc::new(LinguisticAssets::new(
        dict,
        ci,
        CharsetConverter::empty(),
        english,
    ));
    (assets, TempDirGuard(dir))
}

fn register_vocabulary(eng: &mut MultiSlotTrieTestEngine) {
    for tok in [
        "<|im_start|>",
        "<|im_end|>",
        "system",
        "user",
        "assistant",
        "<think>",
        "</think>",
        "人",
        "类",
        "人类",
        "gpu",
        "nvidia",
        "设",
        "计",
        "设计",
        "的",
        "极",
        "限",
        "极限",
        "不",
        "在",
        "再",
        "不在",
        "不再",
        "公",
        "共",
        "式",
        "识",
        "公式",
        "共识",
        "目",
        "前",
        "目前",
        "感",
        "觉",
        "感觉",
        "幕",
        "墙",
        "幕墙",
        "按",
        "脚",
        "按脚",
        "今",
        "天",
        "今天",
        "气",
        "汽",
        "天气",
        "天汽",
        "很",
        "好",
        "很好",
        "应",
        "该",
        "应该",
        "因",
        "因该",
        "论文",
        "谈判",
        "端侧",
        "推理",
        "北京",
        "比较",
        "涉",
        "及",
        "涉及",
        "社",
        "稷",
        "社稷",
        "甲",
        "乙",
        "丙",
        "丁",
    ] {
        eng.register_token_str(tok);
    }
}

#[test]
fn prompt_p2_p3_clean_user_words_and_think_leak_guard() {
    // Verify overfitted `nvidia` / `不在` / `不再` example is permanently gone from BASE_PROMPT.
    assert!(!BASE_PROMPT.contains("nvidia"));
    assert!(!BASE_PROMPT.contains("不在"));
    assert!(!BASE_PROMPT.contains("不再"));
    assert!(!USER_PROMPT.is_empty());

    // f16 round-trip sanity for representative logit ranges.
    for sample in [-18.5_f32, -3.25, -0.125, 0.0, 1.75, 14.0] {
        let approx = f16_to_f32(f32_to_f16(sample));
        assert!(
            (approx - sample).abs() < 0.02,
            "f16 roundtrip drift on {sample}: got {approx}"
        );
    }

    let (assets, temp_dir) = build_test_assets();

    // 1. Clean user_words filtering rules:
    // - `应该` is in static dict with freq = 800,000 (>= 500,000).
    // - `因该` (homophonous with `应该`) at count=6 must be EXCLUDED (< 8), while count=9 survives.
    // - `端侧推理` (non-static OOV, no high-freq homophone) at count=2 excluded (< 3), at count=3 kept!
    // - `今天` (in static dict) excluded by V2 static dedup.
    let mut lex = UserLexicon::new(true);
    lex.counts_mut().insert("今天".into(), 50); // static dup -> dropped
    lex.counts_mut().insert("因该".into(), 6); // shadows 800k `应该` with count < 8 -> dropped
    lex.counts_mut().insert("端侧".into(), 2); // count < 3 -> dropped
    lex.counts_mut().insert("端侧推理".into(), 3); // genuine OOV count >= 3 -> kept!
    for i in 0..40 {
        lex.counts_mut().insert(format!("甲乙{i:02}"), 4);
    }

    // T1 `build_prompt_words(&dict, 50)` cap-50 signature & contract remains backward-compatible.
    let legacy_t1 = lex.build_prompt_words(&assets.dict, 50);
    assert!(legacy_t1.contains(&"因该".to_string()));

    // `build_clean_prompt_words` enforces count >= 3, high-freq homophone >= 8, and cap 32.
    let clean = lex.build_clean_prompt_words(&assets.dict, &assets.char_index, PROMPT_USER_WORDS_CAP);
    assert_eq!(clean.len(), PROMPT_USER_WORDS_CAP);
    assert!(!clean.contains(&"今天".to_string()));
    assert!(!clean.contains(&"因该".to_string()));
    assert!(!clean.contains(&"端侧".to_string()));

    // Raising `因该` or a custom proper noun to count >= 8 allows it through `build_clean_prompt_words`.
    lex.counts_mut().insert("因该".into(), 9);
    let clean_high = lex.build_clean_prompt_words(&assets.dict, &assets.char_index, 5);
    assert!(clean_high.contains(&"因该".to_string()));

    // Persist user-words fixture and verify `BackendCore::new` formats with `、` (no ASCII spaces in list)
    // and activates the `<think>` leak guard when `<think>` probability > 0.05!
    let uw_path = temp_dir.path().join("user-words.json");
    let mut clean_lex = UserLexicon::new(true);
    clean_lex.counts_mut().insert("端侧推理".into(), 5);
    clean_lex.counts_mut().insert("甲乙丙".into(), 4);
    clean_lex.counts_mut().insert("因该".into(), 5); // filtered out (< 8)
    clean_lex.persist(&uw_path, Some(&assets.dict)).unwrap();

    let mut engine = MultiSlotTrieTestEngine::new(1024, 2, 16, DeviceBackend::Cpu);
    register_vocabulary(&mut engine);
    let think_tok = engine.register_token_str("<think>");
    // Compute exact initial prompt token length so `think_leak_on_prompt` triggers on prompt prefill.
    let preview_sys = format!("{BASE_PROMPT}\n参考专有词（仅语境契合时采用）：端侧推理、甲乙丙");
    let base_prompt_len = engine.build_ime_prompt(&preview_sys, USER_PROMPT).len();
    engine.telemetry.lock().unwrap().build_ime_calls.clear();
    engine.prompt_len_marker = Some(base_prompt_len);
    engine.think_leak_on_prompt = Some((think_tok, 8.0)); // softmax > 0.90 >> 0.05!

    let tel = engine.telemetry();
    let settings = BackendSettings::default();
    let core = BackendCore::new(engine, Arc::clone(&assets), &settings, Some(uw_path)).unwrap();

    {
        let locked = tel.lock().unwrap();
        assert_eq!(locked.build_ime_calls.len(), 1);
        let (sys_used, usr_used) = &locked.build_ime_calls[0];
        assert_eq!(usr_used, USER_PROMPT);
        assert!(sys_used.contains("参考专有词（仅语境契合时采用）：端侧推理、甲乙丙"));
        assert!(!sys_used.contains("因该"), "count=5 homophone typo must not enter prompt");
        assert!(!sys_used.contains("应优先作为候选"));
    }

    // `<think>\n</think>\n\n` must have been appended to `prompt_tokens`!
    assert!(
        core.prompt_token_count() > base_prompt_len,
        "expected <think> suppression suffix in prompt_tokens ({} > {})",
        core.prompt_token_count(),
        base_prompt_len
    );

    // Verify `trim_context_if_needed` at ctx=1024 preserves the full `<think>`-guarded prompt prefix.
    let long_commit = "今天天气很好".repeat(220);
    let out = core.commit(CommitReq {
        session_id: "default".into(),
        text: long_commit,
        is_new: true,
        update: false,
        learn: false,
    });
    assert!(out.committed_text.is_some());
    let snap = core.context_snapshot();
    assert!(snap.context.len() < 1024 && snap.context.len() > core.prompt_token_count());
    drop(temp_dir);
}

#[test]
fn multislot_lru_zero_copy_resident_switch_donor_cp_and_eviction() {
    let (assets, temp_dir) = build_test_assets();
    let mut engine = MultiSlotTrieTestEngine::new(2048, 4, 32, DeviceBackend::Vulkan);
    register_vocabulary(&mut engine);

    let tok_lunwen = engine.register_token_str("论文");
    let tok_tanpan = engine.register_token_str("谈判");
    let tok_gongshi = engine.register_token_str("公式");
    let tok_gongshi_alt = engine.register_token_str("共识");
    engine.bigram_boosts.insert((Some(tok_lunwen), tok_gongshi), 6.0);
    engine
        .bigram_boosts
        .insert((Some(tok_tanpan), tok_gongshi_alt), 6.0);

    let tel = engine.telemetry();
    let settings = BackendSettings {
        context_slots: 4,
        ..BackendSettings::default()
    };
    let core = BackendCore::new(engine, Arc::clone(&assets), &settings, None).unwrap();

    assert_eq!(core.context_slots(), 4);
    assert_eq!(core.active_slot(), 0);
    assert_eq!(core.session_resident_slot("default"), Some(0));

    // Record startup eval_next count (1 prompt evaluation).
    let startup_evals = tel.lock().unwrap().eval_next_calls;
    assert_eq!(startup_evals, 1);

    // Activate 3 additional focus sessions (`s1`, `s2`, `s3`) filling slots 1, 2, 3 via `seq_cp_slot`!
    for (sess, expected_slot) in [("tsf-100-a", 1), ("tsf-100-b", 2), ("tsf-200-a", 3)] {
        let sw = core.activate_session(sess);
        assert!(sw.created && sw.activated);
        assert_eq!(core.active_slot(), expected_slot);
        assert_eq!(core.session_resident_slot(sess), Some(expected_slot));
    }

    {
        let locked = tel.lock().unwrap();
        assert_eq!(
            locked.eval_next_calls, startup_evals,
            "allocating free slots 1..3 must share prompt via seq_cp_slot with ZERO prompt recompute!"
        );
        assert_eq!(locked.seq_cp_calls.len(), 3);
        assert!(locked.save_slot_calls.is_empty(), "no slot eviction yet");
        assert!(locked.load_slot_calls.is_empty(), "no cold load yet");
    }

    // Commit distinct context into `tsf-100-a` ("论文") vs `tsf-100-b` ("谈判").
    core.commit(CommitReq {
        session_id: "tsf-100-a".into(),
        text: "论文".into(),
        is_new: true,
        update: false,
        learn: false,
    });
    core.commit(CommitReq {
        session_id: "tsf-100-b".into(),
        text: "谈判".into(),
        is_new: true,
        update: false,
        learn: false,
    });

    // Rapidly bounce focus between the 4 resident sessions: ZERO save/load_seq_state_slot calls!
    let saves_before = tel.lock().unwrap().save_slot_calls.len();
    let loads_before = tel.lock().unwrap().load_slot_calls.len();

    let cands_a = core.candidates_full("tsf-100-a", "gongshi");
    assert_eq!(cands_a[0].word, "公式", "tsf-100-a ('论文') must rank 公式 #1");
    assert_eq!(core.active_slot(), 1);

    let cands_b = core.candidates_full("tsf-100-b", "gongshi");
    assert_eq!(cands_b[0].word, "共识", "tsf-100-b ('谈判') must rank 共识 #1");
    assert_eq!(core.active_slot(), 2);

    core.activate_session("default");
    assert_eq!(core.active_slot(), 0);
    core.activate_session("tsf-200-a");
    assert_eq!(core.active_slot(), 3);

    // Touch `tsf-100-a`, `default`, `tsf-200-a` so `tsf-100-b` (slot 2) becomes the LRU victim!
    core.activate_session("tsf-100-a");
    core.activate_session("default");
    core.activate_session("tsf-200-a");

    assert_eq!(tel.lock().unwrap().save_slot_calls.len(), saves_before);
    assert_eq!(tel.lock().unwrap().load_slot_calls.len(), loads_before);

    // Now activate a 5th session `tsf-300-new`: must evict LRU slot 2 (`tsf-100-b`) to cold snapshot!
    let sw5 = core.activate_session("tsf-300-new");
    assert!(sw5.created && sw5.activated);
    assert_eq!(core.active_slot(), 2);
    assert_eq!(core.session_resident_slot("tsf-100-b"), None);
    assert_eq!(core.session_has_kv("tsf-100-b"), Some(true));
    assert_eq!(tel.lock().unwrap().save_slot_calls, vec![2]);

    // Switch back to cold `tsf-100-b`: must evict new LRU (`tsf-100-a`, slot 1) and restore `tsf-100-b`
    // from its cold KV snapshot with its `"谈判"` context intact!
    let sw_restore = core.activate_session("tsf-100-b");
    assert!(sw_restore.from_snapshot);
    assert_eq!(core.active_slot(), 1);
    assert_eq!(core.session_has_kv("tsf-100-b"), Some(false));
    let cands_b_restored = core.candidates_full("tsf-100-b", "gongshi");
    assert_eq!(
        cands_b_restored[0].word, "共识",
        "restored session must preserve '谈判' KV state"
    );
    drop(temp_dir);
}

#[test]
fn mode_d_speculative_trie_cache_multiseg_trailing_en_bpe_invariance_and_fast_cancel() {
    let (assets, temp_dir) = build_test_assets();
    let mut engine = MultiSlotTrieTestEngine::new(4096, 4, 32, DeviceBackend::Vulkan);
    register_vocabulary(&mut engine);

    let tok_buzai_loc = engine.register_token_str("不在");
    let tok_buzai_stop = engine.register_token_str("不再");
    let tok_nvidia = engine.register_token_str("nvidia");
    let tok_muqian = engine.register_token_str("目前");
    let tok_ganjue = engine.register_token_str("感觉");
    let tok_muqiang = engine.register_token_str("幕墙");
    let tok_anjiao = engine.register_token_str("按脚");
    let tok_jintian = engine.register_token_str("今天");
    let tok_tian = engine.register_token_str("天");
    let tok_qi = engine.register_token_str("气");
    let tok_tianqi_one_tok = engine.register_token_str("天汽"); // 1-token rival vs 2-token `天`+`气` or vice versa
    let tok_henhao = engine.register_token_str("很好");

    // 1. Trailing-English causal disambiguation: `P("nvidia" | ... "不在") >> P("nvidia" | ... "不再")`!
    // Even if unconditioned `不再` is slightly favored before seeing `nvidia`, seeing trailing `nvidia`
    // flips the joint log-likelihood decisively to `人类gpu设计的极限不在nvidia`!
    let tok_jixian = engine.register_token_str("极限");
    engine.add_suffix_boost(&[tok_jixian], tok_buzai_stop, 0.5);
    engine.add_suffix_boost(&[tok_buzai_loc], tok_nvidia, 9.0);
    engine.add_suffix_boost(&[tok_buzai_stop], tok_nvidia, -4.0);

    // 2. Multi-segmentation disambiguation (`muqianganjue`): `目前` + `感觉` >> `幕墙` + `按脚`
    // even though static dictionary gave `幕墙` (80k) + `按脚` (60k) higher unigram freq than `目前` (40k) + `感觉` (50k)!
    engine.bigram_boosts.insert((None, tok_muqian), 2.0);
    engine.add_suffix_boost(&[tok_muqian], tok_ganjue, 6.0);
    engine.add_suffix_boost(&[tok_muqiang], tok_anjiao, -3.0);

    // 3. BPE token-count invariance + SpeculativeTrieCache incremental reuse:
    // After `"今天"`, suppose 1-token `"天汽"` has `ln P = -3.2` while 2-token `"天" + "气"` would
    // have `-2.0 + -2.0 = -4.0` if split, OR here `"天气"` (registered as 1 token) vs `"天"+"气"`:
    // Let's boost `"今天" -> "天气"` (+5.0) and `"天气" -> "很好"` (+5.0) so typing `jintiantianqi`
    // caches internal prefix `["今天"]`, and typing `jintiantianqihenhao` reuses `["今天"]` from
    // `SpeculativeTrieCache` and only evaluates the delta internal node `["今天", "天气"]`!
    let tok_tianqi = engine.register_token_str("天气");
    engine.add_suffix_boost(&[tok_jintian], tok_tianqi, 5.5);
    engine.add_suffix_boost(&[tok_jintian], tok_tianqi_one_tok, 0.5);
    let _ = (tok_tian, tok_qi);
    engine.add_suffix_boost(&[tok_jintian, tok_tianqi], tok_henhao, 6.0);

    let tel = engine.telemetry();
    let settings = BackendSettings {
        context_slots: 4,
        ..BackendSettings::default()
    };
    let core = BackendCore::new(engine, Arc::clone(&assets), &settings, None).unwrap();

    // --- A. Mixed EN/CN trailing-English disambiguation (NO `nvidia` in BASE_PROMPT!) ---
    let mixed_cands = core.candidates_full("default", "renleigpushejidejixianbuzainvidia");
    assert!(
        !mixed_cands.is_empty(),
        "expected mixed candidates for flagship string"
    );
    assert_eq!(
        mixed_cands[0].word, "人类gpu设计的极限不在nvidia",
        "Mode D whole-string rescoring must rank `不在nvidia` #1 via trailing-English likelihood, got: {:?}",
        mixed_cands.iter().take(4).map(|c| (&c.word, c.score, c.model_prob)).collect::<Vec<_>>()
    );

    // Reset session -> must clear `SpeculativeTrieCache` and transient branch seqs `>= 4`!
    core.reset_session("default");
    assert_eq!(core.trie_cached_node_count(), 0);
    assert!(
        !tel.lock().unwrap().cleared_branch_seqs.is_empty(),
        "reset_session must invoke clear_branch_seqs on transient branches >= 4"
    );

    // --- B. Multi-segmentation disambiguation (`muqianganjue`) ---
    let multiseg_cands = core.candidates_full("default", "muqianganjue");
    assert_eq!(
        multiseg_cands[0].word, "目前感觉",
        "Mode D must score alternative segmentation `mu+qian+gan+jue` and beat higher-unigram `幕墙按脚`"
    );

    core.reset_session("default");

    // --- C. SpeculativeTrieCache Tier-1 -> Tier-0 Smart-Skip -> Incremental Delta ---
    tel.lock().unwrap().eval_trie_calls = 0;
    tel.lock().unwrap().evaluated_trie_nodes = 0;

    // Keystroke 1: `jintiantianqi` ("今天天气" vs "今天天汽") -> internal node `["今天"]` evaluated once!
    // Also verify losing `k=2..4` synthetic multi-word concatenation `"今天天汽"` is NOT injected into `cands`!
    let c1 = core.candidates_full("default", "jintiantianqi");
    assert_eq!(c1[0].word, "今天天气");
    assert!(
        !c1.iter().take(5).any(|c| c.word == "今天天汽"),
        "losing synthetic K-best concatenation must NOT pollute top5: {c1:?}"
    );
    let out1 = core.last_rescore_outcome();
    assert_eq!(out1.tier1_batches, 1);
    assert_eq!(out1.evaluated_nodes, 1, "only shared internal prefix ['今天'] needed!");
    assert_eq!(core.trie_cached_node_count(), 1);

    // Keystroke 2 (re-query / leaf variation sharing `["今天"]`): hits `SpeculativeTrieCache` with 0 forward passes!
    let trie_calls_after_k1 = tel.lock().unwrap().eval_trie_calls;
    let c2 = core.candidates_full("default", "jintiantianqi");
    assert_eq!(c2[0].word, "今天天气");
    let out2 = core.last_rescore_outcome();
    assert!(
        out2.tier0_smart_skip && out2.tier1_batches == 0 && out2.cache_hits >= 1,
        "expected Tier-0 Smart-Skip on cached internal prefix, got {out2:?}"
    );
    assert_eq!(tel.lock().unwrap().eval_trie_calls, trie_calls_after_k1);

    // Keystroke 3 (extending composition to `jintiantianqihenhao`):
    // `["今天"]` is ALREADY cached with live `anchor_seq >= 4`, so Tier-1 forks from `anchor_seq`
    // and evaluates ONLY the delta internal node(s) (`["今天", "天气"]` / `["今天", "天汽"]`), NOT re-evaluating `["今天"]`!
    let c3 = core.candidates_full("default", "jintiantianqihenhao");
    assert_eq!(c3[0].word, "今天天气很好");
    let out3 = core.last_rescore_outcome();
    assert!(out3.cache_hits >= 1, "must hit cached prefix ['今天']");
    assert_eq!(out3.tier1_batches, 1);

    // Commit clears transient `SpeculativeTrieCache` immediately.
    core.commit(CommitReq {
        session_id: "default".into(),
        text: "今天天气很好".into(),
        is_new: true,
        update: false,
        learn: false,
    });
    assert_eq!(core.trie_cached_node_count(), 0);

    // --- D. Lock-entry `< 1us` fast cancel on `query_candidates_wire` ---
    let watermark = Arc::new(AtomicU64::new(5));
    let disconnected = Arc::new(AtomicBool::new(false));
    let stale_cancel = CancelToken::new(watermark, 5, disconnected);
    let trie_calls_before_cancel = tel.lock().unwrap().eval_trie_calls;
    let active_before_cancel = core.active_session_id();
    let cancelled_res = core
        .query_candidates_wire("should-not-even-activate", "jintiantianqi", 9, Some(&stale_cancel))
        .unwrap();
    assert!(cancelled_res.is_none());
    assert_eq!(
        core.active_session_id(),
        active_before_cancel,
        "lock-entry fast cancel must return before switching active session!"
    );
    assert_eq!(tel.lock().unwrap().eval_trie_calls, trie_calls_before_cancel);

    // --- E. Zero-context 2-key jianpin (`bj`) 1-token BOS prior guard & CPU fine-grained subword test (#19) ---
    // Even when a 1B model's unconditioned 1-token BOS prior strongly favors `比较` over `北京`,
    // zero-context `bj` MUST keep static dictionary top-1 `北京`!
    // Also simulate MiniCPM5-1B's fine-grained BPE subword split (`g`+`pu`, `n`+`vi`+`dia` by NOT
    // registering whole-word `gpu`/`nvidia` tokens) on CPU with competing `涉及`/`社稷` runs and
    // moderate +2.5 nats (~12x, < 53x!) trailing `n` preference after `不在` vs `不再`, verifying:
    // 1) `CPU_MAX_TRIE_NODES = 32` prevents trie node starvation,
    // 2) `compress_static_cost_gap` keeps positive tail slope (`设计...不在` > `涉及...不在`) while
    //    allowing ~4x LLM odds to beat `不再nvidia` (`freq=147k` vs `不在` `freq=52`).
    let mut jianpin_eng = MultiSlotTrieTestEngine::new(2048, 2, 16, DeviceBackend::Cpu);
    for tok in [
        "<|im_start|>",
        "<|im_end|>",
        "system",
        "user",
        "assistant",
        "人类",
        "pu",
        "vi",
        "dia",
        "设计",
        "涉及",
        "社",
        "稷",
        "的",
        "极限",
        "不在",
        "不再",
        "北京",
        "比较",
    ] {
        jianpin_eng.register_token_str(tok);
    }
    let tok_bijiao = jianpin_eng.register_token_str("比较");
    for prev in 0..jianpin_eng.n_vocab() as TokenId {
        jianpin_eng
            .bigram_boosts
            .insert((Some(prev), tok_bijiao), 3.0);
    }
    let tok_b_loc = jianpin_eng.register_token_str("不在");
    let tok_b_stop = jianpin_eng.register_token_str("不再");
    let tok_n_sub = jianpin_eng.tokenize("nvidia", false, false)[0];
    assert_eq!(
        jianpin_eng.tokenize("nvidia", false, false).len(),
        3,
        "expected fine-grained 3-subword BPE split ['n', 'vi', 'dia']"
    );
    jianpin_eng.add_suffix_boost(&[tok_b_loc], tok_n_sub, 2.2);
    jianpin_eng.add_suffix_boost(&[tok_b_stop], tok_n_sub, -0.5);

    let cpu_core = BackendCore::new(
        jianpin_eng,
        Arc::clone(&assets),
        &BackendSettings::default(),
        None,
    )
    .unwrap();
    let bj_cands = cpu_core.candidates_full("default", "bj");
    assert_eq!(
        bj_cands[0].word, "北京",
        "zero-context 2-key jianpin `bj` must NOT be flipped to `比较` by 1-token BOS prior!"
    );

    let cpu_flagship = cpu_core.candidates_full("default", "renleigpushejidejixianbuzainvidia");
    assert_eq!(
        cpu_flagship[0].word, "人类gpu设计的极限不在nvidia",
        "CPU fine-grained BPE subwords with competing `涉及`/`社稷` runs must promote `设计...不在nvidia` #1 (beating both `不再` and `涉及...不在`), got: {:?}",
        cpu_flagship.iter().take(4).map(|c| (&c.word, c.score, c.model_prob)).collect::<Vec<_>>()
    );
    drop(temp_dir);
}

#[test]
fn cases_ab_eval_tsv_six_slices_and_minimal_pairs_integrity() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .unwrap()
        .to_path_buf();
    let path = repo_root.join("apps/backend-cpp/test/replay/cases_ab_eval.tsv");
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

    let mut slices: HashMap<String, usize> = HashMap::new();
    let mut pair_map: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    let mut ids: HashSet<String> = HashSet::new();
    let mut total = 0usize;

    for raw in content.lines() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(
            cols.len(),
            11,
            "expected 11 TSV columns (8 legacy + 3 A/B cols) in row: {line}"
        );
        let id = cols[0].trim();
        assert!(ids.insert(id.to_string()), "duplicate case id: {id}");
        let keys = cols[1];
        assert!(!keys.is_empty(), "empty keys in {id}");
        assert!(
            keys.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'\''),
            "non-ASCII keystrokes in {id}: {keys}"
        );
        let category = cols[5].trim();
        assert!(
            category == "positive" || category == "redline",
            "invalid category {category} in {id}"
        );
        let profile = cols[7].trim();
        assert!(
            matches!(profile, "default" | "fuzzy" | "shuangpin"),
            "invalid profile {profile} in {id}"
        );
        let slice = cols[8].trim();
        let gold = cols[9].trim();
        let foil = cols[10].trim();
        assert!(!gold.is_empty() && !gold.contains(';'), "gold_top1 must be single word in {id}");
        assert!(!foil.is_empty() && foil != gold, "foil_word must differ from gold_top1 in {id}");

        *slices.entry(slice.to_string()).or_insert(0) += 1;
        if slice == "homo_ctx_pair" {
            let stem = id.trim_end_matches(['a', 'b']).to_string();
            pair_map
                .entry(stem)
                .or_default()
                .push((keys.to_string(), gold.to_string(), foil.to_string()));
        }
        total += 1;
    }

    assert!(total >= 100, "expected >= 100 A/B eval cases, got {total}");
    for required_slice in [
        "homo_ctx_pair",
        "homo_null",
        "mixed_en_cn",
        "domain_tech",
        "user_lex_ab",
        "long_ctx_trim",
    ] {
        let count = slices.get(required_slice).copied().unwrap_or(0);
        assert!(
            count >= 6,
            "slice {required_slice} under-populated: {count}"
        );
    }

    // Verify every minimal pair in `homo_ctx_pair` uses the SAME `keys` and swaps `gold <-> foil`!
    assert_eq!(pair_map.len(), 20, "expected 20 minimal pairs");
    for (stem, entries) in &pair_map {
        assert_eq!(entries.len(), 2, "pair {stem} must have exactly a & b rows");
        assert_eq!(entries[0].0, entries[1].0, "pair {stem} keys mismatch");
        assert_eq!(entries[0].1, entries[1].2, "pair {stem} gold_a != foil_b");
        assert_eq!(entries[0].2, entries[1].1, "pair {stem} foil_a != gold_b");
    }
}

#[test]
fn mode_d_branch_and_bound_prunes_low_p_t0_rivals_and_stays_lossless() {
    let (assets, temp_dir) = build_test_assets();
    let mut engine = MultiSlotTrieTestEngine::new(2048, 4, 32, DeviceBackend::Cpu);
    register_vocabulary(&mut engine);

    // `公式` and `共识` are registered as 1-token words; `工时` is intentionally tokenized into
    // 2 BPE tokens (`工` + `时`) so we directly test Branch-and-Bound pruning vs lossless Tier-1 decode!
    let tok_lunwen = engine.register_token_str("论文");
    let tok_tanpan = engine.register_token_str("谈判");
    let tok_paiban = engine.register_token_str("排班");
    let tok_gongshi = engine.register_token_str("公式");
    let tok_gongshi_alt = engine.register_token_str("共识");
    let tok_gong = engine.register_token_str("工");
    let tok_shi = engine.register_token_str("时");
    assert_eq!(engine.tokenize("公式", false, false).len(), 1);
    assert_eq!(engine.tokenize("共识", false, false).len(), 1);
    assert_eq!(
        engine.tokenize("工时", false, false),
        vec![tok_gong, tok_shi]
    );

    // 1. After `论文`: 1-token `公式` is boosted (+4.0), while 2-token `工时` has low `P("工")` (0.0).
    engine.bigram_boosts.insert((Some(tok_lunwen), tok_gongshi), 4.0);
    // 2. After `谈判`: 1-token `共识` (`proposals[1]`) is boosted (+5.0), tightening `best_exact_fused`
    //    so 2-token `工时` (`proposals[2]`) is STILL pruned in 0ms on b-side flips!
    engine
        .bigram_boosts
        .insert((Some(tok_tanpan), tok_gongshi_alt), 5.0);
    // 3. After `排班`: `P("工")` is genuinely high (+5.5) and `P("时" | "工")` is high (+6.5),
    //    so Branch-and-Bound must NOT prune `工时` and Tier-1 must promote `工时` to #1!
    engine.bigram_boosts.insert((Some(tok_paiban), tok_gong), 5.5);
    engine.add_suffix_boost(&[tok_paiban, tok_gong], tok_shi, 6.5);

    let tel = engine.telemetry();
    let core = BackendCore::new(
        engine,
        Arc::clone(&assets),
        &BackendSettings::default(),
        None,
    )
    .unwrap();

    // Case A (`论文` + `gongshi`): 1-token `proposals[0]` (`公式`) prunes 2-token `工时` -> 0 forward passes!
    core.commit(CommitReq {
        session_id: "bnb-a".into(),
        text: "论文".into(),
        is_new: true,
        update: false,
        learn: false,
    });
    let calls_before_a = tel.lock().unwrap().eval_trie_calls;
    let cands_a = core.candidates_full("bnb-a", "gongshi");
    let out_a = core.last_rescore_outcome();
    assert_eq!(cands_a[0].word, "公式");
    assert!(cands_a[0].model_prob.unwrap_or(0.0) > 0.0);
    assert!(
        out_a.tier0_smart_skip && out_a.tier1_batches == 0 && out_a.evaluated_nodes == 0,
        "Branch-and-Bound must achieve Tier-0 Smart-Skip (0 batches) when 2-token rival has low P(t0), got {out_a:?}"
    );
    assert_eq!(tel.lock().unwrap().eval_trie_calls, calls_before_a);
    let pruned_static = cands_a
        .iter()
        .find(|c| c.word == "工时")
        .expect("static candidate `工时` must remain present");
    assert!(
        pruned_static.score >= 0.90,
        "pruned static full-coverage candidate must retain 0.90..0.99 static tier band above poisoned OOV words, got {}",
        pruned_static.score
    );

    // Case B (`谈判` + `gongshi`): 1-token `proposals[1]` (`共识`) flips Top-1 AND prunes 2-token `工时` -> 0 forward passes!
    core.commit(CommitReq {
        session_id: "bnb-b".into(),
        text: "谈判".into(),
        is_new: true,
        update: false,
        learn: false,
    });
    let calls_before_b = tel.lock().unwrap().eval_trie_calls;
    let cands_b = core.candidates_full("bnb-b", "gongshi");
    let out_b = core.last_rescore_outcome();
    assert_eq!(cands_b[0].word, "共识");
    assert!(
        out_b.tier0_smart_skip && out_b.tier1_batches == 0 && out_b.evaluated_nodes == 0,
        "1-token b-side winner must also prune low-P(t0) 2-token rivals in 0 forward passes, got {out_b:?}"
    );
    assert_eq!(tel.lock().unwrap().eval_trie_calls, calls_before_b);

    // Case C (`排班` + `gongshi`): lossless check — high `P("工")` passes upper bound, runs 1-node Tier-1 batch, and promotes `工时` #1!
    core.commit(CommitReq {
        session_id: "bnb-c".into(),
        text: "排班".into(),
        is_new: true,
        update: false,
        learn: false,
    });
    let cands_c = core.candidates_full("bnb-c", "gongshi");
    let out_c = core.last_rescore_outcome();
    assert_eq!(cands_c[0].word, "工时");
    assert_eq!(out_c.tier1_batches, 1);
    assert_eq!(out_c.evaluated_nodes, 1);
    drop(temp_dir);
}

#[test]
fn mixed_seg_index_gt0_no_stale_commit_offset_promote_and_oov_redline_guard() {
    let (assets, temp_dir) = build_test_assets();
    let mut engine = MultiSlotTrieTestEngine::new(2048, 4, 32, DeviceBackend::Cpu);
    register_vocabulary(&mut engine);

    let tok_tanpan = engine.register_token_str("谈判");
    let tok_powershell = engine.register_token_str("powershell");
    let tok_gongshi = engine.register_token_str("公式");
    let tok_gongshi_alt = engine.register_token_str("共识");
    let tok_yinggai_typo = engine.register_token_str("因该");

    // 1. At `commit_offset` (right after committed `"谈判"`), `"共识"` has a huge +6.0 boost!
    //    HOWEVER, once `"powershell"` is typed (`seg_index = 1 > 0`), after `"powershell"` the LLM
    //    gives neutral logits (0.0) to both `"公式"` and `"共识"`.
    //    Regression for P0-1: pre-Mode-D `plan_run` must NOT evaluate `"gongshi"` at `commit_offset`
    //    or stamp `score = 1.05` onto `"powershell共识"`! Mode D whole-string rescoring (`winner == 0`)
    //    must keep static top-1 `"powershell公式"` at Rank #1!
    engine
        .bigram_boosts
        .insert((Some(tok_tanpan), tok_gongshi_alt), 6.0);
    let _ = tok_gongshi;

    // 2. Poison `user-words.json` with OOV typo `"因该"` (`count = 25`, not in static `dict`),
    //    and even give `"因该"` a massive +8.0 LLM boost right after `"powershell"`:
    //    Regression for P1-BE1: `gather_mixed_proposals` must mark `"powershell因该"` as
    //    `from_static_dict = false`, so Redline Rule 1 blocks it from overriding `"powershell应该"`!
    engine.add_suffix_boost(&[tok_powershell], tok_yinggai_typo, 8.0);
    let uw_path = temp_dir.path().join("user-words.json");
    let mut poisoned_lex = UserLexicon::new(true);
    poisoned_lex.counts_mut().insert("因该".into(), 25);
    poisoned_lex.persist(&uw_path, Some(&assets.dict)).unwrap();

    let core = BackendCore::new(
        engine,
        Arc::clone(&assets),
        &BackendSettings::default(),
        Some(uw_path),
    )
    .unwrap();

    core.commit(CommitReq {
        session_id: "p0-mixed".into(),
        text: "谈判".into(),
        is_new: true,
        update: false,
        learn: false,
    });

    let cands_ps_gs = core.candidates_full("p0-mixed", "powershellgongshi");
    assert_eq!(
        cands_ps_gs[0].word, "powershell公式",
        "stale commit_offset `谈判 -> 共识` must NOT leak past leading literal `powershell` (`seg_index = 1`): got {:?}",
        cands_ps_gs.iter().take(4).map(|c| (&c.word, c.score, c.model_prob)).collect::<Vec<_>>()
    );

    let cands_ps_yg = core.candidates_full("p0-mixed", "powershellyinggai");
    assert_eq!(
        cands_ps_yg[0].word, "powershell应该",
        "poisoned OOV user word `因该` must NOT override static `powershell应该` in single-run mixed input: got {:?}",
        cands_ps_yg.iter().take(4).map(|c| (&c.word, c.score, c.model_prob)).collect::<Vec<_>>()
    );
    drop(temp_dir);
}

#[test]
fn metal_backend_uses_gpu_tier_mode_d_budgets() {
    assert_eq!(
        max_candidates_for_backend(DeviceBackend::Metal),
        GPU_MAX_CANDIDATES
    );
    assert_eq!(
        max_trie_nodes_for_backend(DeviceBackend::Metal),
        GPU_MAX_TRIE_NODES
    );
    assert_eq!(
        max_trie_nodes_for_query(DeviceBackend::Metal, false),
        GPU_MAX_TRIE_NODES
    );
    assert_eq!(
        max_trie_nodes_for_query(DeviceBackend::Metal, true),
        GPU_MIXED_MAX_TRIE_NODES
    );
}

