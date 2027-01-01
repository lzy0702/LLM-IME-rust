pub mod accessibility;
pub mod candidate_window;
pub mod caret_position;
pub mod language_bar;
pub mod uiless_element;

pub use accessibility::{CandidateAccessibilityRoot, CandidateAccessibleItem, UiaSelectionCallback};
pub use candidate_window::{
    colors_for_theme, is_dark_color, CandidateColors, CandidateWindow, CANDIDATE_WINDOW_CLASS,
};
pub use caret_position::{
    get_input_pane_rect, normalize_caret_rect, resolve_caret_rect,
    resolve_caret_rect_with_composition, select_caret_tier, CaretEditSession, CaretResolution,
};
pub use language_bar::{
    create_mode_hicon, menu_command_from_id, populate_language_bar_menu, LANGBAR_SOURCE_COOKIE,
};
pub use uiless_element::{CandidateUiElement, CandidateUiElementCallbacks};
