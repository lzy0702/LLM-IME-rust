#![forbid(unsafe_code)]

pub mod candidate_layout;
pub mod candidate_wait;
pub mod diagnostics;
pub mod input_state;
pub mod key;
pub mod language_bar;
pub mod launch;
pub mod shift_tracker;
pub mod special_input;
pub mod symbol_table;

pub use candidate_layout::{
    CandidateLayout, CandidateLayoutItem, CandidateLayoutMode, CandidateMeasure,
    CandidateWindowContent, CandidateWindowItem, CandidateWindowStatus, PointI, RectF, RectI,
    SizeI, build_candidate_layout, build_horizontal_layout, build_vertical_layout,
    candidate_window_pixel_size, hit_test_candidate, hit_test_page_navigation,
    limit_work_area_for_input_pane, place_candidate_window, place_candidate_window_with_gap,
    should_preserve_candidate_window,
};
pub use candidate_wait::{CANDIDATE_REFRESH_WAIT, wait_for_candidate_refresh};
pub use diagnostics::{
    MAX_DIAGNOSTIC_LOG_BYTES, format_redacted_worker_metric, has_failed_hresult,
    sanitize_diagnostic_line, should_log_diagnostic,
};
pub use input_state::{
    Candidate, InputPhase, InputStateMachine, KeyAction, KeyDecision, MAX_CANDIDATES,
    MAX_RAW_KEYS, SpecialInputMode,
};
pub use key::{
    KeyModifiers, VK_BACK, VK_ESCAPE, VK_LSHIFT, VK_NEXT, VK_OEM_4, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RSHIFT,
    VK_SHIFT, VK_SPACE, VirtualKey,
};
pub use language_bar::{
    BackendUiState, LanguageBarClickAction, LanguageBarMenuEntry, LanguageBarState, MenuCommand,
    TF_CONVERSIONMODE_NATIVE, build_language_bar_menu, build_language_bar_text,
    build_language_bar_tooltip, conversion_mode_for_ascii,
};
pub use launch::{
    BACKEND_IMAGE_NAME, LAUNCH_COOLDOWN_FILENAME, LaunchAction, LaunchProbeInput,
    decide_launch_action, is_backend_image_name, is_launch_cooldown_active,
    parse_launch_cooldown_ms,
};
pub use llm_ime_proto::{CharsetMode, FrontendSettings, PunctStyle};
pub use shift_tracker::track_shift_combo;
pub use special_input::query_advanced_special_candidates;
pub use symbol_table::{
    merge_inline_symbol_candidates, query_symbol_candidates, query_symbol_category_candidates,
};
