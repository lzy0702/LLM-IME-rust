use std::collections::HashSet;

use llm_ime_proto::{FrontendSettings, PunctStyle};

use crate::key::{
    KeyModifiers, VK_BACK, VK_ESCAPE, VK_NEXT, VK_OEM_4, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
    VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_SPACE, VirtualKey,
};

pub const MAX_RAW_KEYS: usize = 256;
pub const MAX_CANDIDATES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Candidate {
    pub word: String,
    pub consumed_keys: usize,
    pub local: bool,
    pub informational: bool,
}

impl Candidate {
    pub fn new(word: impl Into<String>, consumed_keys: usize) -> Self {
        Self {
            word: word.into(),
            consumed_keys,
            local: false,
            informational: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputPhase {
    Disabled,
    #[default]
    Empty,
    Composing,
    Selecting,
    Committing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpecialInputMode {
    #[default]
    None,
    Symbols,
    Numbers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyAction {
    #[default]
    Pass,
    StartSpecial,
    Append,
    Backspace,
    CommitCandidate,
    CommitRaw,
    CommitPunctuation,
    Cancel,
    PagePrevious,
    PageNext,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyDecision {
    pub action: KeyAction,
    pub special_mode: SpecialInputMode,
    pub ascii: Option<char>,
    pub candidate_index: usize,
    pub consumed_keys: usize,
    pub commit_text: String,
    pub learning_text: String,
    pub punctuation: String,
}

impl KeyDecision {
    pub fn pass() -> Self {
        Self::default()
    }

    pub fn append(ch: char) -> Self {
        Self {
            action: KeyAction::Append,
            ascii: Some(ch),
            ..Self::default()
        }
    }

    pub fn eaten(&self) -> bool {
        self.action != KeyAction::Pass
    }

    pub fn requests_candidates(&self) -> bool {
        matches!(self.action, KeyAction::Append | KeyAction::Backspace)
    }
}

fn is_ascii_punctuation(ch: char) -> bool {
    ch.is_ascii_graphic() && !ch.is_ascii_alphanumeric()
}

fn is_v_mode_operator(ch: char) -> bool {
    matches!(ch, '.' | ':' | '+' | '-' | '*' | '/' | '^' | '!' | '(' | ')')
}

fn full_punctuation(ch: char, single_open: bool, double_open: bool) -> Option<&'static str> {
    match ch {
        ',' => Some("，"),
        '.' => Some("。"),
        '?' => Some("？"),
        '!' => Some("！"),
        ';' => Some("；"),
        ':' => Some("："),
        '\'' => Some(if single_open { "’" } else { "‘" }),
        '"' => Some(if double_open { "”" } else { "“" }),
        '(' => Some("（"),
        ')' => Some("）"),
        '[' => Some("【"),
        ']' => Some("】"),
        '{' => Some("『"),
        '}' => Some("』"),
        '<' => Some("《"),
        '>' => Some("》"),
        '\\' => Some("、"),
        '^' => Some("……"),
        '_' => Some("——"),
        '/' => Some("/"),
        '|' => Some("|"),
        '`' => Some("`"),
        '~' => Some("~"),
        '@' => Some("@"),
        '#' => Some("#"),
        '$' => Some("$"),
        '%' => Some("%"),
        '&' => Some("&"),
        '*' => Some("*"),
        '-' => Some("-"),
        '+' => Some("+"),
        '=' => Some("="),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct InputStateMachine {
    enabled: bool,
    ascii_mode: bool,
    offline: bool,
    loading: bool,
    page_up_down_enabled: bool,
    minus_equal_enabled: bool,
    comma_period_enabled: bool,
    brackets_enabled: bool,
    camel_case_english: bool,
    punct_style: PunctStyle,
    last_commit_ascii: bool,
    last_commit_digit: bool,
    single_quote_open: bool,
    double_quote_open: bool,
    phase: InputPhase,
    special_mode: SpecialInputMode,
    raw_keys: String,
    candidates: Vec<Candidate>,
    page_size: usize,
    page_start: usize,
    selected_index: usize,
    generation: u64,
    candidates_generation: u64,
}

impl Default for InputStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl InputStateMachine {
    pub fn new() -> Self {
        Self {
            enabled: true,
            ascii_mode: false,
            offline: false,
            loading: false,
            page_up_down_enabled: true,
            minus_equal_enabled: true,
            comma_period_enabled: true,
            brackets_enabled: false,
            camel_case_english: false,
            punct_style: PunctStyle::Full,
            last_commit_ascii: false,
            last_commit_digit: false,
            single_quote_open: false,
            double_quote_open: false,
            phase: InputPhase::Empty,
            special_mode: SpecialInputMode::None,
            raw_keys: String::new(),
            candidates: Vec::new(),
            page_size: 9,
            page_start: 0,
            selected_index: 0,
            generation: 0,
            candidates_generation: 0,
        }
    }

    pub fn preview_key(&self, key: VirtualKey, modifiers: &KeyModifiers) -> KeyDecision {
        if !self.enabled || self.ascii_mode || modifiers.control || modifiers.alt || modifiers.win {
            return KeyDecision::pass();
        }

        let letter = key.is_ascii_upper();
        if !self.composing() {
            if letter && !modifiers.shift && (key.0 == b'U' as u16 || key.0 == b'V' as u16) {
                return KeyDecision {
                    action: KeyAction::StartSpecial,
                    special_mode: if key.0 == b'U' as u16 {
                        SpecialInputMode::Symbols
                    } else {
                        SpecialInputMode::Numbers
                    },
                    ascii: Some((key.0 as u8 + 32) as char),
                    ..KeyDecision::default()
                };
            }
            if letter && !modifiers.shift {
                return KeyDecision::append((key.0 as u8 + 32) as char);
            }
            // M33: with camelCaseEnglish on, Shift+letter joins composition with upper case.
            if self.camel_case_english && letter && modifiers.shift {
                return KeyDecision::append(key.0 as u8 as char);
            }
            if let Some(ch) = modifiers.character
                && (ch.is_ascii_digit() || is_ascii_punctuation(ch))
            {
                return self.preview_punctuation(ch);
            }
            return KeyDecision::pass();
        }

        if self.special_mode == SpecialInputMode::Numbers && key.is_ascii_digit() && !modifiers.shift
        {
            if self.raw_keys.len() >= MAX_RAW_KEYS {
                return self.commit_raw(None);
            }
            return KeyDecision::append(key.0 as u8 as char);
        }

        // UX fix #1 (spec §8.2 item 1): in v-mode, accept live date/time/formula
        // operators before page keys and generic punctuation handling.
        if self.special_mode == SpecialInputMode::Numbers
            && let Some(ch) = modifiers.character
            && is_v_mode_operator(ch)
        {
            if self.raw_keys.len() >= MAX_RAW_KEYS {
                return self.commit_raw(None);
            }
            return KeyDecision::append(ch);
        }

        if (letter || key == VK_OEM_7) && !modifiers.shift {
            if self.raw_keys.len() >= MAX_RAW_KEYS {
                return self.commit_raw(Some(key));
            }
            let ch = if letter {
                (key.0 as u8 + 32) as char
            } else {
                '\''
            };
            return KeyDecision::append(ch);
        }

        // M33: composing + Shift+letter appends upper case when toggle is on.
        if self.camel_case_english && letter && modifiers.shift {
            if self.raw_keys.len() >= MAX_RAW_KEYS {
                return self.commit_raw(Some(key));
            }
            return KeyDecision::append(key.0 as u8 as char);
        }

        if key == VK_BACK {
            return KeyDecision {
                action: KeyAction::Backspace,
                ..KeyDecision::default()
            };
        }
        if key == VK_ESCAPE {
            return KeyDecision {
                action: KeyAction::Cancel,
                ..KeyDecision::default()
            };
        }

        if self.has_fresh_candidates() {
            let previous = (self.page_up_down_enabled && key == VK_PRIOR)
                || (!modifiers.shift
                    && ((self.minus_equal_enabled && key == VK_OEM_MINUS)
                        || (self.comma_period_enabled && key == VK_OEM_COMMA)
                        || (self.brackets_enabled && key == VK_OEM_4)));
            let next = (self.page_up_down_enabled && key == VK_NEXT)
                || (!modifiers.shift
                    && ((self.minus_equal_enabled && key == VK_OEM_PLUS)
                        || (self.comma_period_enabled && key == VK_OEM_PERIOD)
                        || (self.brackets_enabled && key == VK_OEM_6)));
            if previous || next {
                return KeyDecision {
                    action: if previous {
                        KeyAction::PagePrevious
                    } else {
                        KeyAction::PageNext
                    },
                    ..KeyDecision::default()
                };
            }
        }

        if key == VK_RETURN {
            return self.commit_raw(None);
        }
        if key == VK_SPACE {
            if self.has_fresh_candidates() {
                return self.preview_candidate(self.selected_index);
            }
            return self.commit_raw(Some(VK_SPACE));
        }
        if (b'1' as u16..=b'9' as u16).contains(&key.0) && !modifiers.shift {
            let index = self.page_start + (key.0 - b'1' as u16) as usize;
            if self.has_fresh_candidates()
                && index < self.candidates.len()
                && index < self.page_start + self.page_size
            {
                return self.preview_candidate(index);
            }
            return self.commit_raw(Some(key));
        }
        if let Some(ch) = modifiers.character
            && is_ascii_punctuation(ch)
        {
            return self.preview_punctuation(ch);
        }
        KeyDecision::pass()
    }

    pub fn preview_candidate(&self, candidate_index: usize) -> KeyDecision {
        if !self.has_fresh_candidates()
            || candidate_index < self.page_start
            || candidate_index >= self.candidates.len()
            || candidate_index >= self.page_start + self.page_size
            || self.candidates[candidate_index].informational
        {
            return KeyDecision::pass();
        }
        let candidate = &self.candidates[candidate_index];
        KeyDecision {
            action: KeyAction::CommitCandidate,
            candidate_index,
            consumed_keys: candidate.consumed_keys,
            commit_text: candidate.word.clone(),
            learning_text: if candidate.local {
                String::new()
            } else {
                candidate.word.clone()
            },
            ..KeyDecision::default()
        }
    }

    pub fn apply(&mut self, decision: &KeyDecision) {
        match decision.action {
            KeyAction::Pass => {}
            KeyAction::StartSpecial => {
                self.special_mode = decision.special_mode;
                if let Some(ch) = decision.ascii {
                    self.raw_keys.push(ch);
                }
                self.generation += 1;
                self.clear_candidates();
                self.loading = true;
                self.phase = InputPhase::Composing;
            }
            KeyAction::Append => {
                if let Some(ch) = decision.ascii {
                    self.raw_keys.push(ch);
                }
                self.generation += 1;
                self.clear_candidates();
                self.loading = true;
                self.phase = InputPhase::Composing;
            }
            KeyAction::Backspace => {
                self.raw_keys.pop();
                self.generation += 1;
                self.clear_candidates();
                self.loading = !self.raw_keys.is_empty();
                if self.raw_keys.is_empty() {
                    self.special_mode = SpecialInputMode::None;
                }
                self.phase = if self.raw_keys.is_empty() {
                    InputPhase::Empty
                } else {
                    InputPhase::Composing
                };
            }
            KeyAction::CommitCandidate => {
                if decision.consumed_keys > 0 && decision.consumed_keys < self.raw_keys.len() {
                    self.raw_keys.drain(..decision.consumed_keys);
                    self.generation += 1;
                    self.clear_candidates();
                    self.loading = true;
                    self.phase = InputPhase::Composing;
                    self.update_commit_history(&decision.commit_text);
                } else {
                    self.phase = InputPhase::Committing;
                    self.update_commit_history(&decision.commit_text);
                    self.reset_after_commit();
                }
            }
            KeyAction::CommitRaw => {
                self.phase = InputPhase::Committing;
                self.update_commit_history(&decision.commit_text);
                self.reset_after_commit();
            }
            KeyAction::CommitPunctuation => {
                self.phase = InputPhase::Committing;
                let history_text = if decision.punctuation.is_empty() {
                    &decision.commit_text
                } else {
                    &decision.punctuation
                };
                self.update_commit_history(history_text);
                if decision.punctuation == "‘" || decision.punctuation == "’" {
                    self.single_quote_open = !self.single_quote_open;
                } else if decision.punctuation == "“" || decision.punctuation == "”" {
                    self.double_quote_open = !self.double_quote_open;
                }
                self.reset_after_commit();
            }
            KeyAction::Cancel => {
                self.reset_after_commit();
            }
            KeyAction::PagePrevious => {
                if self.page_start >= self.page_size {
                    self.page_start -= self.page_size;
                }
                self.selected_index = self.page_start;
            }
            KeyAction::PageNext => {
                if self.page_start + self.page_size < self.candidates.len() {
                    self.page_start += self.page_size;
                }
                self.selected_index = self
                    .page_start
                    .min(self.candidates.len().saturating_sub(1));
            }
        }
    }

    pub fn apply_candidates(
        &mut self,
        generation: u64,
        keys: &str,
        candidates: &[Candidate],
    ) -> bool {
        if !self.composing() || generation != self.generation || keys != self.raw_keys {
            return false;
        }

        self.candidates.clear();
        let mut seen: HashSet<(usize, &str)> = HashSet::new();
        for candidate in candidates {
            if candidate.consumed_keys == 0
                || candidate.consumed_keys > self.raw_keys.len()
                || candidate.word.is_empty()
            {
                continue;
            }
            if seen.insert((candidate.consumed_keys, candidate.word.as_str())) {
                self.candidates.push(candidate.clone());
                if self.candidates.len() == MAX_CANDIDATES {
                    break;
                }
            }
        }

        // Advancing generation retires cached key previews that predate these results.
        self.generation += 1;
        self.candidates_generation = self.generation;
        self.offline = false;
        self.loading = false;
        self.page_start = 0;
        self.selected_index = 0;
        self.phase = if self.candidates.is_empty() {
            InputPhase::Composing
        } else {
            InputPhase::Selecting
        };
        true
    }

    pub fn set_offline(&mut self, generation: u64, keys: &str) -> bool {
        if !self.composing() || generation != self.generation || keys != self.raw_keys {
            return false;
        }
        self.clear_candidates();
        self.candidates_generation = generation;
        self.offline = true;
        self.phase = InputPhase::Composing;
        true
    }

    pub fn apply_settings(&mut self, settings: &FrontendSettings) {
        self.set_page_size(settings.page_size as usize);
        self.set_page_keys(
            settings.page_keys.page_up_down,
            settings.page_keys.minus_equal,
            settings.page_keys.comma_period,
            settings.page_keys.brackets,
        );
        self.set_punct_style(settings.punct_style);
        self.set_camel_case_english(settings.camel_case_english);
    }

    pub fn cancel(&mut self) {
        if self.composing() || self.phase == InputPhase::Committing {
            self.reset_after_commit();
        }
    }

    pub fn clear_candidates(&mut self) {
        self.candidates.clear();
        self.candidates_generation = 0;
        self.page_start = 0;
        self.selected_index = 0;
        self.offline = false;
        self.loading = false;
        if self.phase == InputPhase::Selecting {
            self.phase = InputPhase::Composing;
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !self.enabled {
            self.cancel();
            self.phase = InputPhase::Disabled;
        } else if self.phase == InputPhase::Disabled {
            self.phase = InputPhase::Empty;
        }
    }

    pub fn set_ascii_mode(&mut self, ascii_mode: bool) {
        self.ascii_mode = ascii_mode;
    }

    pub fn set_page_size(&mut self, page_size: usize) {
        self.page_size = page_size.clamp(1, 9);
        self.page_start = 0;
        self.selected_index = 0;
    }

    pub fn set_page_keys(
        &mut self,
        page_up_down: bool,
        minus_equal: bool,
        comma_period: bool,
        brackets: bool,
    ) {
        self.page_up_down_enabled = page_up_down;
        self.minus_equal_enabled = minus_equal;
        self.comma_period_enabled = comma_period;
        self.brackets_enabled = brackets;
    }

    pub fn set_punct_style(&mut self, style: PunctStyle) {
        self.punct_style = style;
    }

    pub fn set_camel_case_english(&mut self, enabled: bool) {
        self.camel_case_english = enabled;
    }

    pub fn select_candidate_for_display(&mut self, candidate_index: usize) -> bool {
        if !self.has_fresh_candidates() || candidate_index >= self.candidates.len() {
            return false;
        }
        self.selected_index = candidate_index;
        self.page_start = (candidate_index / self.page_size) * self.page_size;
        true
    }

    pub fn set_page_start_for_display(&mut self, page_start: usize) -> bool {
        if !self.has_fresh_candidates()
            || page_start >= self.candidates.len()
            || !page_start.is_multiple_of(self.page_size)
        {
            return false;
        }
        self.page_start = page_start;
        self.selected_index = page_start;
        true
    }

    pub fn phase(&self) -> InputPhase {
        self.phase
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn ascii_mode(&self) -> bool {
        self.ascii_mode
    }

    pub fn offline(&self) -> bool {
        self.offline
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn punct_style(&self) -> PunctStyle {
        self.punct_style
    }

    pub fn special_mode(&self) -> SpecialInputMode {
        self.special_mode
    }

    pub fn last_commit_ascii(&self) -> bool {
        self.last_commit_ascii
    }

    pub fn last_commit_digit(&self) -> bool {
        self.last_commit_digit
    }

    pub fn composing(&self) -> bool {
        matches!(self.phase, InputPhase::Composing | InputPhase::Selecting)
    }

    pub fn has_fresh_candidates(&self) -> bool {
        !self.candidates.is_empty() && self.candidates_generation == self.generation
    }

    pub fn raw_keys(&self) -> &str {
        &self.raw_keys
    }

    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    pub fn page_size(&self) -> usize {
        self.page_size
    }

    pub fn page_start(&self) -> usize {
        self.page_start
    }

    pub fn selected_index(&self) -> usize {
        self.selected_index
    }

    pub fn page_count(&self) -> usize {
        if self.candidates.is_empty() {
            0
        } else {
            self.candidates.len().div_ceil(self.page_size)
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn commit_raw(&self, suffix: Option<VirtualKey>) -> KeyDecision {
        let mut commit_text = self.raw_keys.clone();
        if let Some(key) = suffix {
            if key == VK_SPACE {
                commit_text.push(' ');
            } else if (b'1' as u16..=b'9' as u16).contains(&key.0) {
                commit_text.push(key.0 as u8 as char);
            } else if key.is_ascii_upper() {
                // M33: camelCase toggle keeps the typed upper-case suffix.
                let byte = if self.camel_case_english {
                    key.0 as u8
                } else {
                    key.0 as u8 + 32
                };
                commit_text.push(byte as char);
            } else if key == VK_OEM_7 {
                commit_text.push('\'');
            }
        }
        KeyDecision {
            action: KeyAction::CommitRaw,
            commit_text,
            ..KeyDecision::default()
        }
    }

    fn preview_punctuation(&self, ch: char) -> KeyDecision {
        let digit = ch.is_ascii_digit();
        let ascii = digit
            || self.punct_style == PunctStyle::Half
            || (self.punct_style == PunctStyle::Auto && self.last_commit_ascii)
            || (ch == '.' && !self.composing() && self.last_commit_digit);
        let punctuation = if ascii {
            ch.to_string()
        } else {
            match full_punctuation(ch, self.single_quote_open, self.double_quote_open) {
                Some(mapped) => mapped.to_string(),
                None => return KeyDecision::pass(),
            }
        };

        let mut decision = KeyDecision {
            action: KeyAction::CommitPunctuation,
            punctuation: punctuation.clone(),
            commit_text: self.raw_keys.clone(),
            ..KeyDecision::default()
        };

        // UX fix #3 (spec §8.2 item 3): never commit informational help banners
        // and never send local inline symbols into backend learning.
        if !digit && self.has_fresh_candidates() {
            let selected = &self.candidates[self.selected_index];
            if !selected.informational && selected.consumed_keys == self.raw_keys.len() {
                decision.consumed_keys = selected.consumed_keys;
                decision.learning_text = if selected.local {
                    String::new()
                } else {
                    selected.word.clone()
                };
                decision.commit_text = selected.word.clone();
            }
        }

        decision.commit_text.push_str(&punctuation);
        decision
    }

    fn update_commit_history(&mut self, text: &str) {
        let trimmed = text.trim_end_matches([' ', '\t', '\r', '\n']);
        let Some(last) = trimmed.chars().next_back() else {
            self.last_commit_ascii = false;
            self.last_commit_digit = false;
            return;
        };
        self.last_commit_digit = last.is_ascii_digit();
        self.last_commit_ascii = self.last_commit_digit || last.is_ascii_alphabetic();
    }

    fn reset_after_commit(&mut self) {
        self.generation += 1;
        self.special_mode = SpecialInputMode::None;
        self.raw_keys.clear();
        self.clear_candidates();
        self.phase = if self.enabled {
            InputPhase::Empty
        } else {
            InputPhase::Disabled
        };
    }
}
