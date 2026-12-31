#![forbid(unsafe_code)]

pub mod candidates;
pub mod char_index;
pub mod charset;
pub mod dict;
pub mod engine;
pub mod english;
pub mod mixed_candidates;
pub mod mixed_input;
pub mod model_index;
pub mod orchestrator;
pub mod persist;
pub mod pinyin;
pub mod stats;
pub mod test_support;
pub mod user_lexicon;
pub mod utf8;

pub use candidates::{
    CandidateEngine, RankedCandidate, SentenceCompleter, SentenceCompletion, dict_path_margin,
    promote_homophone, sort_tiered, user_word_score,
};
pub use char_index::{CharEntry, CharIndex, char_score};
pub use charset::CharsetConverter;
pub use dict::{Dict, DictEntry, SentencePath, SyllableLattice, word_cost};
pub use engine::{
    CancelToken, DeviceBackend, DeviceInfo, DeviceKind, InferenceEngine, KvPos,
    MockInferenceEngine, TokenId,
};
pub use english::EnglishLexicon;
pub use mixed_candidates::{MixedEnv, build_mixed_candidates};
pub use mixed_input::{
    MixedSegment, MixedSegmentKind, MixedSplit, MixedSplitKind, STRONG_CN_JIANPIN_FREQ,
    ends_with_english_text, has_strong_cn_jianpin, is_short_english_word, split_mixed_input,
};
pub use model_index::{ModelIndex, ModelMatch};
pub use orchestrator::{
    BASE_PROMPT, BackendCore, COMPLETE_SENTENCE_BUDGET, COMPLETE_SENTENCE_MAX_STEPS, CommitOutcome,
    CommitReq, ContextSnapshot, ContextTokenEntry, EngineStatusSnapshot, LinguisticAssets,
    MAX_INACTIVE_SESSIONS, MAX_KV_SNAPSHOTS, SESSION_TTL_MS, SessionSwitch, UserDataSnapshot,
    UserWordEntry, compute_retained_user_tokens,
};
pub use persist::{
    MAX_PERSIST_FAILURES, PersistConfig, PersistWriteHook, PersistWriterFn, persist_backoff,
};
pub use pinyin::{
    PairScoreFn, PinyinOptions, PinyinSegmentation, ScoreCallbacks, SegmentationKind,
    SyllableScoreFn, ZiIndAndKey, ZiIndL, is_full_pinyin, is_pinyin_correctable, is_pinyin_prefix,
    is_pinyin_syllable, max_pinyin_syllable_len, pinyin_segmentations,
    pinyin_segmentations_with_scores,
};
pub use stats::{DoubleRingBuffer, INPUT_LOG_MAX_LEN, InputLogSnapshot, LastCandidatesSnapshot};
pub use user_lexicon::{
    BoostableCandidate, PersistSnapshot, UserLexicon, UserWordHit, normalize_learned_word,
};
pub use utf8::{align_utf8_token_start, is_utf8_continuation_byte};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BeError {
    #[error("I/O error: {0}")]
    Io(String),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("missing asset: {0}")]
    MissingAsset(String),
    #[error("invalid state: {0}")]
    InvalidState(String),
}
