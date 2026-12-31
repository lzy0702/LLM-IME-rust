use llm_ime_proto::{CharsetMode, FrontendSettings, PunctStyle};

use crate::candidate_layout::CandidateLayoutMode;

pub const TF_CONVERSIONMODE_NATIVE: u32 = 0x0001;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendUiState {
    #[default]
    Unknown,
    Online,
    Offline,
    Starting,
}

impl BackendUiState {
    pub const fn as_zh(self) -> &'static str {
        match self {
            Self::Unknown => "未知",
            Self::Online => "在线",
            Self::Offline => "离线",
            Self::Starting => "启动中",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageBarClickAction {
    None,
    ToggleAsciiMode,
    ShowMenu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LanguageBarState {
    pub ascii_mode: bool,
    pub punct_style: PunctStyle,
    pub charset: CharsetMode,
    pub backend: BackendUiState,
    pub vertical: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    ToggleMode,
    PunctFull,
    PunctHalf,
    PunctAuto,
    CharsetOff,
    CharsetSimplified,
    CharsetTraditional,
    StartBackend,
    ToggleLayout,
    OpenSettings,
}

impl MenuCommand {
    pub const fn id(self) -> u32 {
        match self {
            Self::ToggleMode => 1,
            Self::PunctFull => 2,
            Self::PunctHalf => 3,
            Self::PunctAuto => 4,
            Self::CharsetOff => 5,
            Self::CharsetSimplified => 6,
            Self::CharsetTraditional => 7,
            Self::StartBackend => 8,
            Self::ToggleLayout => 9,
            Self::OpenSettings => 10,
        }
    }

    pub const fn from_id(id: u32) -> Option<Self> {
        match id {
            1 => Some(Self::ToggleMode),
            2 => Some(Self::PunctFull),
            3 => Some(Self::PunctHalf),
            4 => Some(Self::PunctAuto),
            5 => Some(Self::CharsetOff),
            6 => Some(Self::CharsetSimplified),
            7 => Some(Self::CharsetTraditional),
            8 => Some(Self::StartBackend),
            9 => Some(Self::ToggleLayout),
            10 => Some(Self::OpenSettings),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageBarMenuEntry {
    pub command: Option<MenuCommand>,
    pub text: &'static str,
    pub checked: bool,
    pub separator: bool,
}

impl LanguageBarMenuEntry {
    const fn item(command: MenuCommand, text: &'static str, checked: bool) -> Self {
        Self {
            command: Some(command),
            text,
            checked,
            separator: false,
        }
    }

    const fn separator() -> Self {
        Self {
            command: None,
            text: "",
            checked: false,
            separator: true,
        }
    }
}

/// Flips only `TF_CONVERSIONMODE_NATIVE` (`0x0001`), preserving all other bits.
pub const fn conversion_mode_for_ascii(current: u32, ascii: bool) -> u32 {
    if ascii {
        current & !TF_CONVERSIONMODE_NATIVE
    } else {
        current | TF_CONVERSIONMODE_NATIVE
    }
}

pub const fn build_language_bar_text(state: &LanguageBarState) -> &'static str {
    if state.ascii_mode { "英" } else { "中" }
}

pub fn build_language_bar_tooltip(state: &LanguageBarState) -> String {
    let mode = if state.ascii_mode {
        "英文输入"
    } else {
        "中文输入"
    };
    let punct = match state.punct_style {
        PunctStyle::Full => "全角",
        PunctStyle::Half => "半角",
        PunctStyle::Auto => "跟随上文",
    };
    let charset = match state.charset {
        CharsetMode::Off => "原样",
        CharsetMode::Simplified => "简体",
        CharsetMode::Traditional => "繁体",
    };
    let layout = if state.vertical { "竖排" } else { "横排" };
    format!(
        "LLM IME：{mode}\n标点：{punct}\n字符集：{charset}\n后端：{}\n布局：{layout}\n左键切换中英，右键打开设置",
        state.backend.as_zh()
    )
}

/// Builds the 11-entry language bar context menu matching the C++ reference.
pub fn build_language_bar_menu(
    state: &LanguageBarState,
    settings: &FrontendSettings,
    layout_mode: CandidateLayoutMode,
) -> Vec<LanguageBarMenuEntry> {
    vec![
        LanguageBarMenuEntry::item(
            MenuCommand::ToggleMode,
            if state.ascii_mode {
                "切到中文"
            } else {
                "切到英文"
            },
            false,
        ),
        LanguageBarMenuEntry::separator(),
        LanguageBarMenuEntry::item(
            MenuCommand::PunctFull,
            "全角标点",
            settings.punct_style == PunctStyle::Full,
        ),
        LanguageBarMenuEntry::item(
            MenuCommand::PunctHalf,
            "半角标点",
            settings.punct_style == PunctStyle::Half,
        ),
        LanguageBarMenuEntry::item(
            MenuCommand::PunctAuto,
            "标点跟随上文",
            settings.punct_style == PunctStyle::Auto,
        ),
        LanguageBarMenuEntry::item(
            MenuCommand::CharsetOff,
            "字符集：原样",
            settings.charset == CharsetMode::Off,
        ),
        LanguageBarMenuEntry::item(
            MenuCommand::CharsetSimplified,
            "字符集：简体",
            settings.charset == CharsetMode::Simplified,
        ),
        LanguageBarMenuEntry::item(
            MenuCommand::CharsetTraditional,
            "字符集：繁体",
            settings.charset == CharsetMode::Traditional,
        ),
        LanguageBarMenuEntry::item(MenuCommand::StartBackend, "启动 / 重连后端", false),
        LanguageBarMenuEntry::item(
            MenuCommand::ToggleLayout,
            if layout_mode == CandidateLayoutMode::Vertical {
                "切到横排候选"
            } else {
                "切到竖排候选"
            },
            false,
        ),
        LanguageBarMenuEntry::item(MenuCommand::OpenSettings, "打开 LLM IME 设置", false),
    ]
}
