use std::collections::{BTreeMap, HashSet};
use indexmap::IndexSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use llm_ime_proto::{BackendSettings, CharsetMode, PunctStyle, WireCandidate};
use serde::{Deserialize, Serialize};

use crate::BeError;
use crate::candidates::{CandidateEngine, RankedCandidate, SentenceCompletion};
use crate::char_index::CharIndex;
use crate::charset::CharsetConverter;
use crate::dict::{Dict, SyllableLattice};
use crate::engine::{CancelToken, DeviceInfo, InferenceEngine, KvPos, TokenId};
use crate::english::EnglishLexicon;
use crate::mixed_candidates::{MixedEnv, build_mixed_candidates};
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
use crate::user_lexicon::UserLexicon;
use crate::utf8::align_utf8_token_start;

pub const COMPLETE_SENTENCE_MAX_STEPS: usize = 6;
pub const COMPLETE_SENTENCE_BUDGET: Duration = Duration::from_millis(100);

pub const SESSION_TTL_MS: u64 = 15 * 60 * 1000;
pub const MAX_INACTIVE_SESSIONS: usize = 32;
pub const MAX_KV_SNAPSHOTS: usize = 4;

const DECODE_RESERVE_TOKENS: usize = 64;
const MIN_USER_TAIL_TOKENS: usize = 512;
const PROMPT_USER_WORDS_CAP: usize = 50;

pub const BASE_PROMPT: &str = "你是中英文输入法引擎。把上下文的最后一段文字当作用户正在写的半句话，直接续写最可能出现的下一两个字或词，不要回答、不要解释。英文单词、品牌名和技术术语（如 nvidia、gpu、powershell）是句子里的实体：先理解它们的含义，再选择合适的中文同音词，例如「极限不在nvidia」用「不在」（位置或存在），不用「不再」（动作停止或重复）。中文候选应当符合现代汉语习惯，英文部分原样保留。";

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
        let dict = Dict::load(&assets_dir.join("dict").join("ms_dict.tsv"))?;
        let char_index = CharIndex::load(&assets_dir.join("pinyin"))?;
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
    updated_at_ms: u64,
}

impl SessionState {
    fn from_prompt(
        prompt_tokens: &[TokenId],
        prompt_result: &[f32],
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

    fn save_live_session(&mut self) {
        let key = self.active_key().to_string();
        let kv = self.engine.save_seq_state();
        let has_kv = !kv.is_empty();
        let now = now_ms();
        let session = self.sessions.entry(key).or_insert_with(|| {
            SessionState::from_prompt(&self.prompt_tokens, &self.prompt_result, now)
        });
        session.context_tokens = self.context_tokens.clone();
        session.commit_offset = self.commit_offset;
        session.last_result = self.last_result.clone();
        session.committed_tail = self.committed_tail.clone();
        session.last_context = self.last_context.clone();
        session.kv = kv;
        session.has_kv = has_kv;
        session.updated_at_ms = now;
    }

    fn load_session_state(&mut self, id: &str) -> bool {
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
        let loaded = self.engine.load_seq_state(&kv);
        // `kv` is already cleared from `session.kv` and dropped on scope exit,
        // freeing the duplicate buffer immediately on both success and failure.
        drop(kv);
        if !loaded {
            self.context_tokens.clear();
            self.committed_tail.clear();
            self.last_context.clear();
            self.commit_offset = 0;
            self.engine.set_n_past(0);
            return false;
        }
        if let Some(session) = self.sessions.get(id) {
            self.context_tokens = session.context_tokens.clone();
            self.commit_offset = session.commit_offset;
            self.last_result = session.last_result.clone();
            self.committed_tail = session.committed_tail.clone();
            self.last_context = session.last_context.clone();
            self.engine.set_n_past(self.context_tokens.len() as KvPos);
        }
        true
    }

    /// Fallback when a session has no KV snapshot or its snapshot was corrupt.
    /// Always runs with `cancel = None` so session cancellation never corrupts KV state.
    fn replay_session(&mut self, id: &str) {
        let prompt_pos = self.prompt_tokens.len() as KvPos;
        if prompt_prefix_in_kv(&self.engine, &self.prompt_tokens, &self.context_tokens) {
            self.engine.seq_rm(prompt_pos, -1);
        } else {
            self.engine.seq_rm(0, -1);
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
        self.committed_tail = committed_tail.clone();

        if let Some(session) = self.sessions.get_mut(id) {
            session.context_tokens = self.context_tokens.clone();
            session.commit_offset = self.commit_offset;
            session.last_result = self.last_result.clone();
            session.committed_tail = committed_tail;
        }
    }

    fn prune_sessions(&mut self) {
        let now = now_ms();
        let active = self.active_key().to_string();

        // 1. Expire inactive sessions after 15-minute TTL.
        self.sessions.retain(|id, s| {
            if id == &active {
                return true;
            }
            !(now > s.updated_at_ms && now - s.updated_at_ms > SESSION_TTL_MS)
        });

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
                self.sessions.remove(&id);
            }
        }

        // 3. Cap cached KV snapshots at 4 (oldest inactive first).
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
        if id != self.active_session {
            let started = Instant::now();
            self.save_live_session();
            if !self.sessions.contains_key(&id) {
                let initial = SessionState::from_prompt(
                    &self.prompt_tokens,
                    &self.prompt_result,
                    now_ms(),
                );
                self.sessions.insert(id.clone(), initial);
                result.created = true;
            }
            result.from_snapshot = self.load_session_state(&id);
            if !result.from_snapshot {
                self.replay_session(&id);
            }
            self.active_session = id.clone();
            if let Some(s) = self.sessions.get_mut(&id) {
                s.updated_at_ms = now_ms();
            }
            result.activated = true;
            result.took_ms = started.elapsed().as_secs_f64() * 1000.0;
        }
        self.prune_sessions();
        result.session_count = self.sessions.len();
        result
    }

    fn reset_context_locked(&mut self) {
        let prompt_len = self.prompt_tokens.len();
        self.engine.seq_rm(prompt_len as KvPos, -1);
        self.last_result = self.prompt_result.clone();
        self.commit_offset = prompt_len as KvPos;
        self.context_tokens = self.prompt_tokens.clone();
        self.committed_tail.clear();
        self.last_context.clear();
        let key = self.active_key().to_string();
        if let Some(s) = self.sessions.get_mut(&key) {
            s.context_tokens = self.prompt_tokens.clone();
            s.commit_offset = prompt_len as KvPos;
            s.last_result = self.prompt_result.clone();
            s.committed_tail.clear();
            s.last_context.clear();
            s.kv.clear();
            s.kv.shrink_to_fit();
            s.has_kv = false;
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
        let prompt_len = self.prompt_tokens.len();
        let keep = compute_retained_user_tokens(prompt_len, n_ctx);
        let mut start = self.context_tokens.len().saturating_sub(keep);
        if start < prompt_len {
            start = prompt_len;
        }
        start = align_utf8_token_start(&self.engine, &self.context_tokens, start);
        let mut tail = self.context_tokens[start..].to_vec();

        if prompt_prefix_in_kv(&self.engine, &self.prompt_tokens, &self.context_tokens) {
            self.engine.seq_rm(prompt_len as KvPos, -1);
        } else {
            self.engine.seq_rm(0, -1);
            if !self.prompt_tokens.is_empty() {
                let _ = self.engine.eval_next(&self.prompt_tokens, None);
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

        let cancelled = std::cell::Cell::new(false);
        let engine_cell = std::cell::RefCell::new((&mut self.engine, &mut self.last_result));
        let model_index = &self.model_index;
        let user_lexicon = &self.user_lexicon;
        let assets = &self.assets;
        let op = &self.op;

        let completer = |seed: &ModelMatch, rest: &ZiIndL| -> Option<SentenceCompletion> {
            let mut pair = engine_cell.borrow_mut();
            let (ref mut engine, ref mut last_result) = *pair;
            match complete_sentence_impl(*engine, model_index, last_result, seed, rest, cancel) {
                Ok(comp) => comp,
                Err(CancelledError) => {
                    cancelled.set(true);
                    None
                }
            }
        };

        let ce = CandidateEngine::new(&assets.dict, &assets.char_index, Some(model_index));
        let mut cands = ce.generate(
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
        self.append_english_tail(keys, &mut cands);
        self.refine_english_first(keys, &mut cands, &segs);
        Ok(cands)
    }

    fn generate_mixed(
        &mut self,
        split: &MixedSplit,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<RankedCandidate>, CancelledError> {
        let tail = self.committed_tail64().to_string();
        let last_result_snapshot = self.last_result.clone();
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
        let cands = build_mixed_candidates(&split.keys, split, &env);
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
                    self.engine.seq_rm(self.commit_offset, -1);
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
        let prompt_words = user_lexicon.build_prompt_words(&assets.dict, PROMPT_USER_WORDS_CAP);
        if !prompt_words.is_empty() {
            prompt.push_str("\n用户词库（这些是用户常用词，应优先作为候选）：");
            for (i, w) in prompt_words.iter().enumerate() {
                if i > 0 {
                    prompt.push('、');
                }
                prompt.push_str(w);
            }
        }

        let mut prompt_tokens = engine.build_prompt(&prompt);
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

        let commit_offset = engine.n_past();
        let ready_at_ms = now_ms();
        let active_session = "default".to_string();
        let mut sessions = BTreeMap::new();
        sessions.insert(
            active_session.clone(),
            SessionState::from_prompt(&prompt_tokens, &prompt_result, ready_at_ms),
        );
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
        let mut st = self.core_mu.lock().unwrap_or_else(|e| e.into_inner());
        let _ = st.activate_session_locked(session_id);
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
        st.engine.n_seq_max()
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
        if let Some(s) = st.sessions.get_mut(session_id) {
            s.has_kv = !bytes.is_empty();
            s.kv = bytes;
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
