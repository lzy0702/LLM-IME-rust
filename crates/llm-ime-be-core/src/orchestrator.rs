use std::collections::{BTreeMap, HashSet};
use indexmap::IndexSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use llm_ime_proto::{BackendSettings, CharsetMode, PunctStyle, WireCandidate};
use serde::{Deserialize, Serialize};

use crate::BeError;
use crate::candidates::{CandidateEngine, RankedCandidate, SentenceCompletion, sort_tiered};
use crate::char_index::CharIndex;
use crate::charset::CharsetConverter;
use crate::dict::{Dict, SyllableLattice};
use crate::engine::{CancelToken, DeviceInfo, InferenceEngine, KvPos, TokenId};
use crate::english::EnglishLexicon;
use crate::mixed_candidates::{MixedEnv, build_mixed_candidates_with_options};
use crate::mixed_input::{
    MixedSplit, MixedSplitKind, STRONG_CN_JIANPIN_FREQ, ends_with_english_text,
    is_short_english_word, split_mixed_input,
};
use crate::model_index::{ModelIndex, ModelMatch};
use crate::persist::{PersistConfig, PersistWorker, PersistWriteHook, PersistWriterFn};
use crate::pinyin::{
    PinyinOptions, PinyinSegmentation, ScoreCallbacks, ZiIndL, is_full_pinyin,
    pinyin_segmentations_with_scores,
};
use crate::stats::{InputLogSnapshot, InputStats, now_ms};
use crate::trie_rescorer::{
    RescoreOutcome, SpeculativeTrieCache, TrieCancelledError, gather_mixed_proposals,
    gather_pure_proposals, max_candidates_for_backend, mode_d_supported, rescore_and_fuse,
};
use crate::user_lexicon::UserLexicon;
use crate::utf8::align_utf8_token_start;

pub const COMPLETE_SENTENCE_MAX_STEPS: usize = 6;
pub const COMPLETE_SENTENCE_BUDGET: Duration = Duration::from_millis(100);

pub const SESSION_TTL_MS: u64 = 15 * 60 * 1000;
pub const MAX_INACTIVE_SESSIONS: usize = 32;
pub const MAX_KV_SNAPSHOTS: usize = 4;

const DECODE_RESERVE_TOKENS: usize = 64;
const MIN_USER_TAIL_TOKENS: usize = 512;
pub const PROMPT_USER_WORDS_CAP: usize = 32;

pub const BASE_PROMPT: &str = "你是中英文输入法语境评分与文本续写引擎，覆盖日常交流、技术文档与代码命令场景。只负责紧接未写完的正文继续往下写，严禁对话回答、问候或解释。请结合前文语境、语法搭配与中英文专业术语含义，准确区分中文同音词与常见搭配。";

pub const USER_PROMPT: &str = "请紧接下方正在输入的正文草稿末尾，直接续写最自然的后续字词：";

/// Retention policy used by `trim_context_if_needed`: how many of the most recent committed
/// user tokens survive a trim. Targets 25% of the generation window (`max_count = n_ctx - 64`)
/// with a 512-token user floor, capped below the 90% trigger by a hysteresis margin
/// (`max(128, max_count / 5)`). When `prompt_len > safe_ceiling` (degenerate window), keeps
/// `room / 2` and never truncates the system prompt.
pub fn compute_retained_user_tokens(prompt_len: usize, n_ctx: u32) -> usize {
    let n_ctx = n_ctx as usize;
    let max_count = if n_ctx > DECODE_RESERVE_TOKENS {
        n_ctx - DECODE_RESERVE_TOKENS
    } else {
        n_ctx
    };
    let trigger = (max_count as f64 * 0.9) as usize;
    let hysteresis = 128usize.max(max_count / 5);
    let safe_ceiling = if trigger > hysteresis {
        trigger - hysteresis
    } else {
        trigger / 2
    };
    if prompt_len > safe_ceiling {
        let room = max_count.saturating_sub(prompt_len);
        return room / 2;
    }
    let target = (max_count / 4).max(prompt_len + MIN_USER_TAIL_TOKENS);
    let capped = target.min(safe_ceiling);
    capped.saturating_sub(prompt_len)
}

/// Shared read-only linguistic assets loaded once and shared across backend instances.
pub struct LinguisticAssets {
    pub dict: Dict,
    pub char_index: CharIndex,
    pub charset: CharsetConverter,
    pub english: EnglishLexicon,
}

impl LinguisticAssets {
    pub fn new(
        dict: Dict,
        char_index: CharIndex,
        charset: CharsetConverter,
        english: EnglishLexicon,
    ) -> Self {
        Self {
            dict,
            char_index,
            charset,
            english,
        }
    }

    pub fn load(assets_dir: &Path) -> Result<Self, BeError> {
        let mut dict = Dict::load(&assets_dir.join("dict").join("ms_dict.tsv"))?;
        let char_index = CharIndex::load_with_dict(&assets_dir.join("pinyin"), &dict)?;
        dict.reweight_polyphones_from_char_index(&char_index);
        let charset = CharsetConverter::load(assets_dir).unwrap_or_else(|_| CharsetConverter::empty());
        let english = EnglishLexicon::load(&assets_dir.join("dict").join("en_words.txt"))
            .unwrap_or_else(|_| EnglishLexicon::empty());
        Ok(Self {
            dict,
            char_index,
            charset,
            english,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSwitch {
    pub id: String,
    pub created: bool,
    pub activated: bool,
    pub from_snapshot: bool,
    pub took_ms: f64,
    pub session_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitReq {
    pub session_id: String,
    pub text: String,
    pub is_new: bool,
    pub update: bool,
    pub learn: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitOutcome {
    pub committed_text: Option<String>,
    pub punct_style: PunctStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserWordEntry {
    pub word: String,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextTokenEntry {
    pub t: String,
    pub token: TokenId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserDataSnapshot {
    pub words: Vec<UserWordEntry>,
    pub context: Vec<ContextTokenEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshot {
    pub session_id: String,
    pub words: Vec<UserWordEntry>,
    pub context: Vec<ContextTokenEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatusSnapshot {
    pub ready_at: u64,
    pub user_word_count: usize,
    pub context_token_count: usize,
    pub last_candidate_count: usize,
    pub zi_count: u64,
}

struct SessionState {
    context_tokens: Vec<TokenId>,
    commit_offset: KvPos,
    last_result: Vec<f32>,
    committed_tail: String,
    last_context: String,
    kv: Vec<u8>,
    has_kv: bool,
    resident_slot: Option<i32>,
    updated_at_ms: u64,
}

impl SessionState {
    fn from_prompt(
        prompt_tokens: &[TokenId],
        prompt_result: &[f32],
        resident_slot: Option<i32>,
        updated_at_ms: u64,
    ) -> Self {
        Self {
            context_tokens: prompt_tokens.to_vec(),
            commit_offset: prompt_tokens.len() as KvPos,
            last_result: prompt_result.to_vec(),
            committed_tail: String::new(),
            last_context: String::new(),
            kv: Vec::new(),
            has_kv: false,
            resident_slot,
            updated_at_ms,
        }
    }
}

struct CancelledError;

/// RAII guard restoring KV position and `last_result` on every exit path from `complete_sentence`.
struct SentenceStateGuard<'a, E: InferenceEngine> {
    engine: &'a mut E,
    restore_pos: KvPos,
    last_result: &'a mut Vec<f32>,
    saved_result: Vec<f32>,
}

impl<E: InferenceEngine> Drop for SentenceStateGuard<'_, E> {
    fn drop(&mut self) {
        self.engine.seq_rm(self.restore_pos, -1);
        *self.last_result = std::mem::take(&mut self.saved_result);
    }
}

fn complete_sentence_impl<E: InferenceEngine>(
    engine: &mut E,
    model_index: &ModelIndex,
    last_result: &mut Vec<f32>,
    seed: &ModelMatch,
    rest: &ZiIndL,
    cancel: Option<&CancelToken>,
) -> Result<Option<SentenceCompletion>, CancelledError> {
    if rest.is_empty() || seed.text.is_empty() {
        return Ok(None);
    }
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(CancelledError);
    }
    let restore_pos = engine.n_past();
    let saved_result = last_result.clone();
    let guard = SentenceStateGuard {
        engine,
        restore_pos,
        last_result,
        saved_result,
    };

    let mut word = seed.text.clone();
    let mut matched: Vec<String> = seed.pinyin.clone();
    let mut prob = seed.prob;
    let mut used = 0usize;
    let mut steps = 1usize;
    let deadline = Instant::now() + COMPLETE_SENTENCE_BUDGET;

    let mut probs = match guard.engine.eval_next(&[seed.token], cancel) {
        Some(p) => p,
        None => {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(CancelledError);
            }
            return Ok(None);
        }
    };

    let mut ok = false;
    while used < rest.len() && !probs.is_empty() {
        let remaining: ZiIndL = rest[used..].to_vec();
        let matches = model_index.filter_by_pinyin(&remaining, &probs, 8);
        let Some(m) = matches.first() else {
            break;
        };
        if m.pinyin.is_empty() || used + m.pinyin.len() > rest.len() {
            break;
        }
        word.push_str(&m.text);
        matched.extend_from_slice(&m.pinyin);
        prob *= m.prob;
        used += m.pinyin.len();
        ok = true;
        if used >= rest.len() {
            break;
        }
        if steps >= COMPLETE_SENTENCE_MAX_STEPS || Instant::now() >= deadline {
            break;
        }
        probs = match guard.engine.eval_next(&[m.token], cancel) {
            Some(p) => p,
            None => {
                if cancel.is_some_and(CancelToken::is_cancelled) {
                    return Err(CancelledError);
                }
                break;
            }
        };
        steps += 1;
    }
    // `guard` drops here, rewinding KV to `restore_pos` and restoring `last_result`.
    drop(guard);

    if !ok {
        return Ok(None);
    }
    Ok(Some(SentenceCompletion {
        word,
        pinyin: matched,
        prob,
    }))
}

struct CoreState<E: InferenceEngine> {
    engine: E,
    assets: Arc<LinguisticAssets>,
    model_index: ModelIndex,
    op: PinyinOptions,
    camel_case_english: bool,
    device: DeviceInfo,

    prompt_tokens: Vec<TokenId>,
    prompt_result: Vec<f32>,
    last_result: Vec<f32>,
    context_tokens: Vec<TokenId>,
    commit_offset: KvPos,
    active_session: String,
    committed_tail: String,
    last_context: String,
    punct_style: PunctStyle,
    charset_mode: CharsetMode,
    ready_at_ms: u64,

    resident_slot_cap: usize,
    resident_slots: Vec<Option<String>>,
    slot_last_touch: Vec<u64>,
    slot_lru_clock: u64,
    trie_cache: SpeculativeTrieCache,
    last_rescore_outcome: RescoreOutcome,

    sessions: BTreeMap<String, SessionState>,
    user_lexicon: UserLexicon,
    user_words_path: Option<PathBuf>,
    stats: InputStats,
}

fn user_lexicon_v2_enabled() -> bool {
    match std::env::var("LLM_IME_USER_LEXICON_V2") {
        Ok(val) => val != "0",
        Err(_) => true,
    }
}

fn prompt_dedup_disabled() -> bool {
    match std::env::var("LLM_IME_PROMPT_DEDUP") {
        Ok(val) => val == "0",
        Err(_) => false,
    }
}

fn prompt_prefix_in_kv<E: InferenceEngine>(
    engine: &E,
    prompt: &[TokenId],
    context: &[TokenId],
) -> bool {
    let prompt_pos = prompt.len() as KvPos;
    engine.n_past() >= prompt_pos && context.len() >= prompt.len() && context.starts_with(prompt)
}

fn prompt_prefix_in_kv_slot<E: InferenceEngine>(
    engine: &E,
    slot: i32,
    prompt: &[TokenId],
    context: &[TokenId],
) -> bool {
    let prompt_pos = prompt.len() as KvPos;
    engine.slot_n_past(slot) >= prompt_pos
        && context.len() >= prompt.len()
        && context.starts_with(prompt)
}

fn detect_single_think_token<E: InferenceEngine>(engine: &E) -> Option<TokenId> {
    let toks = engine.tokenize("<think>", false, true);
    if toks.len() != 1 {
        return None;
    }
    let tok = toks[0];
    if tok < 0 {
        return None;
    }
    if toks == engine.tokenize("think", false, false) {
        return None;
    }
    let piece = engine.token_piece_bytes(tok);
    if piece.is_empty() || piece == b"<think>" {
        Some(tok)
    } else {
        None
    }
}

fn tail_last_chars(s: &str, max_chars: usize) -> &str {
    let total = s.chars().count();
    if total <= max_chars {
        return s;
    }
    let start_byte = s
        .char_indices()
        .nth(total - max_chars)
        .map(|(i, _)| i)
        .unwrap_or(0);
    &s[start_byte..]
}

fn utf8_sanitize_bytes(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn max_generation_tokens(n_ctx: u32) -> usize {
    let ctx = n_ctx as usize;
    if ctx > DECODE_RESERVE_TOKENS {
        ctx - DECODE_RESERVE_TOKENS
    } else {
        ctx
    }
}

impl<E: InferenceEngine> CoreState<E> {
    fn session_key<'a>(&'a self, raw: &'a str) -> &'a str {
        if raw.is_empty() { "default" } else { raw }
    }

    fn active_key(&self) -> &str {
        if self.active_session.is_empty() {
            "default"
        } else {
            &self.active_session
        }
    }

    fn committed_tail64(&self) -> &str {
        tail_last_chars(&self.committed_tail, 64)
    }

    fn clear_transient_branches(&mut self) {
        self.trie_cache.clear_with_engine(&mut self.engine);
    }

    fn touch_resident_slot(&mut self, slot: usize) {
        if slot < self.slot_last_touch.len() {
            self.slot_lru_clock = self.slot_lru_clock.saturating_add(1);
            self.slot_last_touch[slot] = self.slot_lru_clock;
        }
    }

    /// Moves the active session's live metadata back into `self.sessions[active_key]` while
    /// keeping its KV resident in `active_slot` (0 bytes of KV serialization, 0 `Vec<f32>` clones).
    fn park_active_session_metadata(&mut self, now: u64) {
        let key = self.active_key().to_string();
        let slot = self.engine.active_slot();
        let prompt_tokens = &self.prompt_tokens;
        let prompt_result = &self.prompt_result;
        let session = self.sessions.entry(key.clone()).or_insert_with(|| {
            SessionState::from_prompt(prompt_tokens, prompt_result, Some(slot), now)
        });
        session.context_tokens = std::mem::take(&mut self.context_tokens);
        session.commit_offset = self.commit_offset;
        session.last_result = std::mem::take(&mut self.last_result);
        session.committed_tail = std::mem::take(&mut self.committed_tail);
        session.last_context = std::mem::take(&mut self.last_context);
        session.resident_slot = Some(slot);
        session.updated_at_ms = now;
        if (slot as usize) < self.resident_slots.len() {
            self.resident_slots[slot as usize] = Some(key);
        }
    }

    fn find_prompt_donor_slot(&self, exclude_slot: i32) -> Option<i32> {
        for (idx, owner_opt) in self.resident_slots.iter().enumerate() {
            let slot = idx as i32;
            if slot == exclude_slot {
                continue;
            }
            let Some(owner_id) = owner_opt else {
                continue;
            };
            let valid = if owner_id == self.active_key() && !self.context_tokens.is_empty() {
                prompt_prefix_in_kv_slot(
                    &self.engine,
                    slot,
                    &self.prompt_tokens,
                    &self.context_tokens,
                )
            } else if let Some(s) = self.sessions.get(owner_id) {
                prompt_prefix_in_kv_slot(
                    &self.engine,
                    slot,
                    &self.prompt_tokens,
                    &s.context_tokens,
                )
            } else {
                false
            };
            if valid {
                return Some(slot);
            }
        }
        None
    }

    fn load_session_state_into_active_slot(&mut self, id: &str, slot: i32) -> bool {
        let (has_kv, kv) = match self.sessions.get_mut(id) {
            Some(session) => {
                if !session.has_kv || session.kv.is_empty() {
                    return false;
                }
                let kv = std::mem::take(&mut session.kv);
                session.has_kv = false;
                (true, kv)
            }
            None => return false,
        };
        if !has_kv {
            return false;
        }
        let loaded = self.engine.load_seq_state_slot(slot, &kv);
        drop(kv);
        if !loaded {
            self.context_tokens.clear();
            self.committed_tail.clear();
            self.last_context.clear();
            self.commit_offset = 0;
            self.engine.seq_rm_slot(slot, 0, -1);
            self.engine.set_slot_n_past(slot, 0);
            return false;
        }
        if let Some(session) = self.sessions.get_mut(id) {
            self.context_tokens = std::mem::take(&mut session.context_tokens);
            self.commit_offset = session.commit_offset;
            self.last_result = std::mem::take(&mut session.last_result);
            self.committed_tail = std::mem::take(&mut session.committed_tail);
            self.last_context = std::mem::take(&mut session.last_context);
            session.resident_slot = Some(slot);
            self.engine
                .set_slot_n_past(slot, self.context_tokens.len() as KvPos);
        }
        true
    }

    /// Fallback when a session is newly created, has no cold KV snapshot, or its snapshot was
    /// corrupt. Shares the prompt prefix in-place or via `seq_cp_slot` from a resident donor slot
    /// whenever possible (zero prompt recompute!), falling back to `eval_next(&prompt_tokens)`
    /// only if no valid donor exists. Always runs with `cancel = None`.
    fn replay_session_on_active_slot(
        &mut self,
        id: &str,
        slot: i32,
        slot_has_valid_prompt_prefix: bool,
        donor_slot: Option<i32>,
    ) {
        let prompt_pos = self.prompt_tokens.len() as KvPos;
        if slot_has_valid_prompt_prefix && self.engine.slot_n_past(slot) >= prompt_pos {
            self.engine.seq_rm_slot(slot, prompt_pos, -1);
        } else if let Some(donor) = donor_slot.filter(|&d| d != slot) {
            self.engine.seq_rm_slot(slot, 0, -1);
            if self.prompt_tokens.is_empty() {
                self.engine.set_slot_n_past(slot, 0);
            } else if self.engine.seq_cp_slot(donor, slot, 0, prompt_pos) {
                self.engine.set_slot_n_past(slot, prompt_pos);
            } else {
                self.engine.seq_rm_slot(slot, 0, -1);
                let _ = self.engine.eval_next(&self.prompt_tokens, None);
            }
        } else {
            self.engine.seq_rm_slot(slot, 0, -1);
            if !self.prompt_tokens.is_empty() {
                let _ = self.engine.eval_next(&self.prompt_tokens, None);
            }
        }
        self.last_result = self.prompt_result.clone();
        self.context_tokens = self.prompt_tokens.clone();
        self.commit_offset = prompt_pos;

        let (mut committed_tail, last_context) = match self.sessions.get(id) {
            Some(s) => (s.committed_tail.clone(), s.last_context.clone()),
            None => (String::new(), String::new()),
        };
        self.last_context = last_context;

        if !committed_tail.is_empty() {
            let mut tokens = self.engine.tokenize(&committed_tail, false, false);
            let max_count = max_generation_tokens(self.engine.n_ctx());
            let budget = max_count.saturating_sub(self.prompt_tokens.len());
            if tokens.len() > budget {
                let start = tokens.len() - budget;
                let start = align_utf8_token_start(&self.engine, &tokens, start);
                tokens.drain(0..start);
                committed_tail = if tokens.is_empty() {
                    String::new()
                } else {
                    self.engine.detokenize(&tokens)
                };
            }
            if !tokens.is_empty() {
                if let Some(probs) = self.engine.eval_next(&tokens, None) {
                    self.last_result = probs;
                    self.context_tokens.extend_from_slice(&tokens);
                    self.commit_offset = self.engine.n_past();
                } else {
                    committed_tail.clear();
                }
            }
        }
        self.committed_tail = committed_tail;

        if let Some(session) = self.sessions.get_mut(id) {
            session.resident_slot = Some(slot);
            session.kv.clear();
            session.has_kv = false;
        }
    }

    fn detach_and_free_resident_slot(&mut self, slot: i32) {
        let idx = slot as usize;
        if idx < self.resident_slots.len() {
            self.resident_slots[idx] = None;
        }
        if slot != self.engine.active_slot() {
            self.engine.seq_rm_slot(slot, 0, -1);
        }
    }

    fn prune_sessions(&mut self) {
        let now = now_ms();
        let active = self.active_key().to_string();

        // 1. Expire inactive sessions after 15-minute TTL.
        let expired_ids: Vec<String> = self
            .sessions
            .iter()
            .filter_map(|(id, s)| {
                if id == &active {
                    return None;
                }
                (now > s.updated_at_ms && now - s.updated_at_ms > SESSION_TTL_MS)
                    .then_some(id.clone())
            })
            .collect();
        for id in expired_ids {
            if let Some(removed) = self.sessions.remove(&id)
                && let Some(slot) = removed.resident_slot
            {
                self.detach_and_free_resident_slot(slot);
            }
        }

        // 2. Cap inactive sessions at 32 (oldest first).
        let mut inactive: Vec<(u64, String)> = self
            .sessions
            .iter()
            .filter(|(id, _)| id.as_str() != active)
            .map(|(id, s)| (s.updated_at_ms, id.clone()))
            .collect();
        if inactive.len() > MAX_INACTIVE_SESSIONS {
            inactive.sort();
            let remove_count = inactive.len() - MAX_INACTIVE_SESSIONS;
            for (_, id) in inactive.into_iter().take(remove_count) {
                if let Some(removed) = self.sessions.remove(&id)
                    && let Some(slot) = removed.resident_slot
                {
                    self.detach_and_free_resident_slot(slot);
                }
            }
        }

        // 3. Cap cached cold KV snapshots at 4 (oldest inactive first).
        let mut snapshot_count = self.sessions.values().filter(|s| s.has_kv).count();
        if snapshot_count > MAX_KV_SNAPSHOTS {
            let mut oldest: Vec<(u64, String)> = self
                .sessions
                .iter()
                .filter(|(id, s)| id.as_str() != active && s.has_kv)
                .map(|(id, s)| (s.updated_at_ms, id.clone()))
                .collect();
            oldest.sort();
            for (_, id) in oldest {
                if snapshot_count <= MAX_KV_SNAPSHOTS {
                    break;
                }
                if let Some(s) = self.sessions.get_mut(&id) {
                    s.kv.clear();
                    s.kv.shrink_to_fit();
                    s.has_kv = false;
                    snapshot_count -= 1;
                }
            }
        }
    }

    fn activate_session_locked(&mut self, raw_id: &str) -> SessionSwitch {
        let id = self.session_key(raw_id).to_string();
        let mut result = SessionSwitch {
            id: id.clone(),
            created: false,
            activated: false,
            from_snapshot: false,
            took_ms: 0.0,
            session_count: 1,
        };
        if id == self.active_session {
            let active_slot = self.engine.active_slot() as usize;
            self.touch_resident_slot(active_slot);
            if let Some(s) = self.sessions.get_mut(&id) {
                s.updated_at_ms = now_ms();
            }
            self.prune_sessions();
            result.session_count = self.sessions.len();
            return result;
        }

        let started = Instant::now();
        self.clear_transient_branches();
        let switch_now = now_ms();
        self.park_active_session_metadata(switch_now);

        if !self.sessions.contains_key(&id) {
            let initial = SessionState::from_prompt(
                &self.prompt_tokens,
                &self.prompt_result,
                None,
                switch_now,
            );
            self.sessions.insert(id.clone(), initial);
            result.created = true;
        }

        // Fast path: 0ms zero-copy switch if `id` is already resident in `0..S`!
        let existing_slot = self
            .sessions
            .get(&id)
            .and_then(|s| s.resident_slot)
            .filter(|&slot| {
                slot >= 0
                    && (slot as usize) < self.resident_slots.len()
                    && self.resident_slots[slot as usize].as_deref() == Some(id.as_str())
            });

        if let Some(slot) = existing_slot {
            self.engine.set_active_slot(slot);
            if let Some(s) = self.sessions.get_mut(&id) {
                self.context_tokens = std::mem::take(&mut s.context_tokens);
                self.commit_offset = s.commit_offset;
                self.last_result = std::mem::take(&mut s.last_result);
                self.committed_tail = std::mem::take(&mut s.committed_tail);
                self.last_context = std::mem::take(&mut s.last_context);
                s.updated_at_ms = now_ms();
            }
            self.engine
                .set_slot_n_past(slot, self.context_tokens.len() as KvPos);
            self.touch_resident_slot(slot as usize);
            result.from_snapshot = true;
        } else {
            // Allocate a free slot in `0..S` or evict the least-recently-used resident slot.
            let free_idx = self.resident_slots.iter().position(Option::is_none);
            let (target_idx, slot_had_valid_prompt_prefix) = match free_idx {
                Some(idx) => (idx, false),
                None => {
                    let victim_idx = (0..self.resident_slot_cap)
                        .min_by_key(|&i| self.slot_last_touch[i])
                        .unwrap_or(0);
                    let victim_slot = victim_idx as i32;
                    let mut had_valid_prefix = false;
                    if let Some(victim_id) = self.resident_slots[victim_idx].take() {
                        if let Some(vs) = self.sessions.get(&victim_id) {
                            had_valid_prefix = prompt_prefix_in_kv_slot(
                                &self.engine,
                                victim_slot,
                                &self.prompt_tokens,
                                &vs.context_tokens,
                            );
                        }
                        let kv = self.engine.save_seq_state_slot(victim_slot);
                        let has_kv = !kv.is_empty();
                        if let Some(vs) = self.sessions.get_mut(&victim_id) {
                            vs.kv = kv;
                            vs.has_kv = has_kv;
                            vs.resident_slot = None;
                        }
                    }
                    (victim_idx, had_valid_prefix)
                }
            };

            let target_slot = target_idx as i32;
            let donor_slot = self.find_prompt_donor_slot(target_slot);
            self.engine.set_active_slot(target_slot);

            result.from_snapshot = self.load_session_state_into_active_slot(&id, target_slot);
            if !result.from_snapshot {
                // Note: if `load_session_state_into_active_slot` attempted a load and failed,
                // it cleared the slot, so `slot_n_past(target_slot) == 0` disables in-place reuse.
                self.replay_session_on_active_slot(
                    &id,
                    target_slot,
                    slot_had_valid_prompt_prefix,
                    donor_slot,
                );
            }

            self.resident_slots[target_idx] = Some(id.clone());
            self.touch_resident_slot(target_idx);
            if let Some(s) = self.sessions.get_mut(&id) {
                s.resident_slot = Some(target_slot);
                s.updated_at_ms = now_ms();
            }
        }

        self.active_session = id;
        result.activated = true;
        result.took_ms = started.elapsed().as_secs_f64() * 1000.0;
        self.prune_sessions();
        result.session_count = self.sessions.len();
        result
    }

    fn reset_context_locked(&mut self) {
        self.clear_transient_branches();
        let prompt_len = self.prompt_tokens.len();
        let active_slot = self.engine.active_slot();
        self.engine.seq_rm_slot(active_slot, prompt_len as KvPos, -1);
        self.last_result = self.prompt_result.clone();
        self.commit_offset = prompt_len as KvPos;
        self.context_tokens = self.prompt_tokens.clone();
        self.committed_tail.clear();
        self.last_context.clear();
        let key = self.active_key().to_string();
        if let Some(s) = self.sessions.get_mut(&key) {
            s.context_tokens.clear();
            s.commit_offset = prompt_len as KvPos;
            s.last_result.clear();
            s.committed_tail.clear();
            s.last_context.clear();
            s.kv.clear();
            s.kv.shrink_to_fit();
            s.has_kv = false;
            s.resident_slot = Some(active_slot);
            s.updated_at_ms = now_ms();
        }
    }

    /// Trims context when KV exceeds 90% of `max_count`. Always passes `cancel = None`.
    fn trim_context_if_needed(&mut self) -> bool {
        let n_ctx = self.engine.n_ctx();
        if n_ctx == 0 {
            return false;
        }
        let max_count = max_generation_tokens(n_ctx);
        let trigger = (max_count as f64 * 0.9) as usize;
        if self.context_tokens.len() <= trigger {
            return false;
        }
        self.clear_transient_branches();
        let prompt_len = self.prompt_tokens.len();
        let keep = compute_retained_user_tokens(prompt_len, n_ctx);
        let mut start = self.context_tokens.len().saturating_sub(keep);
        if start < prompt_len {
            start = prompt_len;
        }
        start = align_utf8_token_start(&self.engine, &self.context_tokens, start);
        let mut tail = self.context_tokens[start..].to_vec();

        let active_slot = self.engine.active_slot();
        if prompt_prefix_in_kv(&self.engine, &self.prompt_tokens, &self.context_tokens) {
            self.engine.seq_rm_slot(active_slot, prompt_len as KvPos, -1);
        } else {
            let donor = self.find_prompt_donor_slot(active_slot);
            self.engine.seq_rm_slot(active_slot, 0, -1);
            if !self.prompt_tokens.is_empty() {
                if let Some(d) = donor {
                    if self
                        .engine
                        .seq_cp_slot(d, active_slot, 0, prompt_len as KvPos)
                    {
                        self.engine.set_slot_n_past(active_slot, prompt_len as KvPos);
                    } else {
                        self.engine.seq_rm_slot(active_slot, 0, -1);
                        let _ = self.engine.eval_next(&self.prompt_tokens, None);
                    }
                } else {
                    let _ = self.engine.eval_next(&self.prompt_tokens, None);
                }
            }
        }

        let probs = if tail.is_empty() {
            Some(self.prompt_result.clone())
        } else {
            self.engine.eval_next(&tail, None)
        };
        if let Some(p) = probs {
            self.last_result = p;
        } else {
            self.last_result = self.prompt_result.clone();
            tail.clear();
        }
        self.context_tokens = self.prompt_tokens.clone();
        self.context_tokens.extend_from_slice(&tail);
        self.commit_offset = self.engine.n_past();
        self.committed_tail = if tail.is_empty() {
            String::new()
        } else {
            self.engine.detokenize(&tail)
        };
        self.last_context.clear();
        true
    }

    fn complete_sentence(
        &mut self,
        seed: &ModelMatch,
        rest: &ZiIndL,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<SentenceCompletion>, CancelledError> {
        complete_sentence_impl(
            &mut self.engine,
            &self.model_index,
            &mut self.last_result,
            seed,
            rest,
            cancel,
        )
    }

    fn short_key_has_strong_chinese_word(&self, keys: &str) -> bool {
        let pair_fn = |a: &str, b: &str| self.assets.dict.syllable_pair_score(a, b);
        let syl_fn = |s: &str| self.assets.dict.syllable_score(s);
        let scores = ScoreCallbacks {
            syllable_pair_score: Some(&pair_fn),
            syllable_score: Some(&syl_fn),
        };
        let segs = pinyin_segmentations_with_scores(keys, &self.op, &scores, 3);
        let Some(first_seg) = segs.first() else {
            return false;
        };
        if first_seg.groups.len() < 2 {
            return false;
        }
        let mut primary = Vec::with_capacity(first_seg.groups.len());
        let mut lattice: SyllableLattice = Vec::with_capacity(first_seg.groups.len());
        let mut has_alt = false;
        for group in &first_seg.groups {
            if group.is_empty() {
                return false;
            }
            primary.push(group[0].ind.clone());
            let mut set = IndexSet::new();
            for item in group {
                set.insert(item.ind.clone());
            }
            if set.len() > 1 {
                has_alt = true;
            }
            lattice.push(set);
        }
        let lattice_opt = if has_alt { Some(&lattice) } else { None };
        let hits = self
            .assets
            .dict
            .lookup_words(&primary, 1, lattice_opt, None);
        match hits.first() {
            Some(hit) => {
                hit.syllables.len() == first_seg.groups.len() && hit.freq >= STRONG_CN_JIANPIN_FREQ
            }
            None => false,
        }
    }

    fn append_english_tail(&self, keys: &str, cands: &mut Vec<RankedCandidate>) {
        if !self.assets.english.is_loaded() || keys.len() < 2 || !self.assets.english.contains(keys)
        {
            return;
        }
        if cands.iter().any(|c| c.word == keys) {
            return;
        }
        cands.push(RankedCandidate {
            word: keys.to_string(),
            score: 0.000_005,
            pinyin: vec![keys.to_string()],
            remain_keys: Vec::new(),
            preedit: keys.to_string(),
            consumed_keys: keys.len(),
            model_prob: None,
            model_sentence: false,
        });
    }

    fn refine_english_first(
        &self,
        keys: &str,
        cands: &mut Vec<RankedCandidate>,
        segs: &[PinyinSegmentation],
    ) {
        if !self.assets.english.is_loaded() || self.op.shuangpin || keys.len() < 3 {
            return;
        }
        if !keys.bytes().all(|b| b.is_ascii_lowercase()) {
            return;
        }
        if !self.assets.english.contains(keys) || !is_full_pinyin(keys) {
            return;
        }
        if !ends_with_english_text(self.committed_tail64()) {
            return;
        }
        let first_syllable = segs
            .first()
            .and_then(|s| s.groups.first())
            .and_then(|g| g.first())
            .map(|z| z.ind.as_str());
        if first_syllable.is_some_and(|syl| {
            !self.last_result.is_empty()
                && self.model_index.pinyin_mass(syl, &self.last_result) >= 0.02
        }) {
            return;
        }
        if let Some(pos) = cands.iter().position(|c| c.word == keys) {
            let mut english = cands.remove(pos);
            english.score = 1.0;
            cands.insert(0, english);
        }
    }

    fn generate_pure(
        &mut self,
        keys: &str,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<RankedCandidate>, CancelledError> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(CancelledError);
        }
        let pair_fn = |a: &str, b: &str| self.assets.dict.syllable_pair_score(a, b);
        let syl_fn = |s: &str| self.assets.dict.syllable_score(s);
        let scores = ScoreCallbacks {
            syllable_pair_score: Some(&pair_fn),
            syllable_score: Some(&syl_fn),
        };
        let segs = pinyin_segmentations_with_scores(keys, &self.op, &scores, 3);
        let tail = self.committed_tail64().to_string();
        let last_result_snapshot = self.last_result.clone();
        let last_slice = if last_result_snapshot.is_empty() {
            None
        } else {
            Some(last_result_snapshot.as_slice())
        };

        let use_mode_d = mode_d_supported(&self.engine) && !last_result_snapshot.is_empty();
        let mut cands = if use_mode_d {
            let ce = CandidateEngine::new(
                &self.assets.dict,
                &self.assets.char_index,
                Some(&self.model_index),
            );
            // Pass `tail = None` into `ce.generate` so legacy pre-Mode-D `promote_homophone`
            // never stamps `1.05`/`1.0` before `rescore_and_fuse`; clamp full-coverage base
            // scores to `<= 0.99`, then apply single-exit V2 `apply_ngram_boost` directly.
            let mut base_cands = ce.generate(
                keys,
                &self.op,
                last_slice,
                None,
                Some(&self.user_lexicon),
                None,
            );
            for cand in &mut base_cands {
                if cand.remain_keys.is_empty() {
                    cand.score = cand.score.min(0.99);
                }
            }
            if !tail.is_empty() {
                self.user_lexicon.apply_ngram_boost(&mut base_cands, &tail);
                let input_sylls = segs.first().map_or(1, |s| s.groups.len().max(1));
                sort_tiered(&mut base_cands, input_sylls, self.user_lexicon.v2_enabled());
            }
            let max_cands = max_candidates_for_backend(self.engine.device_info().backend);
            let (proposals, ref_syllables) = gather_pure_proposals(
                keys,
                &self.op,
                &self.assets.dict,
                Some(&self.user_lexicon),
                &base_cands,
                max_cands,
            );
            match rescore_and_fuse(
                &mut self.engine,
                &mut self.trie_cache,
                self.commit_offset,
                &last_result_snapshot,
                &proposals,
                ref_syllables,
                false,
                &tail,
                Some(&self.user_lexicon),
                &mut base_cands,
                cancel,
            ) {
                Ok(outcome) => {
                    self.last_rescore_outcome = outcome;
                }
                Err(TrieCancelledError) => return Err(CancelledError),
            }
            base_cands
        } else {
            let cancelled = std::cell::Cell::new(false);
            let engine_cell = std::cell::RefCell::new((&mut self.engine, &mut self.last_result));
            let model_index = &self.model_index;
            let user_lexicon = &self.user_lexicon;
            let assets = &self.assets;
            let op = &self.op;

            let completer = |seed: &ModelMatch, rest: &ZiIndL| -> Option<SentenceCompletion> {
                let mut pair = engine_cell.borrow_mut();
                let (ref mut engine, ref mut last_result) = *pair;
                match complete_sentence_impl(*engine, model_index, last_result, seed, rest, cancel)
                {
                    Ok(comp) => comp,
                    Err(CancelledError) => {
                        cancelled.set(true);
                        None
                    }
                }
            };

            let ce = CandidateEngine::new(&assets.dict, &assets.char_index, Some(model_index));
            let out = ce.generate(
                keys,
                op,
                last_slice,
                Some(&completer),
                Some(user_lexicon),
                Some(&tail),
            );
            if cancelled.get() {
                return Err(CancelledError);
            }
            out
        };

        self.append_english_tail(keys, &mut cands);
        self.refine_english_first(keys, &mut cands, &segs);
        Ok(cands)
    }

    fn generate_mixed(
        &mut self,
        split: &MixedSplit,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<RankedCandidate>, CancelledError> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(CancelledError);
        }
        let tail = self.committed_tail64().to_string();
        let last_result_snapshot = self.last_result.clone();
        let use_mode_d = mode_d_supported(&self.engine) && !last_result_snapshot.is_empty();

        if use_mode_d {
            let assets = Arc::clone(&self.assets);
            let op = self.op;
            let lr_opt = Some(last_result_snapshot.as_slice());
            let mut cands = {
                let model_index = &self.model_index;
                let user_lexicon = &self.user_lexicon;
                let seg_cands = |segment_keys: &str, use_model: bool| -> Vec<RankedCandidate> {
                    let ce =
                        CandidateEngine::new(&assets.dict, &assets.char_index, Some(model_index));
                    if !use_model {
                        return ce.generate(segment_keys, &op, None, None, Some(user_lexicon), None);
                    }
                    ce.generate(segment_keys, &op, lr_opt, None, Some(user_lexicon), None)
                };
                let seg_fn = |segment_keys: &str, no_correct: bool| -> Vec<PinyinSegmentation> {
                    let mut local_op = op;
                    if no_correct {
                        local_op.auto_correct = false;
                    }
                    let pair_fn = |a: &str, b: &str| assets.dict.syllable_pair_score(a, b);
                    let syl_fn = |s: &str| assets.dict.syllable_score(s);
                    let scores = ScoreCallbacks {
                        syllable_pair_score: Some(&pair_fn),
                        syllable_score: Some(&syl_fn),
                    };
                    pinyin_segmentations_with_scores(segment_keys, &local_op, &scores, 3)
                };
                let env = MixedEnv {
                    dict: &assets.dict,
                    english: &assets.english,
                    segment_candidates: &seg_cands,
                    segmentations: &seg_fn,
                    lexicon: Some(user_lexicon),
                    tail: Some(&tail),
                };
                build_mixed_candidates_with_options(&split.keys, split, &env, true, false)
            };

            let max_cands = max_candidates_for_backend(self.engine.device_info().backend);
            let seg_fn = |segment_keys: &str, no_correct: bool| -> Vec<PinyinSegmentation> {
                let mut local_op = op;
                if no_correct {
                    local_op.auto_correct = false;
                }
                let pair_fn = |a: &str, b: &str| assets.dict.syllable_pair_score(a, b);
                let syl_fn = |s: &str| assets.dict.syllable_score(s);
                let scores = ScoreCallbacks {
                    syllable_pair_score: Some(&pair_fn),
                    syllable_score: Some(&syl_fn),
                };
                pinyin_segmentations_with_scores(segment_keys, &local_op, &scores, 3)
            };
            let (proposals, ref_units) = gather_mixed_proposals(
                split,
                &assets.dict,
                Some(&self.user_lexicon),
                &seg_fn,
                &cands,
                max_cands,
            );
            match rescore_and_fuse(
                &mut self.engine,
                &mut self.trie_cache,
                self.commit_offset,
                &last_result_snapshot,
                &proposals,
                ref_units,
                true,
                &tail,
                Some(&self.user_lexicon),
                &mut cands,
                cancel,
            ) {
                Ok(outcome) => {
                    self.last_rescore_outcome = outcome;
                }
                Err(TrieCancelledError) => return Err(CancelledError),
            }
            return Ok(cands);
        }

        let assets = &self.assets;
        let op = &self.op;
        let model_index = &self.model_index;
        let user_lexicon = &self.user_lexicon;

        let cancelled = std::cell::Cell::new(false);
        let engine_cell = std::cell::RefCell::new((&mut self.engine, &mut self.last_result));

        let seg_cands = |segment_keys: &str, use_model: bool| -> Vec<RankedCandidate> {
            let ce = CandidateEngine::new(&assets.dict, &assets.char_index, Some(model_index));
            if !use_model {
                return ce.generate(segment_keys, op, None, None, Some(user_lexicon), None);
            }
            let completer = |seed: &ModelMatch, rest: &ZiIndL| -> Option<SentenceCompletion> {
                let mut pair = engine_cell.borrow_mut();
                let (ref mut engine, ref mut last_result) = *pair;
                match complete_sentence_impl(*engine, model_index, last_result, seed, rest, cancel)
                {
                    Ok(comp) => comp,
                    Err(CancelledError) => {
                        cancelled.set(true);
                        None
                    }
                }
            };
            let lr = if last_result_snapshot.is_empty() {
                None
            } else {
                Some(last_result_snapshot.as_slice())
            };
            ce.generate(
                segment_keys,
                op,
                lr,
                Some(&completer),
                Some(user_lexicon),
                None,
            )
        };

        let seg_fn = |segment_keys: &str, no_correct: bool| -> Vec<PinyinSegmentation> {
            let mut local_op = *op;
            if no_correct {
                local_op.auto_correct = false;
            }
            let pair_fn = |a: &str, b: &str| assets.dict.syllable_pair_score(a, b);
            let syl_fn = |s: &str| assets.dict.syllable_score(s);
            let scores = ScoreCallbacks {
                syllable_pair_score: Some(&pair_fn),
                syllable_score: Some(&syl_fn),
            };
            pinyin_segmentations_with_scores(segment_keys, &local_op, &scores, 3)
        };

        let env = MixedEnv {
            dict: &assets.dict,
            english: &assets.english,
            segment_candidates: &seg_cands,
            segmentations: &seg_fn,
            lexicon: Some(user_lexicon),
            tail: Some(&tail),
        };
        let cands = build_mixed_candidates_with_options(&split.keys, split, &env, true, true);
        if cancelled.get() {
            return Err(CancelledError);
        }
        Ok(cands)
    }

    fn generate(
        &mut self,
        keys: &str,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<RankedCandidate>, CancelledError> {
        let mut cands = if self.assets.english.is_loaded() && !self.op.shuangpin {
            let tail = self.committed_tail64();
            let english_context = ends_with_english_text(tail);
            let mut split = split_mixed_input(
                keys,
                &self.op,
                self.camel_case_english,
                &self.assets.dict,
                &self.assets.english,
                tail,
                |k| self.short_key_has_strong_chinese_word(k),
            );
            if split.as_ref().is_some_and(|s| {
                s.kind == MixedSplitKind::Literal
                    && keys.len() <= 2
                    && !english_context
                    && is_short_english_word(keys)
                    && self.short_key_has_strong_chinese_word(keys)
            }) {
                split = None;
            }
            match split {
                Some(s) => self.generate_mixed(&s, cancel)?,
                None => self.generate_pure(keys, cancel)?,
            }
        } else {
            self.generate_pure(keys, cancel)?
        };
        self.assets.charset.convert_candidates_dedup(
            self.charset_mode,
            &mut cands,
            |c| c.word.as_str(),
            |c, w| c.word = w,
        );
        Ok(cands)
    }

    fn handle_commit(&mut self, req: CommitReq) -> (CommitOutcome, bool) {
        let _ = self.activate_session_locked(&req.session_id);
        self.clear_transient_branches();
        let mut new_text = String::new();
        let mut nt = req.is_new;
        let last_context_before = self.last_context.clone();
        let mut update_matched = false;

        if req.update {
            if req.text.starts_with(&self.last_context) {
                new_text = req.text[self.last_context.len()..].to_string();
                self.last_context = req.text.clone();
                update_matched = true;
            } else {
                new_text = req.text.clone();
                nt = true;
            }
        }
        if nt {
            self.last_context.clear();
            if !req.update {
                new_text = req.text.clone();
            }
        }

        let tail_before = self.committed_tail.clone();
        let mut committed: Option<String> = None;

        if !new_text.is_empty() {
            let mut tokens = self.engine.tokenize(&new_text, false, false);
            if !tokens.is_empty() {
                let max_count = max_generation_tokens(self.engine.n_ctx());
                let remaining_room = |commit_offset: KvPos| -> usize {
                    let pos = commit_offset.max(0) as usize;
                    max_count.saturating_sub(pos)
                };
                let mut tail_base = tail_before.clone();
                if tokens.len() > remaining_room(self.commit_offset) {
                    if self.trim_context_if_needed() {
                        tail_base = self.committed_tail.clone();
                    }
                    let room = remaining_room(self.commit_offset);
                    if tokens.len() > room {
                        let start = tokens.len() - room;
                        let start = align_utf8_token_start(&self.engine, &tokens, start);
                        tokens.drain(0..start);
                        self.committed_tail = format!("{}{}", tail_base, self.engine.detokenize(&tokens));
                    } else {
                        self.committed_tail = format!("{tail_base}{new_text}");
                    }
                } else {
                    self.committed_tail = format!("{tail_before}{new_text}");
                }

                if !tokens.is_empty() {
                    let active_slot = self.engine.active_slot();
                    self.engine.seq_rm_slot(active_slot, self.commit_offset, -1);
                    // Commit ALWAYS runs with cancel = None.
                    if let Some(probs) = self.engine.eval_next(&tokens, None) {
                        self.last_result = probs;
                        self.commit_offset = self.engine.n_past();
                        self.context_tokens.extend_from_slice(&tokens);
                        committed = Some(new_text.clone());
                        let _ = self.trim_context_if_needed();
                    } else {
                        self.committed_tail = tail_base;
                    }
                } else {
                    self.committed_tail = tail_base;
                }
            } else {
                self.committed_tail.push_str(&new_text);
            }
        }

        if update_matched && committed.is_none() {
            self.last_context = last_context_before;
        }

        let note_text = if nt { &req.text } else { &new_text };
        self.stats.note_commit(note_text, nt, committed.is_some());

        let mut should_mark_dirty = false;
        if req.learn && nt && committed.is_some() {
            let learned = self
                .user_lexicon
                .observe_commit(&tail_before, &new_text, &self.assets.char_index);
            if learned && self.user_words_path.is_some() {
                should_mark_dirty = true;
            }
        }

        (
            CommitOutcome {
                committed_text: committed,
                punct_style: self.punct_style,
            },
            should_mark_dirty,
        )
    }

    fn user_data_locked(&self) -> UserDataSnapshot {
        let mut words: Vec<UserWordEntry> = self
            .user_lexicon
            .counts()
            .iter()
            .map(|(word, &count)| UserWordEntry {
                word: word.clone(),
                count,
            })
            .collect();
        words.sort_by(|a, b| a.word.cmp(&b.word));

        let context: Vec<ContextTokenEntry> = self
            .context_tokens
            .iter()
            .map(|&token| ContextTokenEntry {
                t: utf8_sanitize_bytes(&self.engine.token_piece_bytes(token)),
                token,
            })
            .collect();

        UserDataSnapshot { words, context }
    }
}

/// Multi-session KV orchestrator wrapping an `InferenceEngine`, shared `LinguisticAssets`,
/// learned `UserLexicon`, and lock-ordered async persistence worker.
///
/// Lock order invariant: `persist_write_mu -> core_mu`.
pub struct BackendCore<E: InferenceEngine> {
    core_mu: Arc<Mutex<CoreState<E>>>,
    persist: PersistWorker,
}

impl<E: InferenceEngine + 'static> BackendCore<E> {
    pub fn new(
        engine: E,
        assets: Arc<LinguisticAssets>,
        settings: &BackendSettings,
        user_words_path: Option<PathBuf>,
    ) -> Result<Self, BeError> {
        let mut engine = engine;
        let model_index =
            ModelIndex::build_with_dict(&engine, &assets.char_index, &assets.dict);
        let mut user_lexicon = UserLexicon::new(user_lexicon_v2_enabled());
        if let Some(ref path) = user_words_path {
            let _ = user_lexicon.load(path, Some(&assets.char_index));
        }

        let mut prompt = BASE_PROMPT.to_string();
        let prompt_words = user_lexicon.build_clean_prompt_words(
            &assets.dict,
            &assets.char_index,
            PROMPT_USER_WORDS_CAP,
        );
        if !prompt_words.is_empty() {
            prompt.push_str("\n参考专有词（仅语境契合时采用）：");
            for (i, w) in prompt_words.iter().enumerate() {
                if i > 0 {
                    prompt.push('、');
                }
                prompt.push_str(w);
            }
        }

        let resident_slot_cap = (engine.context_slots().clamp(1, 8)) as usize;
        engine.set_active_slot(0);

        let mut prompt_tokens = engine.build_ime_prompt(&prompt, USER_PROMPT);
        let mut prompt_result = if prompt_tokens.is_empty() {
            Vec::new()
        } else {
            engine.eval_next(&prompt_tokens, None).unwrap_or_default()
        };

        if prompt_dedup_disabled() && !prompt_tokens.is_empty() {
            let single = prompt_tokens.clone();
            if let Some(second) = engine.eval_next(&single, None) {
                prompt_result = second;
                prompt_tokens.extend_from_slice(&single);
            }
        }

        // `<think>` reasoning-block leak guard (e.g. MiniCPM5-1B ChatML reasoning checkpoints):
        // if the empty-context distribution leaks > 5% mass onto `<think>`, close an empty
        // `<think>\n</think>\n\n` block inside the immutable `prompt_tokens` prefix so subsequent
        // `prompt_prefix_in_kv`, `trim_context_if_needed`, and `ends_with_english_text` remain
        // 100% compatible without losing `pinyin_mass` veto calibration.
        if !prompt_tokens.is_empty()
            && !prompt_result.is_empty()
            && let Some(think_tok) = detect_single_think_token(&engine)
        {
            let leak_prob = prompt_result
                .get(think_tok as usize)
                .copied()
                .unwrap_or(0.0);
            if leak_prob > 0.05 {
                let mut suppress = engine.tokenize("<think>\n</think>\n\n", false, true);
                if suppress.is_empty() {
                    suppress = engine.tokenize("<think>\n</think>\n\n", false, false);
                }
                if !suppress.is_empty()
                    && let Some(after_think) = engine.eval_next(&suppress, None)
                {
                    prompt_tokens.extend_from_slice(&suppress);
                    prompt_result = after_think;
                }
            }
        }

        let commit_offset = engine.n_past();
        let ready_at_ms = now_ms();
        let active_session = "default".to_string();
        let mut sessions = BTreeMap::new();
        sessions.insert(
            active_session.clone(),
            SessionState::from_prompt(&prompt_tokens, &prompt_result, Some(0), ready_at_ms),
        );
        let mut resident_slots = vec![None; resident_slot_cap];
        resident_slots[0] = Some(active_session.clone());
        let mut slot_last_touch = vec![0u64; resident_slot_cap];
        slot_last_touch[0] = 1;
        let device = engine.device_info().clone();
        let op = PinyinOptions {
            fuzzy: settings.fuzzy,
            jianpin: settings.jianpin,
            auto_correct: settings.auto_correct,
            shuangpin: settings.shuangpin,
        };

        let should_start_persist = user_words_path.is_some();
        let state = CoreState {
            engine,
            assets,
            model_index,
            op,
            camel_case_english: settings.camel_case_english,
            device,
            last_result: prompt_result.clone(),
            context_tokens: prompt_tokens.clone(),
            prompt_tokens,
            prompt_result,
            commit_offset,
            active_session,
            committed_tail: String::new(),
            last_context: String::new(),
            punct_style: settings.punct_style,
            charset_mode: settings.charset,
            ready_at_ms,
            resident_slot_cap,
            resident_slots,
            slot_last_touch,
            slot_lru_clock: 1,
            trie_cache: SpeculativeTrieCache::new(),
            last_rescore_outcome: RescoreOutcome::default(),
            sessions,
            user_lexicon,
            user_words_path,
            stats: InputStats::new(),
        };

        let core = Self {
            core_mu: Arc::new(Mutex::new(state)),
            persist: PersistWorker::new(),
        };
        if should_start_persist {
            core.start_persist_worker();
        }
        Ok(core)
    }

    fn start_persist_worker(&self) {
        let core_mu = Arc::clone(&self.core_mu);
        let write_mu = Arc::clone(&self.persist.write_mu);
        let persist_state = Arc::clone(&self.persist.state);
        self.persist.start(move || {
            write_user_words_shared(&write_mu, &core_mu, &persist_state)
        });
    }

    fn write_user_words(&self) -> bool {
        write_user_words_shared(&self.persist.write_mu, &self.core_mu, &self.persist.state)
    }

    pub fn query_candidates_wire(
        &self,
        session_id: &str,
        keys: &str,
        limit: u16,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<(Vec<WireCandidate>, u32, PunctStyle)>, BeError> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Ok(None);
        }
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Ok(None);
        }
        let _ = st.activate_session_locked(session_id);
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Ok(None);
        }
        let cands = match st.generate(keys, cancel) {
            Ok(c) => c,
            Err(CancelledError) => return Ok(None),
        };
        st.stats.note_candidates(keys, &cands);
        let total = cands.len() as u32;
        let max_items = if limit == 0 {
            cands.len()
        } else {
            (limit as usize).min(cands.len())
        };
        let wire: Vec<WireCandidate> = cands
            .into_iter()
            .take(max_items)
            .map(|c| WireCandidate {
                word: c.word,
                consumed_keys: c.consumed_keys.min(u16::MAX as usize) as u16,
            })
            .collect();
        Ok(Some((wire, total, st.punct_style)))
    }

    /// HTTP admin full candidate list (always runs with `cancel = None`).
    pub fn candidates_full(&self, session_id: &str, keys: &str) -> Vec<RankedCandidate> {
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let _ = st.activate_session_locked(session_id);
        let cands = st.generate(keys, None).unwrap_or_default();
        st.stats.note_candidates(keys, &cands);
        cands
    }

    /// Commits text to the session KV (always runs with `cancel = None`).
    pub fn commit(&self, req: CommitReq) -> CommitOutcome {
        let (outcome, mark_dirty) = {
            let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
            st.handle_commit(req)
        };
        if mark_dirty {
            self.persist.mark_dirty();
        }
        outcome
    }

    pub fn activate_session(&self, session_id: &str) -> SessionSwitch {
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.activate_session_locked(session_id)
    }

    pub fn reset_session(&self, session_id: &str) -> PunctStyle {
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let _ = st.activate_session_locked(session_id);
        st.reset_context_locked();
        st.punct_style
    }

    pub fn apply_settings(&self, settings: &BackendSettings) {
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.punct_style = settings.punct_style;
        st.charset_mode = settings.charset;
        st.op.jianpin = settings.jianpin;
        st.op.fuzzy = settings.fuzzy;
        st.op.auto_correct = settings.auto_correct;
        st.op.shuangpin = settings.shuangpin;
        st.camel_case_english = settings.camel_case_english;
    }

    pub fn status(&self) -> EngineStatusSnapshot {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        EngineStatusSnapshot {
            ready_at: st.ready_at_ms,
            user_word_count: st.user_lexicon.counts().len(),
            context_token_count: st.context_tokens.len(),
            last_candidate_count: st.stats.last_candidate_count(),
            zi_count: st.stats.zi_count(),
        }
    }

    pub fn user_data(&self) -> UserDataSnapshot {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.user_data_locked()
    }

    pub fn context_snapshot(&self) -> ContextSnapshot {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let data = st.user_data_locked();
        ContextSnapshot {
            session_id: st.active_key().to_string(),
            words: data.words,
            context: data.context,
        }
    }

    pub fn input_log(&self) -> InputLogSnapshot {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.stats.snapshot()
    }

    pub fn device_info(&self) -> DeviceInfo {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.device.clone()
    }

    pub fn context_size(&self) -> u32 {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.engine.n_ctx()
    }

    pub fn context_slots(&self) -> u32 {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.engine.context_slots()
    }

    pub fn active_slot(&self) -> i32 {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.engine.active_slot()
    }

    pub fn session_resident_slot(&self, session_id: &str) -> Option<i32> {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let key = st.session_key(session_id);
        st.sessions.get(key).and_then(|s| s.resident_slot)
    }

    pub fn trie_cached_node_count(&self) -> usize {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.trie_cache.cached_node_count()
    }

    pub fn last_rescore_outcome(&self) -> RescoreOutcome {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.last_rescore_outcome.clone()
    }

    pub fn active_session_id(&self) -> String {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.active_key().to_string()
    }

    pub fn session_count(&self) -> usize {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.sessions.len()
    }

    pub fn user_word_count(&self) -> usize {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.user_lexicon.counts().len()
    }

    pub fn prompt_token_count(&self) -> usize {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.prompt_tokens.len()
    }

    pub fn punct_style(&self) -> PunctStyle {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.punct_style
    }

    pub fn model_vocab(&self) -> usize {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.engine.n_vocab()
    }

    pub fn model_indexed_tokens(&self) -> usize {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.model_index.indexed_tokens()
    }

    pub fn n_vocab_ratio(&self) -> f64 {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let vocab = st.engine.n_vocab();
        if vocab > 0 {
            st.model_index.indexed_tokens() as f64 / vocab as f64
        } else {
            0.0
        }
    }

    pub fn flush_user_words_bounded(&self, timeout: Duration) -> bool {
        self.persist.flush_bounded(timeout, || self.write_user_words())
    }

    // ---- Test / diagnostic seams (production does not call these) ----

    pub fn set_persist_write_hook(&self, hook: Option<PersistWriteHook>) {
        self.persist.set_write_hook(hook);
    }

    pub fn set_persist_writer_fn(&self, writer: Option<PersistWriterFn>) {
        self.persist.set_writer_fn(writer);
    }

    pub fn set_persist_config(&self, config: PersistConfig) {
        self.persist.set_config(config);
    }

    pub fn persist_failures(&self) -> i32 {
        self.persist.failures()
    }

    pub fn persist_is_dirty(&self) -> bool {
        self.persist.is_dirty()
    }

    pub fn corrupt_session_kv_for_test(&self, session_id: &str, bytes: Vec<u8>) {
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let key = st.session_key(session_id).to_string();
        let active_key = st.active_key().to_string();
        let detached_slot = st
            .sessions
            .get_mut(&key)
            .and_then(|s| {
                s.has_kv = !bytes.is_empty();
                s.kv = bytes;
                if key != active_key {
                    s.resident_slot.take()
                } else {
                    None
                }
            });
        if let Some(slot) = detached_slot {
            st.detach_and_free_resident_slot(slot);
        }
    }

    pub fn session_kv_len(&self, session_id: &str) -> Option<usize> {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.sessions.get(session_id).map(|s| s.kv.len())
    }

    pub fn session_has_kv(&self, session_id: &str) -> Option<bool> {
        let st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.sessions.get(session_id).map(|s| s.has_kv)
    }

    pub fn expire_session_for_test(&self, session_id: &str, age_ms: u64) {
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = st.sessions.get_mut(session_id) {
            s.updated_at_ms = now_ms().saturating_sub(age_ms);
        }
    }

    pub fn with_engine_for_test<R>(
        &self,
        f: impl FnOnce(&mut E, &mut Vec<f32>, &str, &str) -> R,
    ) -> R {
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let CoreState {
            engine,
            last_result,
            committed_tail,
            last_context,
            ..
        } = &mut *st;
        f(engine, last_result, committed_tail.as_str(), last_context.as_str())
    }

    pub fn complete_sentence_for_test(
        &self,
        seed: &ModelMatch,
        rest: &ZiIndL,
        cancel: Option<&CancelToken>,
    ) -> Option<Option<SentenceCompletion>> {
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        st.complete_sentence(seed, rest, cancel).ok()
    }
}

impl<E: InferenceEngine> Drop for BackendCore<E> {
    fn drop(&mut self) {
        let write_mu = Arc::clone(&self.persist.write_mu);
        let core_mu = Arc::clone(&self.core_mu);
        let persist_state = Arc::clone(&self.persist.state);
        self.persist.shutdown_and_final_flush(|| {
            write_user_words_shared(&write_mu, &core_mu, &persist_state)
        });
    }
}

/// Strict lock ordering: `persist_write_mu -> core_mu`.
/// `core_mu` is released BEFORE serialization, test hook execution, and disk I/O.
fn write_user_words_shared<E: InferenceEngine>(
    write_mu: &Mutex<()>,
    core_mu: &Mutex<CoreState<E>>,
    persist_state: &(Mutex<crate::persist::PersistState>, std::sync::Condvar),
) -> bool {
    let _write_guard = write_mu.lock().unwrap_or_else(|e| e.into_inner());
    let (path, mut snapshot, assets) = {
        let st = core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref path) = st.user_words_path else {
            return true;
        };
        let snap = st.user_lexicon.take_snapshot();
        if let Some(first_word) = snap
            .v2_enabled
            .then(|| snap.counts.keys().next())
            .flatten()
        {
            let _ = st.assets.dict.contains_word(first_word);
        }
        (path.clone(), snap, Arc::clone(&st.assets))
    };

    if snapshot.v2_enabled && !snapshot.counts.is_empty() {
        let static_words: HashSet<String> = snapshot
            .counts
            .keys()
            .filter(|w| assets.dict.contains_word(w))
            .cloned()
            .collect();
        snapshot.static_words = static_words;
    }

    let json = UserLexicon::serialize_snapshot(&snapshot);
    let (hook, writer_fn) = {
        let (mu, _) = persist_state;
        let st = mu.lock().unwrap_or_else(|e| e.into_inner());
        (st.write_hook.clone(), st.writer_fn.clone())
    };
    if let Some(h) = hook {
        h();
    }
    let res = match writer_fn {
        Some(w) => w(&path, &json),
        None => UserLexicon::write_atomic(&path, &json),
    };
    res.is_ok()
}
