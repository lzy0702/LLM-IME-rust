#![forbid(unsafe_code)]

pub mod candidate_wait;
pub mod input_state;
pub mod key;
pub mod shift_tracker;
pub mod special_input;
pub mod symbol_table;

pub use candidate_wait::{CANDIDATE_REFRESH_WAIT, wait_for_candidate_refresh};
pub use input_state::{
    Candidate, InputPhase, InputStateMachine, KeyAction, KeyDecision, MAX_CANDIDATES,
    MAX_RAW_KEYS, SpecialInputMode,
};
pub use key::{
    KeyModifiers, VK_BACK, VK_ESCAPE, VK_LSHIFT, VK_NEXT, VK_OEM_4, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RSHIFT,
    VK_SHIFT, VK_SPACE, VirtualKey,
};
pub use llm_ime_proto::{CharsetMode, FrontendSettings, PunctStyle};
pub use shift_tracker::track_shift_combo;
pub use special_input::query_advanced_special_candidates;
pub use symbol_table::{
    merge_inline_symbol_candidates, query_symbol_candidates, query_symbol_category_candidates,
};
