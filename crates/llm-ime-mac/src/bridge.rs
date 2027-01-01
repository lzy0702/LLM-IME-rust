use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use llm_ime_fe_core::{
    CANDIDATE_REFRESH_WAIT, Candidate, CandidateLayout, CandidateLayoutMode, CandidateMeasure,
    InputStateMachine, KeyAction, SpecialInputMode, VirtualKey, build_candidate_layout,
    hit_test_candidate, hit_test_page_navigation, query_advanced_special_candidates,
    wait_for_candidate_refresh,
};
use llm_ime_proto::{CharsetMode, FrontendSettingsPatch, PunctStyle};
use serde::Serialize;

use crate::key_map::{
    MAC_MOD_SHIFT, ShiftTapTracker, build_key_modifiers, map_macos_keycode,
    should_passthrough_shortcut,
};
use crate::launcher::{BackendLauncher, LauncherConfig, LauncherState};
use crate::uds_client::{UdsClientHandle, UdsWorkerEvent};

pub const ACT_NONE: u8 = 0x00;
pub const ACT_HANDLED: u8 = 0x01;
pub const ACT_COMMIT: u8 = 0x02;
pub const ACT_UPDATE_PREEDIT: u8 = 0x04;
pub const ACT_UPDATE_CANDIDATES: u8 = 0x08;
pub const ACT_MODE_CHANGED: u8 = 0x10;

pub const HIT_PREV_PAGE: i32 = -1;
pub const HIT_NEXT_PAGE: i32 = -2;
pub const HIT_MISS: i32 = -3;

const DEFAULT_CANDIDATE_LIMIT: u16 = 45;
const DEFAULT_FONT_SIZE: f32 = 14.0;

pub type StateChangedCallback = Option<unsafe extern "C" fn(*mut c_void)>;

struct Notifier {
    user_data: usize,
    callback: StateChangedCallback,
    disabled: AtomicBool,
    in_flight: AtomicBool,
}

impl Notifier {
    fn new(user_data: *mut c_void, callback: StateChangedCallback) -> Self {
        Self {
            user_data: user_data as usize,
            callback,
            disabled: AtomicBool::new(false),
            in_flight: AtomicBool::new(false),
        }
    }

    fn disable(&self) {
        self.disabled.store(true, Ordering::Release);
    }

    /// Invokes the C callback outside any internal mutex lock, coalescing concurrent notifications.
    fn notify(&self) {
        if self.disabled.load(Ordering::Acquire) {
            return;
        }
        let Some(cb) = self.callback else {
            return;
        };
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        if !self.disabled.load(Ordering::Acquire) {
            unsafe {
                cb(self.user_data as *mut c_void);
            }
        }
        self.in_flight.store(false, Ordering::Release);
    }
}

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CandidateJson {
    pub word: String,
    pub consumed_keys: usize,
    pub local: bool,
    pub informational: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StateJson {
    pub preedit: String,
    pub composing: bool,
    pub loading: bool,
    pub offline: bool,
    pub connected: bool,
    pub ascii_mode: bool,
    pub punct_style: u8,
    pub charset: u8,
    pub vertical_layout: bool,
    pub special_mode: u8,
    pub page_size: usize,
    pub page_start: usize,
    pub page_count: usize,
    pub selected_index: usize,
    pub total_candidates: usize,
    pub candidates: Vec<CandidateJson>,
    pub launcher_state: String,
    pub status_text: String,
    pub missing_model: bool,
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RectJson {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct LayoutItemJson {
    pub candidate_index: usize,
    pub bounds: RectJson,
}

#[derive(Debug, Clone, Serialize)]
pub struct LayoutJson {
    pub width: f32,
    pub height: f32,
    pub footer_height: f32,
    pub previous_page_button: RectJson,
    pub next_page_button: RectJson,
    pub page_indicator: RectJson,
    pub items: Vec<LayoutItemJson>,
}

fn punct_style_to_u8(style: PunctStyle) -> u8 {
    match style {
        PunctStyle::Full => 0,
        PunctStyle::Half => 1,
        PunctStyle::Auto => 2,
    }
}

fn punct_style_from_u8(value: u8) -> PunctStyle {
    match value {
        1 => PunctStyle::Half,
        2 => PunctStyle::Auto,
        _ => PunctStyle::Full,
    }
}

fn charset_to_u8(mode: CharsetMode) -> u8 {
    match mode {
        CharsetMode::Off => 0,
        CharsetMode::Simplified => 1,
        CharsetMode::Traditional => 2,
    }
}

fn charset_from_u8(value: u8) -> CharsetMode {
    match value {
        1 => CharsetMode::Simplified,
        2 => CharsetMode::Traditional,
        _ => CharsetMode::Off,
    }
}

fn special_mode_to_u8(mode: SpecialInputMode) -> u8 {
    match mode {
        SpecialInputMode::None => 0,
        SpecialInputMode::Symbols => 1,
        SpecialInputMode::Numbers => 2,
    }
}

fn launcher_state_name(state: &LauncherState) -> &'static str {
    match state {
        LauncherState::Idle => "idle",
        LauncherState::Starting => "starting",
        LauncherState::Running => "running",
        LauncherState::MissingModel => "missing_model",
        LauncherState::Failed(_) => "failed",
    }
}

fn special_query_slice(raw_keys: &str) -> &str {
    if raw_keys.len() > 1 {
        &raw_keys[1..]
    } else {
        ""
    }
}

fn refresh_local_special_candidates(input: &mut InputStateMachine) -> bool {
    let mode = input.special_mode();
    if mode == SpecialInputMode::None || !input.composing() {
        return false;
    }
    let raw = input.raw_keys().to_string();
    let query = special_query_slice(&raw);
    let cands = query_advanced_special_candidates(mode, query, raw.len());
    let generation = input.generation();
    input.apply_candidates(generation, &raw, &cands)
}

struct BridgeState {
    input: InputStateMachine,
    shift_tracker: ShiftTapTracker,
    current_session_id: Option<String>,
    pending_commit: String,
    last_layout: CandidateLayout,
    vertical_layout: bool,
    charset: CharsetMode,
    connected: bool,
    candidate_seq: u64,
    launcher: BackendLauncher,
}

impl BridgeState {
    fn new(config: LauncherConfig) -> Self {
        Self {
            input: InputStateMachine::new(),
            shift_tracker: ShiftTapTracker::new(0),
            current_session_id: None,
            pending_commit: String::new(),
            last_layout: CandidateLayout::default(),
            vertical_layout: false,
            charset: CharsetMode::Off,
            connected: false,
            candidate_seq: 0,
            launcher: BackendLauncher::new(config),
        }
    }

    fn session_id_or_default(&self) -> String {
        self.current_session_id
            .clone()
            .unwrap_or_else(|| "default".to_string())
    }
}

struct SharedCore {
    state: Mutex<BridgeState>,
    candidate_cv: Condvar,
    notifier: Notifier,
}

impl SharedCore {
    fn handle_worker_event(&self, event: UdsWorkerEvent) {
        let mut should_notify = false;
        {
            let mut st = lock_unpoison(&self.state);
            match event {
                UdsWorkerEvent::Connected { settings, .. } => {
                    st.connected = true;
                    st.launcher.mark_running();
                    st.input.apply_settings(&settings);
                    st.charset = settings.charset;
                    should_notify = true;
                }
                UdsWorkerEvent::Disconnected => {
                    st.connected = false;
                    if st.input.composing() && st.input.special_mode() == SpecialInputMode::None {
                        let generation = st.input.generation();
                        let raw = st.input.raw_keys().to_string();
                        st.input.set_offline(generation, &raw);
                    }
                    st.candidate_seq = st.candidate_seq.wrapping_add(1);
                    self.candidate_cv.notify_all();
                    should_notify = true;
                }
                UdsWorkerEvent::Candidates {
                    session_id,
                    generation,
                    items,
                    punct_style,
                    ..
                } => {
                    let active_matches =
                        st.current_session_id.as_deref().unwrap_or("default") == session_id;
                    if active_matches && st.input.special_mode() == SpecialInputMode::None {
                        st.input.set_punct_style(punct_style);
                        let raw = st.input.raw_keys().to_string();
                        if st.input.apply_candidates(generation, &raw, &items) {
                            st.candidate_seq = st.candidate_seq.wrapping_add(1);
                            self.candidate_cv.notify_all();
                            should_notify = true;
                        }
                    }
                }
                UdsWorkerEvent::SettingsUpdated { settings, .. } => {
                    st.input.apply_settings(&settings);
                    st.charset = settings.charset;
                    should_notify = true;
                }
                UdsWorkerEvent::Error { .. } => {
                    st.candidate_seq = st.candidate_seq.wrapping_add(1);
                    self.candidate_cv.notify_all();
                    should_notify = true;
                }
                UdsWorkerEvent::Cancelled { .. }
                | UdsWorkerEvent::Committed { .. }
                | UdsWorkerEvent::PingOk
                | UdsWorkerEvent::Ack => {}
            }
        }
        // Always invoke C callback strictly outside the Mutex lock.
        if should_notify {
            self.notifier.notify();
        }
    }
}

pub struct LlmImeBridge {
    shared: Arc<SharedCore>,
    uds: Option<UdsClientHandle>,
}

impl LlmImeBridge {
    pub fn new(user_data: *mut c_void, on_state_changed: StateChangedCallback) -> Self {
        let config = LauncherConfig::from_env();
        Self::with_config(config, user_data, on_state_changed, true)
    }

    pub fn with_config(
        config: LauncherConfig,
        user_data: *mut c_void,
        on_state_changed: StateChangedCallback,
        spawn_worker: bool,
    ) -> Self {
        let socket_path = config.resolve_socket_path();
        let shared = Arc::new(SharedCore {
            state: Mutex::new(BridgeState::new(config)),
            candidate_cv: Condvar::new(),
            notifier: Notifier::new(user_data, on_state_changed),
        });

        let uds = if spawn_worker {
            let cb_shared = Arc::clone(&shared);
            Some(UdsClientHandle::spawn(socket_path, move |ev| {
                cb_shared.handle_worker_event(ev);
            }))
        } else {
            None
        };

        Self { shared, uds }
    }

    pub fn activate_session(&self, session_id: Option<&str>, current_modifier_flags: u64) {
        let sid = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_string();
        let should_hello;
        let mut prev_cancel: Option<(String, u64)> = None;
        {
            let mut st = lock_unpoison(&self.shared.state);
            let prev_sid = st.current_session_id.clone();
            let changed = prev_sid.as_deref() != Some(sid.as_str());
            if changed {
                if st.input.composing() {
                    st.input.cancel();
                    prev_cancel = Some((
                        prev_sid.unwrap_or_else(|| "default".to_string()),
                        st.input.generation(),
                    ));
                }
                st.current_session_id = Some(sid.clone());
            }
            st.shift_tracker.reset(current_modifier_flags);
            if !st.connected {
                let _ = st.launcher.on_activate_session();
            }
            should_hello =
                (st.connected || !st.launcher.state().is_missing_model()) && (changed || !st.connected);
        }
        if let Some(uds) = self.uds.as_ref() {
            if let Some((old_sid, old_gen)) = prev_cancel {
                uds.cancel_generation(old_sid, old_gen);
            }
            if should_hello {
                uds.hello(sid, true);
            }
        }
        self.shared.notifier.notify();
    }

    pub fn deactivate_session(&self, session_id: Option<&str>) {
        let mut cancel_cmd: Option<(String, u64)> = None;
        let mut notify = false;
        {
            let mut st = lock_unpoison(&self.shared.state);
            let matches = match (st.current_session_id.as_deref(), session_id) {
                (Some(cur), Some(req)) => {
                    let norm = req.trim();
                    let norm = if norm.is_empty() { "default" } else { norm };
                    cur == norm
                }
                (Some(_), None) => true,
                (None, _) => false,
            };
            if matches {
                let sid = st.current_session_id.take().unwrap_or_else(|| "default".to_string());
                if st.input.composing() {
                    let prev = st.input.raw_keys().to_string();
                    if !prev.is_empty() {
                        st.pending_commit.push_str(&prev);
                    }
                    st.input.cancel();
                    cancel_cmd = Some((sid, st.input.generation()));
                }
                notify = true;
            }
        }
        // Preserve the backend resident KV slot across focus switches; only cancel in-flight generation.
        if let (Some((sid, generation)), Some(uds)) = (cancel_cmd, self.uds.as_ref()) {
            uds.cancel_generation(sid, generation);
        }
        if notify {
            self.shared.notifier.notify();
        }
    }

    /// Explicitly resets the active window's backend context slot and clears local composition.
    pub fn reset_session(&self) {
        let (sid, cancel_gen) = {
            let mut st = lock_unpoison(&self.shared.state);
            let sid = st.session_id_or_default();
            let cancel_gen = if st.input.composing() {
                st.input.cancel();
                Some(st.input.generation())
            } else {
                None
            };
            st.pending_commit.clear();
            (sid, cancel_gen)
        };
        if let Some(uds) = &self.uds {
            if let Some(generation) = cancel_gen {
                uds.cancel_generation(sid.clone(), generation);
            }
            uds.reset_session(sid);
        }
        self.shared.notifier.notify();
    }

    pub fn handle_key(
        &self,
        key_code: u16,
        modifier_flags: u64,
        mouse_buttons: u64,
        chars: Option<&str>,
        is_flags_changed: bool,
    ) -> u8 {
        if is_flags_changed {
            let mut mask = ACT_NONE;
            {
                let mut st = lock_unpoison(&self.shared.state);
                let _ = st.launcher.poll_models_dir(Instant::now());
                if st
                    .shift_tracker
                    .on_flags_changed(key_code, modifier_flags, mouse_buttons)
                {
                    let next_ascii = !st.input.ascii_mode();
                    st.input.set_ascii_mode(next_ascii);
                    if next_ascii && st.input.composing() {
                        let raw = st.input.raw_keys().to_string();
                        if !raw.is_empty() {
                            st.pending_commit.push_str(&raw);
                            mask |= ACT_COMMIT;
                        }
                        st.input.cancel();
                        mask |= ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
                    }
                    mask |= ACT_HANDLED | ACT_MODE_CHANGED;
                }
            }
            if mask != ACT_NONE {
                self.shared.notifier.notify();
            }
            return mask;
        }

        // Unconditionally notify shift_tracker on EVERY keyDown before passthrough/mapping checks.
        let mapped_vk = map_macos_keycode(key_code);
        {
            let mut st = lock_unpoison(&self.shared.state);
            let _ = st.launcher.poll_models_dir(Instant::now());
            st.shift_tracker
                .on_key_down(mapped_vk.unwrap_or(VirtualKey(0)), modifier_flags);
        }

        if should_passthrough_shortcut(modifier_flags) {
            return ACT_NONE;
        }

        let modifiers = build_key_modifiers(modifier_flags, chars);
        let vk = match mapped_vk {
            Some(v) => v,
            None if modifiers.character.is_some() => VirtualKey(0),
            None => return ACT_NONE,
        };

        // If a selection key arrives while backend candidates are loading, wait briefly for fresh results.
        let should_wait = {
            let st = lock_unpoison(&self.shared.state);
            if st.input.composing()
                && st.input.loading()
                && st.input.special_mode() == SpecialInputMode::None
                && st.connected
            {
                let preview = st.input.preview_key(vk, &modifiers);
                matches!(
                    preview.action,
                    KeyAction::CommitCandidate
                        | KeyAction::CommitRaw
                        | KeyAction::CommitPunctuation
                )
            } else {
                false
            }
        };
        if should_wait {
            self.wait_for_candidates();
        }

        let mut mask = ACT_NONE;
        let mut query_cmd: Option<(String, u64, String)> = None;
        let mut cancel_cmd: Option<(String, u64)> = None;
        let mut commit_cmd: Option<(String, String)> = None;

        {
            let mut st = lock_unpoison(&self.shared.state);
            let _ = modifier_flags & MAC_MOD_SHIFT;
            let was_special = st.input.special_mode();
            let decision = st.input.preview_key(vk, &modifiers);
            if decision.action == KeyAction::Pass {
                return ACT_NONE;
            }

            st.input.apply(&decision);
            let sid = st.session_id_or_default();

            match decision.action {
                KeyAction::Pass => {}
                KeyAction::StartSpecial => {
                    refresh_local_special_candidates(&mut st.input);
                    mask = ACT_HANDLED | ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
                }
                KeyAction::Append => {
                    if st.input.special_mode() != SpecialInputMode::None {
                        refresh_local_special_candidates(&mut st.input);
                    } else {
                        if !st.connected && !st.launcher.state().is_missing_model() {
                            let _ = st.launcher.ensure_started();
                        }
                        if st.connected || !st.launcher.state().is_missing_model() {
                            query_cmd = Some((
                                sid,
                                st.input.generation(),
                                st.input.raw_keys().to_string(),
                            ));
                        }
                    }
                    mask = ACT_HANDLED | ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
                }
                KeyAction::Backspace => {
                    if st.input.composing() {
                        if st.input.special_mode() != SpecialInputMode::None {
                            refresh_local_special_candidates(&mut st.input);
                        } else {
                            if !st.connected && !st.launcher.state().is_missing_model() {
                                let _ = st.launcher.ensure_started();
                            }
                            if st.connected || !st.launcher.state().is_missing_model() {
                                query_cmd = Some((
                                    sid,
                                    st.input.generation(),
                                    st.input.raw_keys().to_string(),
                                ));
                            }
                        }
                    } else {
                        cancel_cmd = Some((sid, st.input.generation()));
                    }
                    mask = ACT_HANDLED | ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
                }
                KeyAction::CommitCandidate => {
                    if !decision.commit_text.is_empty() {
                        st.pending_commit.push_str(&decision.commit_text);
                    }
                    if !decision.learning_text.is_empty() && was_special == SpecialInputMode::None {
                        commit_cmd = Some((sid.clone(), decision.learning_text.clone()));
                    }
                    if st.input.composing() {
                        if st.input.special_mode() != SpecialInputMode::None {
                            refresh_local_special_candidates(&mut st.input);
                        } else {
                            if !st.connected && !st.launcher.state().is_missing_model() {
                                let _ = st.launcher.ensure_started();
                            }
                            if st.connected || !st.launcher.state().is_missing_model() {
                                query_cmd = Some((
                                    sid,
                                    st.input.generation(),
                                    st.input.raw_keys().to_string(),
                                ));
                            }
                        }
                    }
                    mask = ACT_HANDLED | ACT_COMMIT | ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
                }
                KeyAction::CommitRaw => {
                    if !decision.commit_text.is_empty() {
                        st.pending_commit.push_str(&decision.commit_text);
                    }
                    mask = ACT_HANDLED | ACT_COMMIT | ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
                }
                KeyAction::CommitPunctuation => {
                    if !decision.commit_text.is_empty() {
                        st.pending_commit.push_str(&decision.commit_text);
                    }
                    if !decision.learning_text.is_empty() && was_special == SpecialInputMode::None {
                        commit_cmd = Some((sid, decision.learning_text.clone()));
                    }
                    mask = ACT_HANDLED | ACT_COMMIT | ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
                }
                KeyAction::Cancel => {
                    cancel_cmd = Some((sid, st.input.generation()));
                    mask = ACT_HANDLED | ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
                }
                KeyAction::PagePrevious | KeyAction::PageNext => {
                    mask = ACT_HANDLED | ACT_UPDATE_CANDIDATES;
                }
            }
        }

        if let Some(uds) = &self.uds {
            if let Some((sid, generation)) = cancel_cmd {
                uds.cancel_generation(sid, generation);
            }
            if let Some((sid, text)) = commit_cmd {
                uds.commit(sid, text, true, true, true);
            }
            if let Some((sid, generation, raw_keys)) = query_cmd {
                uds.query_candidates(sid, generation, raw_keys, DEFAULT_CANDIDATE_LIMIT);
            }
        }

        if mask != ACT_NONE {
            self.shared.notifier.notify();
        }
        mask
    }

    fn wait_for_candidates(&self) {
        let mut input_copy = {
            let st = lock_unpoison(&self.shared.state);
            st.input.clone()
        };
        let state = &self.shared.state;
        let cv = &self.shared.candidate_cv;
        let _ = wait_for_candidate_refresh(
            &mut input_copy,
            |inp| {
                let st = lock_unpoison(state);
                if st.input.has_fresh_candidates() || !st.input.loading() || !st.input.composing() {
                    *inp = st.input.clone();
                }
            },
            || lock_unpoison(state).candidate_seq,
            |seq, timeout: Duration| {
                let guard = lock_unpoison(state);
                if guard.candidate_seq != seq {
                    return true;
                }
                let (guard2, _) = match cv.wait_timeout(guard, timeout) {
                    Ok(r) => r,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard2.candidate_seq != seq
            },
            CANDIDATE_REFRESH_WAIT,
        );
    }

    /// Commits a candidate by its 0-based index on the **current visible page**.
    pub fn commit_candidate(&self, page_item_index: usize) -> u8 {
        let mut query_cmd: Option<(String, u64, String)> = None;
        let mut commit_cmd: Option<(String, String)> = None;

        let mask = {
            let mut st = lock_unpoison(&self.shared.state);
            let global_idx = st.input.page_start().saturating_add(page_item_index);
            let was_special = st.input.special_mode();
            let decision = st.input.preview_candidate(global_idx);
            if decision.action != KeyAction::CommitCandidate {
                return ACT_NONE;
            }
            st.input.apply(&decision);
            if !decision.commit_text.is_empty() {
                st.pending_commit.push_str(&decision.commit_text);
            }
            let sid = st.session_id_or_default();
            if !decision.learning_text.is_empty() && was_special == SpecialInputMode::None {
                commit_cmd = Some((sid.clone(), decision.learning_text.clone()));
            }
            if st.input.composing() {
                if st.input.special_mode() != SpecialInputMode::None {
                    refresh_local_special_candidates(&mut st.input);
                } else {
                    if !st.connected && !st.launcher.state().is_missing_model() {
                        let _ = st.launcher.ensure_started();
                    }
                    if st.connected || !st.launcher.state().is_missing_model() {
                        query_cmd = Some((
                            sid,
                            st.input.generation(),
                            st.input.raw_keys().to_string(),
                        ));
                    }
                }
            }
            ACT_HANDLED | ACT_COMMIT | ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES
        };

        if let Some(uds) = &self.uds {
            if let Some((sid, text)) = commit_cmd {
                uds.commit(sid, text, true, true, true);
            }
            if let Some((sid, generation, raw_keys)) = query_cmd {
                uds.query_candidates(sid, generation, raw_keys, DEFAULT_CANDIDATE_LIMIT);
            }
        }

        if mask != ACT_NONE {
            self.shared.notifier.notify();
        }
        mask
    }

    pub fn turn_page(&self, delta: i32) -> u8 {
        let changed = {
            let mut st = lock_unpoison(&self.shared.state);
            if !st.input.has_fresh_candidates() || delta == 0 {
                return ACT_NONE;
            }
            let action = if delta > 0 {
                KeyAction::PageNext
            } else {
                KeyAction::PagePrevious
            };
            let steps = delta.unsigned_abs().min(32);
            let before = st.input.page_start();
            for _ in 0..steps {
                let decision = llm_ime_fe_core::KeyDecision {
                    action,
                    ..llm_ime_fe_core::KeyDecision::default()
                };
                st.input.apply(&decision);
            }
            st.input.page_start() != before
        };
        if changed {
            self.shared.notifier.notify();
            ACT_HANDLED | ACT_UPDATE_CANDIDATES
        } else {
            ACT_NONE
        }
    }

    pub fn take_commit_text(&self) -> Option<String> {
        let mut st = lock_unpoison(&self.shared.state);
        if st.pending_commit.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut st.pending_commit))
        }
    }

    pub fn flush_composition(&self) -> Option<String> {
        let mut drained = String::new();
        let mut cancel_sid = None;
        {
            let mut st = lock_unpoison(&self.shared.state);
            if !st.pending_commit.is_empty() {
                drained.push_str(&std::mem::take(&mut st.pending_commit));
            }
            if st.input.composing() {
                let raw = st.input.raw_keys().to_string();
                if !raw.is_empty() {
                    drained.push_str(&raw);
                }
                st.input.cancel();
                cancel_sid = Some((st.session_id_or_default(), st.input.generation()));
            }
        }
        if let (Some((sid, generation)), Some(uds)) = (cancel_sid, self.uds.as_ref()) {
            uds.cancel_generation(sid, generation);
        }
        self.shared.notifier.notify();
        if drained.is_empty() {
            None
        } else {
            Some(drained)
        }
    }

    pub fn toggle_mode(&self) -> u8 {
        let mut mask = ACT_HANDLED | ACT_MODE_CHANGED;
        {
            let mut st = lock_unpoison(&self.shared.state);
            let next_ascii = !st.input.ascii_mode();
            st.input.set_ascii_mode(next_ascii);
            if next_ascii && st.input.composing() {
                let raw = st.input.raw_keys().to_string();
                if !raw.is_empty() {
                    st.pending_commit.push_str(&raw);
                    mask |= ACT_COMMIT;
                }
                st.input.cancel();
                mask |= ACT_UPDATE_PREEDIT | ACT_UPDATE_CANDIDATES;
            }
        }
        self.shared.notifier.notify();
        mask
    }

    pub fn toggle_punct(&self) -> u8 {
        let next = {
            let mut st = lock_unpoison(&self.shared.state);
            let next = match st.input.punct_style() {
                PunctStyle::Full => PunctStyle::Half,
                PunctStyle::Half => PunctStyle::Full,
                PunctStyle::Auto => PunctStyle::Full,
            };
            st.input.set_punct_style(next);
            next
        };
        if let Some(uds) = &self.uds {
            uds.patch_settings(FrontendSettingsPatch {
                punct_style: Some(next),
                ..FrontendSettingsPatch::default()
            });
        }
        self.shared.notifier.notify();
        ACT_HANDLED | ACT_MODE_CHANGED
    }

    pub fn set_punct_style(&self, style: u8) {
        let next = punct_style_from_u8(style);
        {
            let mut st = lock_unpoison(&self.shared.state);
            st.input.set_punct_style(next);
        }
        if let Some(uds) = &self.uds {
            uds.patch_settings(FrontendSettingsPatch {
                punct_style: Some(next),
                ..FrontendSettingsPatch::default()
            });
        }
        self.shared.notifier.notify();
    }

    pub fn set_charset(&self, mode: u8) {
        let next = charset_from_u8(mode);
        {
            let mut st = lock_unpoison(&self.shared.state);
            st.charset = next;
        }
        if let Some(uds) = &self.uds {
            uds.patch_settings(FrontendSettingsPatch {
                charset: Some(next),
                ..FrontendSettingsPatch::default()
            });
        }
        self.shared.notifier.notify();
    }

    pub fn toggle_layout(&self) {
        {
            let mut st = lock_unpoison(&self.shared.state);
            st.vertical_layout = !st.vertical_layout;
        }
        self.shared.notifier.notify();
    }

    pub fn get_state_json(&self) -> String {
        let st = lock_unpoison(&self.shared.state);
        let page_start = st.input.page_start();
        let page_size = st.input.page_size();
        let all = st.input.candidates();
        let page_end = (page_start + page_size).min(all.len());
        let visible_slice = if page_start < all.len() {
            &all[page_start..page_end]
        } else {
            &[]
        };
        let candidates = visible_slice
            .iter()
            .map(|c| CandidateJson {
                word: c.word.clone(),
                consumed_keys: c.consumed_keys,
                local: c.local,
                informational: c.informational,
            })
            .collect();
        let payload = StateJson {
            preedit: st.input.raw_keys().to_string(),
            composing: st.input.composing(),
            loading: st.input.loading(),
            offline: st.input.offline(),
            connected: st.connected,
            ascii_mode: st.input.ascii_mode(),
            punct_style: punct_style_to_u8(st.input.punct_style()),
            charset: charset_to_u8(st.charset),
            vertical_layout: st.vertical_layout,
            special_mode: special_mode_to_u8(st.input.special_mode()),
            page_size,
            page_start,
            page_count: st.input.page_count(),
            selected_index: st.input.selected_index(),
            total_candidates: all.len(),
            candidates,
            launcher_state: launcher_state_name(st.launcher.state()).to_string(),
            status_text: st.launcher.state().status_text().to_string(),
            missing_model: st.launcher.state().is_missing_model(),
            session_id: st.current_session_id.clone().unwrap_or_default(),
        };
        serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn compute_layout_json(
        &self,
        vertical: bool,
        status_width: f32,
        page_indicator_width: f32,
        item_text_widths: &[f32],
        max_width: f32,
    ) -> String {
        let measures: Vec<CandidateMeasure> = item_text_widths
            .iter()
            .enumerate()
            .map(|(i, &w)| CandidateMeasure {
                candidate_index: i,
                text_width: w,
            })
            .collect();
        let mode = if vertical {
            CandidateLayoutMode::Vertical
        } else {
            CandidateLayoutMode::Horizontal
        };

        let layout = {
            let mut st = lock_unpoison(&self.shared.state);
            let show_nav = st.input.page_count() > 1 || page_indicator_width > 0.0;
            let computed = build_candidate_layout(
                status_width,
                &measures,
                DEFAULT_FONT_SIZE,
                show_nav,
                mode,
                max_width,
                page_indicator_width,
            );
            st.last_layout = computed.clone();
            computed
        };

        let json = LayoutJson {
            width: layout.width,
            height: layout.height,
            footer_height: layout.footer_height,
            previous_page_button: RectJson {
                left: layout.previous_page_button.left,
                top: layout.previous_page_button.top,
                right: layout.previous_page_button.right,
                bottom: layout.previous_page_button.bottom,
            },
            next_page_button: RectJson {
                left: layout.next_page_button.left,
                top: layout.next_page_button.top,
                right: layout.next_page_button.right,
                bottom: layout.next_page_button.bottom,
            },
            page_indicator: RectJson {
                left: layout.page_indicator.left,
                top: layout.page_indicator.top,
                right: layout.page_indicator.right,
                bottom: layout.page_indicator.bottom,
            },
            items: layout
                .items
                .into_iter()
                .map(|it| LayoutItemJson {
                    candidate_index: it.candidate_index,
                    bounds: RectJson {
                        left: it.bounds.left,
                        top: it.bounds.top,
                        right: it.bounds.right,
                        bottom: it.bounds.bottom,
                    },
                })
                .collect(),
        };
        serde_json::to_string(&json).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn hit_test(&self, x: f32, y: f32) -> i32 {
        let st = lock_unpoison(&self.shared.state);
        if let Some(idx) = hit_test_candidate(&st.last_layout, x, y) {
            return idx as i32;
        }
        if let Some(is_next) = hit_test_page_navigation(&st.last_layout, x, y) {
            return if is_next {
                HIT_NEXT_PAGE
            } else {
                HIT_PREV_PAGE
            };
        }
        HIT_MISS
    }

    pub fn get_admin_url(&self) -> Option<String> {
        let st = lock_unpoison(&self.shared.state);
        st.launcher.admin_url()
    }

    pub fn get_models_dir(&self) -> String {
        let st = lock_unpoison(&self.shared.state);
        st.launcher.models_dir().to_string_lossy().into_owned()
    }

    pub fn restart_backend(&self) {
        {
            let mut st = lock_unpoison(&self.shared.state);
            let _ = st.launcher.restart_or_spawn();
        }
        self.shared.notifier.notify();
    }

    /// Test helper: injects candidates directly into the state machine at its current generation.
    pub fn inject_test_candidates(&self, raw_keys: &str, candidates: &[Candidate]) {
        let mut st = lock_unpoison(&self.shared.state);
        st.input.cancel();
        for ch in raw_keys.chars() {
            let vk = VirtualKey(ch.to_ascii_uppercase() as u16);
            let mods = build_key_modifiers(0, Some(&ch.to_string()));
            let d = st.input.preview_key(vk, &mods);
            st.input.apply(&d);
        }
        let generation = st.input.generation();
        st.input.apply_candidates(generation, raw_keys, candidates);
        st.candidate_seq = st.candidate_seq.wrapping_add(1);
        self.shared.candidate_cv.notify_all();
    }

    /// Test helper: overrides `connected` state (and marks launcher `Running` when `true`).
    pub fn set_connected_for_test(&self, connected: bool) {
        let mut st = lock_unpoison(&self.shared.state);
        st.connected = connected;
        if connected {
            st.launcher.mark_running();
        }
    }
}

impl Drop for LlmImeBridge {
    fn drop(&mut self) {
        self.shared.notifier.disable();
        if let Some(mut uds) = self.uds.take() {
            uds.shutdown();
        }
    }
}
