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
pub mod trie_rescorer;
pub mod user_lexicon;
pub mod utf8;

pub use candidates::{
    CandidateEngine, RankedCandidate, SentenceCompleter, SentenceCompletion, dict_path_margin,
    promote_homophone, promote_homophone_with_options, sort_tiered, user_word_score,
};
pub use char_index::{CharEntry, CharIndex, char_score, char_score_with_fuzzy};
pub use charset::CharsetConverter;
pub use dict::{
    Dict, DictEntry, FUZZY_SYLLABLE_COST_PENALTY, LatticePenalties, SentencePath, SyllableLattice,
    word_cost,
};
pub use engine::{
    CancelToken, DeviceBackend, DeviceInfo, DeviceKind, InferenceEngine, KvPos,
    MockInferenceEngine, TokenId, TrieBatchSpec, TrieEvalNode, TrieNodeLogits, logsumexp_f32,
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
    MAX_INACTIVE_SESSIONS, MAX_KV_SNAPSHOTS, PROMPT_USER_WORDS_CAP, SESSION_TTL_MS, SessionSwitch,
    USER_PROMPT, UserDataSnapshot, UserWordEntry, compute_retained_user_tokens,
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
pub use trie_rescorer::{
    CPU_MAX_CANDIDATES, CPU_MAX_TRIE_NODES, GPU_MAX_CANDIDATES, GPU_MAX_TRIE_NODES,
    MAX_CACHED_INTERNAL_NODES, RescoreOutcome, RescoreProposal, SpeculativeTrieCache,
    TrieCancelledError, f16_to_f32, f32_to_f16, gather_mixed_proposals, gather_pure_proposals,
    max_candidates_for_backend, max_trie_nodes_for_backend, mode_d_supported, rescore_and_fuse,
};
pub use user_lexicon::{
    BoostableCandidate, PROMPT_HIGH_FREQ_HOMOPHONE_THRESHOLD, PROMPT_HIGH_FREQ_MIN_COUNT,
    PROMPT_MIN_COUNT, PersistSnapshot, UserLexicon, UserWordHit, normalize_learned_word,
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
