#![forbid(unsafe_code)]

pub mod char_index;
pub mod charset;
pub mod dict;
pub mod engine;
pub mod model_index;
pub mod pinyin;
pub mod test_support;
pub mod user_lexicon;
pub mod utf8;

pub use char_index::{CharEntry, CharIndex, char_score};
pub use charset::CharsetConverter;
pub use dict::{Dict, DictEntry, SentencePath, SyllableLattice, word_cost};
pub use engine::{
    CancelToken, DeviceBackend, DeviceInfo, DeviceKind, InferenceEngine, KvPos,
    MockInferenceEngine, TokenId,
};
pub use model_index::{ModelIndex, ModelMatch};
pub use pinyin::{
    PinyinOptions, PinyinSegmentation, SegmentationKind, ZiIndAndKey, ZiIndL, is_full_pinyin,
    pinyin_segmentations,
};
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
