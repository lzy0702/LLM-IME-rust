#![allow(clippy::collapsible_if)]

pub mod compartments;
pub mod functions;
pub mod key_sink;
pub mod lifecycle;
pub mod msg_window;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};

use llm_ime_fe_core::{
    BackendUiState, CandidateLayoutMode, CandidateWindowContent, CandidateWindowItem,
    CandidateWindowStatus, FrontendSettings, InputStateMachine, KeyAction, KeyDecision,
    KeyModifiers, LanguageBarState, MAX_CANDIDATES, RectI, SpecialInputMode, VK_RETURN,
    query_advanced_special_candidates, should_preserve_candidate_window,
};
use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::TextServices::{
    ITfCompartmentEventSink, ITfCompositionSink, ITfContext, ITfDisplayAttributeProvider,
    ITfDocumentMgr, ITfFnConfigure, ITfFnGetPreferredTouchKeyboardLayout, ITfFunctionProvider,
    ITfKeyEventSink, ITfLangBarItemButton, ITfLangBarItemSink, ITfSource,
    ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl, ITfTextInputProcessor_Impl,
    ITfTextLayoutSink, ITfThreadFocusSink, ITfThreadMgr, ITfThreadMgrEventSink, ITfUIElement,
    ITfUIElementMgr, TF_LBI_ICON, TF_LBI_STATUS, TF_LBI_TEXT, TF_LBI_TOOLTIP,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;
use windows_core::{BOOL, ComObject, Error, IUnknown, IUnknownImpl, InRef, Interface, Result, implement};

use crate::com_try;
use crate::dll_state::ModuleRefGuard;
use crate::ipc::{BackendWorker, WorkerEvent};
use crate::sta_cell::StaCell;
use crate::system::diagnostics::remove_crash_dump_handler;
use crate::system::runtime_paths::{default_session_pipe_path, normalize_pipe_name};
use crate::tsf::composition::{
    CompositionController, CompositionOpResult, CompositionWriteState, same_com_object,
};
use crate::ui::CandidateWindow;
use crate::ui::caret_position::resolve_caret_rect_with_composition;
use crate::ui::uiless_element::CandidateUiElement;

/// Async layout-reposition message posted from `ITfTextLayoutSink::OnLayoutChange`
/// and handled on the STA message window.
pub const WM_CANDIDATE_LAYOUT: u32 = WM_APP + 42;

pub(crate) const TF_INVALID_COOKIE: u32 = u32::MAX;

/// Derives a deterministic per-focus backend session identifier from the current
/// process ID and the canonical COM `IUnknown` identity of `doc_mgr`
/// (`"tsf-{pid}-{addr:x}"`, or `"tsf-{pid}"` when no `ITfDocumentMgr` is active).
pub fn derive_focus_session_id(doc_mgr: Option<&ITfDocumentMgr>) -> String {
    let pid = unsafe { GetCurrentProcessId() };
    if let Some(dm) = doc_mgr {
        let addr = dm
            .cast::<IUnknown>()
            .map(|u| u.as_raw() as usize)
            .unwrap_or_else(|_| dm.as_raw() as usize);
        if addr != 0 {
            return format!("tsf-{pid}-{addr:x}");
        }
    }
    format!("tsf-{pid}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSelect {
    pub generation: u64,
    pub vk: u32,
    pub lparam: isize,
    pub modifiers: KeyModifiers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviewCacheEntry {
    pub vk: u32,
    pub lparam: isize,
    pub generation: u64,
    pub decision: KeyDecision,
}

#[derive(Default)]
pub(crate) struct UiState {
    pub langbar_state: LanguageBarState,
    pub settings: FrontendSettings,
    pub pending_select: Option<PendingSelect>,
    pub last_preview: Option<PreviewCacheEntry>,
    pub pending_layout_update: bool,
    pub candidate_hwnd: Option<HWND>,
    pub last_caret_rect: Option<RectI>,
}

#[derive(Default)]
pub(crate) struct TsfHandles {
    pub thread_mgr: Option<ITfThreadMgr>,
    pub focused_context: Option<ITfContext>,
    pub candidate_context: Option<ITfContext>,
    pub text_layout_context: Option<ITfContext>,
    pub msg_hwnd: Option<HWND>,
    pub langbar_item_sink: Option<ITfLangBarItemSink>,
    pub ui_element_mgr: Option<ITfUIElementMgr>,
    pub candidate_ui_element: Option<ComObject<CandidateUiElement>>,
    pub active_session_id: String,
}

/// 14-interface TSF Text Service implementing `ITfTextInputProcessorEx` with
/// STA apartment affinity (`Agile = false`) and strict micro-borrow discipline.
///
/// Field declaration order invariants:
/// 1. `ITfFnConfigure` MUST appear before `ITfFnGetPreferredTouchKeyboardLayout`
///    in `#[implement(...)]` so `QueryInterface(IID_ITfFunction)` resolves to
///    `ITfFnConfigure`.
/// 2. `worker` MUST be declared before `_module_ref: ModuleRefGuard` so dropping
///    the final COM reference joins the background IPC thread before the DLL
///    module reference count can reach zero.
#[implement(
    ITfTextInputProcessorEx,
    ITfThreadMgrEventSink,
    ITfThreadFocusSink,
    ITfKeyEventSink,
    ITfTextLayoutSink,
    ITfCompositionSink,
    ITfCompartmentEventSink,
    ITfDisplayAttributeProvider,
    ITfFunctionProvider,
    ITfFnConfigure,
    ITfFnGetPreferredTouchKeyboardLayout,
    ITfLangBarItemButton,
    ITfSource,
    ITfLangBarItemSink,
    Agile = false
)]
pub struct TextService {
    pub(crate) pipe_path: String,

    // Orthogonal scalar cells (never hold RefCell borrows across external calls).
    pub(crate) active: StaCell<Cell<bool>>,
    pub(crate) client_id: StaCell<Cell<u32>>,
    pub(crate) activate_flags: StaCell<Cell<u32>>,
    pub(crate) thread_mgr_cookie: StaCell<Cell<u32>>,
    pub(crate) thread_focus_cookie: StaCell<Cell<u32>>,
    pub(crate) open_close_cookie: StaCell<Cell<u32>>,
    pub(crate) disabled_cookie: StaCell<Cell<u32>>,
    pub(crate) conversion_cookie: StaCell<Cell<u32>>,
    pub(crate) text_layout_cookie: StaCell<Cell<u32>>,
    pub(crate) langbar_sink_cookie: StaCell<Cell<u32>>,
    pub(crate) display_attribute_atom: StaCell<Cell<u32>>,
    pub(crate) original_conversion_mode: StaCell<Cell<i32>>,
    pub(crate) has_original_conversion_mode: StaCell<Cell<bool>>,
    pub(crate) keyboard_disabled: StaCell<Cell<bool>>,
    pub(crate) shift_combo_used: StaCell<Cell<bool>>,
    pub(crate) langbar_status: StaCell<Cell<u32>>,
    pub(crate) function_provider_advised: StaCell<Cell<bool>>,
    pub(crate) uiless_active: StaCell<Cell<bool>>,
    pub(crate) candidate_ui_element_id: StaCell<Cell<u32>>,

    // Weak-style STA bridge for CandidateWindow & CandidateUiElement callbacks
    // (zero strong COM cycle; cleared to null on Deactivate and Drop).
    pub(crate) callback_bridge: Arc<StaCell<Cell<*const TextService_Impl>>>,
    pub(crate) candidate_window: StaCell<Rc<CandidateWindow>>,

    // Orthogonal RefCells for micro-borrow discipline.
    pub(crate) input: StaCell<RefCell<InputStateMachine>>,
    pub(crate) composition: StaCell<RefCell<CompositionController>>,
    pub(crate) ui: StaCell<RefCell<UiState>>,
    pub(crate) tsf: StaCell<RefCell<TsfHandles>>,

    // Cross-thread safe cleanup trackers for Drop without prior Deactivate().
    pub(crate) msg_hwnd_raw: AtomicIsize,
    pub(crate) crash_handler_installed: AtomicBool,

    // `worker` MUST be declared before `_module_ref` and outside `StaCell` so its
    // `Drop` ALWAYS joins the worker thread even if final `Release()` runs on a
    // non-owner thread without prior `Deactivate()`, before `G_MODULE_REFS` drops to zero.
    pub(crate) worker: Mutex<Option<BackendWorker>>,
    _module_ref: ModuleRefGuard,
}

impl TextService {
    pub fn new() -> Self {
        Self::with_pipe_path(default_session_pipe_path())
    }

    pub fn with_pipe_path(pipe_path: impl Into<String>) -> Self {
        let pipe_path = normalize_pipe_name(&pipe_path.into());
        let vertical_env = std::env::var("LLM_IME_CANDIDATE_LAYOUT")
            .ok()
            .is_some_and(|v| v == "vertical");
        let cand_win = CandidateWindow::new();
        if vertical_env {
            cand_win.set_layout_mode(CandidateLayoutMode::Vertical);
        }
        let mut ui = UiState::default();
        ui.langbar_state.vertical = vertical_env;

        Self {
            pipe_path,
            active: StaCell::new(Cell::new(false)),
            client_id: StaCell::new(Cell::new(0)),
            activate_flags: StaCell::new(Cell::new(0)),
            thread_mgr_cookie: StaCell::new(Cell::new(TF_INVALID_COOKIE)),
            thread_focus_cookie: StaCell::new(Cell::new(TF_INVALID_COOKIE)),
            open_close_cookie: StaCell::new(Cell::new(TF_INVALID_COOKIE)),
            disabled_cookie: StaCell::new(Cell::new(TF_INVALID_COOKIE)),
            conversion_cookie: StaCell::new(Cell::new(TF_INVALID_COOKIE)),
            text_layout_cookie: StaCell::new(Cell::new(TF_INVALID_COOKIE)),
            langbar_sink_cookie: StaCell::new(Cell::new(TF_INVALID_COOKIE)),
            display_attribute_atom: StaCell::new(Cell::new(0)),
            original_conversion_mode: StaCell::new(Cell::new(0)),
            has_original_conversion_mode: StaCell::new(Cell::new(false)),
            keyboard_disabled: StaCell::new(Cell::new(false)),
            shift_combo_used: StaCell::new(Cell::new(false)),
            langbar_status: StaCell::new(Cell::new(0)),
            function_provider_advised: StaCell::new(Cell::new(false)),
            uiless_active: StaCell::new(Cell::new(false)),
            candidate_ui_element_id: StaCell::new(Cell::new(0)),
            callback_bridge: Arc::new(StaCell::new(Cell::new(std::ptr::null()))),
            candidate_window: StaCell::new(Rc::new(cand_win)),
            input: StaCell::new(RefCell::new(InputStateMachine::new())),
            composition: StaCell::new(RefCell::new(CompositionController::new(None))),
            ui: StaCell::new(RefCell::new(ui)),
            tsf: StaCell::new(RefCell::new(TsfHandles::default())),
            msg_hwnd_raw: AtomicIsize::new(0),
            crash_handler_installed: AtomicBool::new(false),
            worker: Mutex::new(None),
            _module_ref: ModuleRefGuard::new(),
        }
    }

    pub fn pipe_path(&self) -> &str {
        &self.pipe_path
    }

    pub fn active_session_id(&self) -> Option<String> {
        self.tsf.get().ok().and_then(|cell| {
            let tsf = cell.borrow();
            if tsf.active_session_id.is_empty() {
                None
            } else {
                Some(tsf.active_session_id.clone())
            }
        })
    }

    pub(crate) fn sync_focus_session(&self, doc_mgr: Option<&ITfDocumentMgr>) {
        let next_sid = derive_focus_session_id(doc_mgr);
        let changed = match self.tsf.get() {
            Ok(tsf_cell) => {
                let mut tsf = tsf_cell.borrow_mut();
                if tsf.active_session_id == next_sid {
                    false
                } else {
                    tsf.active_session_id = next_sid.clone();
                    true
                }
            }
            Err(_) => return,
        };
        if changed {
            let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = guard.as_ref() {
                w.switch_session(next_sid, true);
            }
        }
    }

    pub fn current_generation(&self) -> u64 {
        self.input
            .get()
            .map(|c| c.borrow().generation())
            .unwrap_or(0)
    }

    pub fn input_for_test_append(&self, ch: char) {
        if let Ok(cell) = self.input.get() {
            let mut input = cell.borrow_mut();
            let decision = KeyDecision::append(ch);
            input.apply(&decision);
        }
    }

    pub fn set_pending_select_for_test(&self, pending: PendingSelect) {
        if let Ok(cell) = self.ui.get() {
            cell.borrow_mut().pending_select = Some(pending);
        }
    }

    pub fn pending_select_for_test(&self) -> Option<PendingSelect> {
        self.ui
            .get()
            .ok()
            .and_then(|c| c.borrow().pending_select.clone())
    }

    pub fn last_caret_rect_for_test(&self) -> Option<RectI> {
        self.ui.get().ok().and_then(|c| c.borrow().last_caret_rect)
    }

    pub(crate) fn clear_last_caret_rect(&self) {
        if let Ok(ui_cell) = self.ui.get() {
            ui_cell.borrow_mut().last_caret_rect = None;
        }
    }

    pub(crate) fn ensure_layout_sink_for_context(&self, ctx: &ITfContext) {
        if !self.active.get().map(|c| c.get()).unwrap_or(false) {
            return;
        }
        let cur_layout_ctx = match (self.tsf.get(), self.text_layout_cookie.get()) {
            (Ok(tsf_cell), Ok(cookie_cell)) if cookie_cell.get() != TF_INVALID_COOKIE => {
                tsf_cell.borrow().text_layout_context.clone()
            }
            _ => None,
        };
        if cur_layout_ctx
            .as_ref()
            .is_some_and(|cur| same_com_object(cur, ctx))
        {
            return;
        }
        let _ = lifecycle::invoke_with_bridge(&self.callback_bridge, |svc| {
            lifecycle::update_text_layout_sink(svc, Some(ctx));
        });
    }

    pub fn apply_worker_event_for_test(
        &self,
        context: &ITfContext,
        client_id: u32,
        event: WorkerEvent,
    ) {
        self.apply_single_worker_event(Some(context), client_id, event);
    }

    pub(crate) fn apply_event_to_input(input: &mut InputStateMachine, event: &WorkerEvent) {
        match event {
            WorkerEvent::CandidatesReady {
                generation,
                keys,
                candidates,
                punct_style,
                ..
            } => {
                let mut merged = candidates.clone();
                if input.special_mode() != SpecialInputMode::None && merged.is_empty() {
                    let query = if keys.len() > 1 { &keys[1..] } else { "" };
                    let special = query_advanced_special_candidates(
                        input.special_mode(),
                        query,
                        keys.len(),
                    );
                    if !special.is_empty() {
                        merged = special;
                    }
                }
                if input.apply_candidates(*generation, keys, &merged) {
                    input.set_punct_style(*punct_style);
                }
            }
            WorkerEvent::Offline { generation, keys } => {
                let _ = input.set_offline(*generation, keys);
            }
            WorkerEvent::SettingsUpdated(settings) => {
                input.apply_settings(settings);
            }
            WorkerEvent::SessionReady | WorkerEvent::Committed => {}
        }
    }

    pub(crate) fn apply_single_worker_event(
        &self,
        context: Option<&ITfContext>,
        client_id: u32,
        event: WorkerEvent,
    ) {
        let mut replay_pending: Option<PendingSelect> = None;
        let mut notify_langbar = false;
        let mut refresh_cand_ui = false;
        let mut updated_font_size: Option<f32> = None;

        match &event {
            WorkerEvent::CandidatesReady {
                generation,
                punct_style,
                ..
            } => {
                if let Ok(cell) = self.input.get() {
                    let mut input = cell.borrow_mut();
                    let before_gen = input.generation();
                    Self::apply_event_to_input(&mut input, &event);
                    refresh_cand_ui = input.generation() != before_gen;
                }
                if let Ok(ui_cell) = self.ui.get() {
                    let mut ui = ui_cell.borrow_mut();
                    if ui.langbar_state.backend != BackendUiState::Online {
                        ui.langbar_state.backend = BackendUiState::Online;
                        notify_langbar = true;
                    }
                    if ui.langbar_state.punct_style != *punct_style {
                        ui.langbar_state.punct_style = *punct_style;
                        notify_langbar = true;
                    }
                    if ui
                        .pending_select
                        .as_ref()
                        .is_some_and(|p| p.generation == *generation)
                    {
                        replay_pending = ui.pending_select.take();
                    }
                }
            }
            WorkerEvent::Offline { generation, .. } => {
                if let Ok(cell) = self.input.get() {
                    let mut input = cell.borrow_mut();
                    Self::apply_event_to_input(&mut input, &event);
                    refresh_cand_ui = input.offline();
                }
                if let Ok(ui_cell) = self.ui.get() {
                    let mut ui = ui_cell.borrow_mut();
                    if ui.langbar_state.backend != BackendUiState::Offline {
                        ui.langbar_state.backend = BackendUiState::Offline;
                        notify_langbar = true;
                    }
                    if ui
                        .pending_select
                        .as_ref()
                        .is_some_and(|p| p.generation == *generation)
                    {
                        ui.pending_select = None;
                    }
                }
            }
            WorkerEvent::SettingsUpdated(settings) => {
                // Intentionally does NOT touch `ui.pending_select`.
                if let Ok(cell) = self.input.get() {
                    cell.borrow_mut().apply_settings(settings);
                }
                if let Ok(ui_cell) = self.ui.get() {
                    let mut ui = ui_cell.borrow_mut();
                    ui.settings = settings.clone();
                    ui.langbar_state.punct_style = settings.punct_style;
                    ui.langbar_state.charset = settings.charset;
                    if ui.langbar_state.backend != BackendUiState::Online {
                        ui.langbar_state.backend = BackendUiState::Online;
                    }
                    notify_langbar = true;
                }
                updated_font_size = Some(f32::from(settings.font_size));
                refresh_cand_ui = self
                    .input
                    .get()
                    .map(|c| c.borrow().composing())
                    .unwrap_or(false);
            }
            WorkerEvent::SessionReady | WorkerEvent::Committed => {
                if let Ok(ui_cell) = self.ui.get() {
                    let mut ui = ui_cell.borrow_mut();
                    if ui.langbar_state.backend != BackendUiState::Online {
                        ui.langbar_state.backend = BackendUiState::Online;
                        notify_langbar = true;
                    }
                }
            }
        }

        if let Some(font_size) = updated_font_size {
            if let Ok(cw) = self.candidate_window.get() {
                cw.set_font_size(font_size);
            }
        }

        if refresh_cand_ui {
            if let Some(ctx) = context {
                self.set_candidate_context(Some(ctx));
            }
            self.update_candidate_ui(context.is_none());
        }

        if notify_langbar {
            self.notify_langbar_sink();
        }

        if let Some(pending) = replay_pending {
            let target_ctx = context
                .cloned()
                .or_else(|| self.current_input_context());
            if let Some(ctx) = target_ctx.as_ref() {
                self.replay_pending_select(ctx, client_id, pending);
            }
        }
    }

    pub(crate) fn drain_worker_events(&self) {
        let events = {
            let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(w) => w.drain_events(),
                None => return,
            }
        };
        if events.is_empty() {
            return;
        }
        let ctx = self.current_input_context();
        let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
        for ev in events {
            self.apply_single_worker_event(ctx.as_ref(), cid, ev);
        }
    }

    pub(crate) fn replay_pending_select(
        &self,
        context: &ITfContext,
        client_id: u32,
        pending: PendingSelect,
    ) {
        let decision = {
            let Ok(input_cell) = self.input.get() else {
                return;
            };
            let input = input_cell.borrow();
            if !input.composing() || input.offline() || input.loading() {
                return;
            }
            let key = key_sink::vk_to_virtual_key(pending.vk);
            input.preview_key(key, &pending.modifiers)
        };

        if decision.eaten() {
            let _ = self.execute_decision(context, client_id, &decision);
        }
    }

    pub(crate) fn execute_decision(
        &self,
        context: &ITfContext,
        client_id: u32,
        decision: &KeyDecision,
    ) -> Result<bool> {
        if decision.action == KeyAction::Pass {
            return Ok(false);
        }

        // Invalidate single-step preview cache after consuming a decision.
        if let Ok(ui_cell) = self.ui.get() {
            ui_cell.borrow_mut().last_preview = None;
        }

        // Snapshot CompositionController clone & display attribute atom without holding RefCell borrows across COM.
        let controller = self.composition.get()?.borrow().clone();
        let attr_atom = self.display_attribute_atom.get()?.get();

        match decision.action {
            KeyAction::Pass => Ok(false),
            KeyAction::StartSpecial | KeyAction::Append | KeyAction::Backspace => {
                let (raw_keys, generation, special_mode) = {
                    let mut input = self.input.get()?.borrow_mut();
                    input.apply(decision);
                    (
                        input.raw_keys().to_string(),
                        input.generation(),
                        input.special_mode(),
                    )
                };

                if raw_keys.is_empty() {
                    let _ = controller.cancel(client_id);
                    self.update_candidate_ui(false);
                    return Ok(true);
                }

                let hr = controller.start_or_update(context, client_id, &raw_keys, attr_atom);
                if hr.is_err() {
                    return Err(Error::from_hresult(hr));
                }

                self.set_candidate_context(Some(context));

                if special_mode != SpecialInputMode::None {
                    // Synchronous local U/V candidate computation on STA — never query backend.
                    let query = if raw_keys.len() > 1 {
                        &raw_keys[1..]
                    } else {
                        ""
                    };
                    let cands =
                        query_advanced_special_candidates(special_mode, query, raw_keys.len());
                    if let Ok(input_cell) = self.input.get() {
                        input_cell
                            .borrow_mut()
                            .apply_candidates(generation, &raw_keys, &cands);
                    }
                } else {
                    let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(w) = guard.as_ref() {
                        w.request_candidates(generation, raw_keys, MAX_CANDIDATES as u16);
                    }
                }

                self.update_candidate_ui(false);
                Ok(true)
            }
            KeyAction::CommitCandidate | KeyAction::CommitRaw | KeyAction::CommitPunctuation => {
                let (previous_input, special_input, partial, remaining_raw, next_gen) = {
                    let mut input = self.input.get()?.borrow_mut();
                    let prev = input.clone();
                    let special = input.special_mode() != SpecialInputMode::None;
                    let prev_len = input.raw_keys().len();
                    let is_partial = decision.action == KeyAction::CommitCandidate
                        && decision.consumed_keys > 0
                        && decision.consumed_keys < prev_len;
                    input.apply(decision);
                    let rem = input.raw_keys().to_string();
                    let gen_id = input.generation();
                    (prev, special, is_partial, rem, gen_id)
                };

                if let Ok(ui_cell) = self.ui.get() {
                    ui_cell.borrow_mut().pending_select = None;
                }

                if partial {
                    let mut op_res = CompositionOpResult::default();
                    let hr = controller.commit_partial(
                        context,
                        client_id,
                        &decision.commit_text,
                        &remaining_raw,
                        attr_atom,
                        Some(&mut op_res),
                    );
                    if hr.is_err() {
                        if op_res.state == CompositionWriteState::NotWritten {
                            *self.input.get()?.borrow_mut() = previous_input;
                        }
                        self.update_candidate_ui(false);
                        return Err(Error::from_hresult(hr));
                    }

                    self.set_candidate_context(Some(context));
                    {
                        let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(w) = guard.as_ref() {
                            if !special_input && !decision.learning_text.is_empty() {
                                w.commit(&decision.learning_text, false, true, true);
                            }
                            w.request_candidates(next_gen, remaining_raw, MAX_CANDIDATES as u16);
                        }
                    }
                    self.update_candidate_ui(false);
                    return Ok(true);
                }

                let mut op_res = CompositionOpResult::default();
                let hr = if !decision.commit_text.is_empty() {
                    controller.commit(context, client_id, &decision.commit_text, Some(&mut op_res))
                } else {
                    windows::Win32::Foundation::S_OK
                };
                if hr.is_err() {
                    if op_res.state == CompositionWriteState::NotWritten {
                        *self.input.get()?.borrow_mut() = previous_input;
                    }
                    self.update_candidate_ui(false);
                    return Err(Error::from_hresult(hr));
                }

                self.update_candidate_ui(false);
                if !special_input && !decision.learning_text.is_empty() {
                    let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(w) = guard.as_ref() {
                        w.commit(&decision.learning_text, true, true, true);
                    }
                }
                Ok(true)
            }
            KeyAction::Cancel => {
                self.input.get()?.borrow_mut().apply(decision);
                let _ = controller.cancel(client_id);
                self.update_candidate_ui(false);
                Ok(true)
            }
            KeyAction::PagePrevious | KeyAction::PageNext => {
                self.input.get()?.borrow_mut().apply(decision);
                self.update_candidate_ui(false);
                Ok(true)
            }
        }
    }

    pub(crate) fn current_input_context(&self) -> Option<ITfContext> {
        // While a composition is active, its owning `ITfContext` (or `candidate_context`) is
        // authoritative so async `WM_BACKEND_RESULT` / mouse-click commits never overwrite
        // `candidate_context` with a different `GetFocus().GetTop()` context.
        if let Some(comp_ctx) = self
            .composition
            .get()
            .ok()
            .and_then(|c| c.borrow().active_context())
        {
            return Some(comp_ctx);
        }
        let is_composing = self
            .input
            .get()
            .map(|c| c.borrow().composing())
            .unwrap_or(false);
        if is_composing {
            if let Some(cand_ctx) = self
                .tsf
                .get()
                .ok()
                .and_then(|c| c.borrow().candidate_context.clone())
            {
                return Some(cand_ctx);
            }
        }
        let tm = self
            .tsf
            .get()
            .ok()
            .and_then(|c| c.borrow().thread_mgr.clone());
        if let Some(thread_mgr) = tm {
            if let Ok(doc) = unsafe { thread_mgr.GetFocus() } {
                if let Ok(ctx) = unsafe { doc.GetTop() } {
                    return Some(ctx);
                }
            }
        }
        self.tsf.get().ok().and_then(|c| {
            let tsf = c.borrow();
            tsf.focused_context
                .clone()
                .or_else(|| tsf.candidate_context.clone())
        })
    }

    pub(crate) fn set_candidate_context(&self, ctx: Option<&ITfContext>) {
        let prev_ctx = self
            .tsf
            .get()
            .ok()
            .and_then(|c| c.borrow().candidate_context.clone());
        let context_changed = match (prev_ctx.as_ref(), ctx) {
            (Some(prev), Some(next)) => !same_com_object(prev, next),
            (None, None) => false,
            _ => true,
        };
        if context_changed {
            self.clear_last_caret_rect();
        }
        if let Ok(tsf_cell) = self.tsf.get() {
            let mut tsf = tsf_cell.borrow_mut();
            tsf.candidate_context = ctx.cloned();
            if let Some(c) = ctx {
                tsf.focused_context = Some(c.clone());
            }
        }
        if let Some(c) = ctx {
            self.ensure_layout_sink_for_context(c);
        }
    }

    pub(crate) fn cancel_input(&self) {
        if let Ok(ui_cell) = self.ui.get() {
            let mut ui = ui_cell.borrow_mut();
            ui.last_preview = None;
            ui.pending_select = None;
            ui.last_caret_rect = None;
        }
        if let Ok(input_cell) = self.input.get() {
            input_cell.borrow_mut().cancel();
        }
        let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
        if let Ok(comp_cell) = self.composition.get() {
            let ctrl = comp_cell.borrow().clone();
            if cid == 0 {
                ctrl.reset();
            } else {
                let _ = ctrl.cancel(cid);
            }
        }
        self.update_candidate_ui(false);
    }

    pub(crate) fn preserve_input_across_context_change(&self) {
        if let Ok(ui_cell) = self.ui.get() {
            ui_cell.borrow_mut().last_preview = None;
        }
        let composing = self
            .input
            .get()
            .map(|c| c.borrow().composing())
            .unwrap_or(false);
        if !composing {
            self.cancel_input();
        }
    }

    pub(crate) fn select_candidate(&self, candidate_index: usize) {
        let Some(ctx) = self.current_input_context() else {
            return;
        };
        let decision = match self.input.get() {
            Ok(cell) => cell.borrow().preview_candidate(candidate_index),
            Err(_) => return,
        };
        if decision.eaten() {
            let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
            let _ = self.execute_decision(&ctx, cid, &decision);
        }
    }

    pub(crate) fn highlight_candidate_for_display(&self, candidate_index: usize) {
        let changed = self
            .input
            .get()
            .map(|c| c.borrow_mut().select_candidate_for_display(candidate_index))
            .unwrap_or(false);
        if changed {
            self.update_candidate_ui(false);
        }
    }

    pub(crate) fn set_page_start_for_display(&self, page_start: usize) {
        let changed = self
            .input
            .get()
            .map(|c| c.borrow_mut().set_page_start_for_display(page_start))
            .unwrap_or(false);
        if changed {
            self.update_candidate_ui(false);
        }
    }

    pub(crate) fn finalize_raw_input(&self) {
        let Some(ctx) = self.current_input_context() else {
            return;
        };
        let decision = match self.input.get() {
            Ok(cell) => {
                let input = cell.borrow();
                if !input.composing() {
                    return;
                }
                input.preview_key(VK_RETURN, &KeyModifiers::default())
            }
            Err(_) => return,
        };
        if decision.eaten() {
            let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
            let _ = self.execute_decision(&ctx, cid, &decision);
        }
    }

    pub(crate) fn page_candidates(&self, next: bool) {
        let Some(ctx) = self.current_input_context() else {
            return;
        };
        let decision = KeyDecision {
            action: if next {
                KeyAction::PageNext
            } else {
                KeyAction::PagePrevious
            },
            ..KeyDecision::default()
        };
        let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
        let _ = self.execute_decision(&ctx, cid, &decision);
    }

    pub(crate) fn toggle_ascii_mode(&self) {
        // If actively composing, commit raw pinyin before switching to ASCII mode.
        let raw_commit_decision = self.input.get().ok().and_then(|cell| {
            let input = cell.borrow();
            if input.composing() {
                Some(input.preview_key(VK_RETURN, &KeyModifiers::default()))
            } else {
                None
            }
        });
        if let Some(decision) = raw_commit_decision {
            let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
            if let Some(ctx) = self.current_input_context() {
                let _ = self.execute_decision(&ctx, cid, &decision);
            } else {
                self.cancel_input();
            }
        } else {
            let has_comp = self
                .composition
                .get()
                .map(|c| c.borrow().has_composition())
                .unwrap_or(false);
            if has_comp {
                let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
                if let Ok(comp_cell) = self.composition.get() {
                    let ctrl = comp_cell.borrow().clone();
                    let _ = ctrl.cancel(cid);
                }
            }
        }

        let ascii = {
            let Ok(input_cell) = self.input.get() else {
                return;
            };
            let mut input = input_cell.borrow_mut();
            let next = !input.ascii_mode();
            input.set_ascii_mode(next);
            next
        };
        if let Ok(ui_cell) = self.ui.get() {
            let mut ui = ui_cell.borrow_mut();
            ui.langbar_state.ascii_mode = ascii;
            ui.last_preview = None;
        }
        let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
        compartments::sync_conversion_mode(self, cid, ascii);
        self.notify_langbar_sink();
    }

    pub(crate) fn notify_langbar_sink(&self) {
        let sink = self
            .tsf
            .get()
            .ok()
            .and_then(|c| c.borrow().langbar_item_sink.clone());
        if let Some(s) = sink {
            unsafe {
                let _ = s.OnUpdate(TF_LBI_STATUS | TF_LBI_TEXT | TF_LBI_TOOLTIP | TF_LBI_ICON);
            }
        }
    }

    pub(crate) fn bind_composition_sink_provider(&self) {
        let controller = self.composition.get().ok().map(|c| c.borrow().clone());
        if let Some(ctrl) = controller {
            let bridge = Arc::clone(&self.callback_bridge);
            ctrl.set_sink_provider(Some(Rc::new(move || {
                let ptr = bridge.get().ok()?.get();
                if ptr.is_null() {
                    None
                } else {
                    let impl_ref = unsafe { &*ptr };
                    Some(impl_ref.to_interface::<ITfCompositionSink>())
                }
            })));
        }
    }

    pub(crate) fn unbind_composition_sink(&self) {
        let controller = self.composition.get().ok().map(|c| c.borrow().clone());
        if let Some(ctrl) = controller {
            ctrl.set_sink_provider(None);
        }
    }

    fn begin_or_update_ui_element(&self) -> bool {
        let (mgr, elem) = match self.tsf.get() {
            Ok(cell) => {
                let tsf = cell.borrow();
                (tsf.ui_element_mgr.clone(), tsf.candidate_ui_element.clone())
            }
            Err(_) => return false,
        };
        let (Some(mgr), Some(elem)) = (mgr, elem) else {
            return false;
        };
        let active = self
            .uiless_active
            .get()
            .map(|c| c.get())
            .unwrap_or(false);
        if active {
            let id = self
                .candidate_ui_element_id
                .get()
                .map(|c| c.get())
                .unwrap_or(0);
            if unsafe { mgr.UpdateUIElement(id) }.is_ok() {
                return true;
            }
            self.end_candidate_ui_element();
            return false;
        }

        let unk: IUnknown = elem.to_interface();
        let Ok(elem_if) = unk.cast::<ITfUIElement>() else {
            return false;
        };
        let mut show_ime_ui: BOOL = true.into();
        let mut id = 0u32;
        if unsafe { mgr.BeginUIElement(&elem_if, &mut show_ime_ui, &mut id) }.is_err() {
            return false;
        }
        // In TSF ITfUIElementMgr::BeginUIElement:
        // `*pbShow == FALSE` means UILess mode (host renders candidate list via ITfCandidateListUIElement).
        // `*pbShow == TRUE` means standard desktop mode (IME renders its own CandidateWindow).
        if !show_ime_ui.as_bool() {
            if let Ok(c) = self.candidate_ui_element_id.get() {
                c.set(id);
            }
            if let Ok(c) = self.uiless_active.get() {
                c.set(true);
            }
            let _ = unsafe { elem_if.Show(true) };
            true
        } else {
            let _ = unsafe { mgr.EndUIElement(id) };
            false
        }
    }

    pub(crate) fn end_candidate_ui_element(&self) {
        let was_active = self
            .uiless_active
            .get()
            .map(|c| c.replace(false))
            .unwrap_or(false);
        let id = self
            .candidate_ui_element_id
            .get()
            .map(|c| c.replace(0))
            .unwrap_or(0);
        let (mgr, elem) = match self.tsf.get() {
            Ok(cell) => {
                let tsf = cell.borrow();
                (tsf.ui_element_mgr.clone(), tsf.candidate_ui_element.clone())
            }
            Err(_) => (None, None),
        };
        if was_active {
            if let Some(mgr) = mgr {
                let _ = unsafe { mgr.EndUIElement(id) };
            }
        }
        if let Some(elem) = elem {
            let unk: IUnknown = elem.to_interface();
            if let Ok(elem_if) = unk.cast::<ITfUIElement>() {
                let _ = unsafe { elem_if.Show(false) };
            }
        }
    }

    pub(crate) fn update_candidate_ui(&self, refresh_context: bool) {
        let Ok(cand_win_rc) = self.candidate_window.get() else {
            return;
        };
        let cand_win = Rc::clone(cand_win_rc);

        let (composing, loading, has_fresh, offline) = match self.input.get() {
            Ok(cell) => {
                let input = cell.borrow();
                (
                    input.composing(),
                    input.loading(),
                    input.has_fresh_candidates(),
                    input.offline(),
                )
            }
            Err(_) => return,
        };

        if should_preserve_candidate_window(
            composing,
            loading,
            has_fresh,
            cand_win.is_visible(),
            cand_win.has_items(),
        ) {
            self.on_candidate_layout_message();
            return;
        }

        if refresh_context && composing {
            if let Some(ctx) = self.current_input_context() {
                self.set_candidate_context(Some(&ctx));
            }
        }

        let cand_ctx = self
            .tsf
            .get()
            .ok()
            .and_then(|c| c.borrow().candidate_context.clone());

        let show = composing && cand_ctx.is_some() && (has_fresh || loading || offline);
        if !show {
            self.end_candidate_ui_element();
            cand_win.hide();
            if let Ok(tsf_cell) = self.tsf.get() {
                tsf_cell.borrow_mut().candidate_context = None;
            }
            self.clear_last_caret_rect();
            return;
        }

        let (font_size, layout_mode) = self
            .ui
            .get()
            .ok()
            .map(|c| {
                let ui = c.borrow();
                let mode = if ui.langbar_state.vertical {
                    CandidateLayoutMode::Vertical
                } else {
                    CandidateLayoutMode::Horizontal
                };
                (f32::from(ui.settings.font_size).clamp(8.0, 32.0), mode)
            })
            .unwrap_or((16.0, CandidateLayoutMode::Horizontal));

        let content = {
            let Ok(input_cell) = self.input.get() else {
                return;
            };
            let input = input_cell.borrow();
            let page_size = input.page_size().max(1);
            let page_start = input.page_start();
            let cands = input.candidates();
            let end = cands.len().min(page_start + page_size);
            let mut items = Vec::with_capacity(end.saturating_sub(page_start));
            for (offset, cand) in cands[page_start..end].iter().enumerate() {
                items.push(CandidateWindowItem {
                    candidate_index: page_start + offset,
                    number: (offset + 1) as u32,
                    word: cand.word.clone(),
                });
            }
            CandidateWindowContent {
                preedit: input.raw_keys().to_string(),
                status: if input.offline() {
                    CandidateWindowStatus::Offline
                } else if input.loading() {
                    CandidateWindowStatus::Loading
                } else {
                    CandidateWindowStatus::Ready
                },
                items,
                selected_index: input.selected_index(),
                total_count: cands.len(),
                page_index: page_start / page_size,
                page_size,
                page_count: input.page_count(),
                font_size,
                layout_mode,
            }
        };

        let ui_elem = self
            .tsf
            .get()
            .ok()
            .and_then(|c| c.borrow().candidate_ui_element.clone());
        if let Some(elem) = ui_elem {
            elem.set_content(content.clone());
        }
        cand_win.set_content(content);

        if self.begin_or_update_ui_element() {
            // UILess host renders the candidate list; keep our self-drawn window hidden.
            cand_win.hide();
            return;
        }

        if let Some(ctx) = cand_ctx.as_ref() {
            self.ensure_layout_sink_for_context(ctx);
            self.position_and_show_candidate_window(ctx, &cand_win);
        }
    }

    fn position_and_show_candidate_window(&self, ctx: &ITfContext, cand_win: &CandidateWindow) {
        let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
        let active_comp = self
            .composition
            .get()
            .ok()
            .and_then(|c| c.borrow().composition_for_context(ctx));
        let (last_caret, cand_hwnd) = self
            .ui
            .get()
            .ok()
            .map(|c| {
                let mut ui = c.borrow_mut();
                ui.pending_layout_update = false;
                (
                    ui.last_caret_rect,
                    cand_win.hwnd().or(ui.candidate_hwnd).unwrap_or_default(),
                )
            })
            .unwrap_or((None, HWND::default()));

        let res = resolve_caret_rect_with_composition(
            ctx,
            active_comp.as_ref(),
            cid,
            last_caret,
            cand_hwnd,
        );
        if res.from_live_caret {
            if let Ok(ui_cell) = self.ui.get() {
                ui_cell.borrow_mut().last_caret_rect = Some(res.rect);
            }
        }
        if cand_win.create(res.host_hwnd).is_err() {
            cand_win.hide();
            return;
        }
        if let Ok(ui_cell) = self.ui.get() {
            ui_cell.borrow_mut().candidate_hwnd = cand_win.hwnd();
        }
        if cand_win.show_at(res.rect, true).is_err() {
            cand_win.hide();
        }
    }

    pub(crate) fn on_candidate_layout_message(&self) {
        let Ok(cand_win_rc) = self.candidate_window.get() else {
            return;
        };
        let cand_win = Rc::clone(cand_win_rc);
        if !cand_win.is_visible() {
            if let Ok(ui_cell) = self.ui.get() {
                ui_cell.borrow_mut().pending_layout_update = false;
            }
            return;
        }
        if let Some(caret) = self.reposition_candidate_window() {
            if cand_win.show_at(caret, true).is_err() {
                cand_win.hide();
            }
        }
    }

    pub(crate) fn reposition_candidate_window(&self) -> Option<RectI> {
        let ctx = self
            .tsf
            .get()
            .ok()
            .and_then(|c| {
                let tsf = c.borrow();
                tsf.candidate_context
                    .clone()
                    .or_else(|| tsf.focused_context.clone())
            })?;
        let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
        let active_comp = self
            .composition
            .get()
            .ok()
            .and_then(|c| c.borrow().composition_for_context(&ctx));
        let cand_hwnd_live = self
            .candidate_window
            .get()
            .ok()
            .and_then(|w| w.hwnd());
        let (last_caret, cand_hwnd) = self
            .ui
            .get()
            .ok()
            .map(|c| {
                let mut ui = c.borrow_mut();
                ui.pending_layout_update = false;
                (
                    ui.last_caret_rect,
                    cand_hwnd_live.or(ui.candidate_hwnd).unwrap_or_default(),
                )
            })
            .unwrap_or((None, HWND::default()));
        let res = resolve_caret_rect_with_composition(
            &ctx,
            active_comp.as_ref(),
            cid,
            last_caret,
            cand_hwnd,
        );
        if res.from_live_caret {
            if let Ok(ui_cell) = self.ui.get() {
                ui_cell.borrow_mut().last_caret_rect = Some(res.rect);
            }
        }
        Some(res.rect)
    }
}

impl Drop for TextService {
    fn drop(&mut self) {
        if let Ok(bridge) = self.callback_bridge.get() {
            bridge.set(std::ptr::null());
        }
        self.unbind_composition_sink();

        let mut worker_opt = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(w) = worker_opt.as_mut() {
            w.stop();
        }

        let raw_hwnd = self.msg_hwnd_raw.swap(0, Ordering::AcqRel);
        if raw_hwnd != 0 {
            let hwnd = HWND(raw_hwnd as *mut c_void);
            msg_window::unlink_message_window(hwnd);
            if let Ok(tsf_cell) = self.tsf.get() {
                tsf_cell.borrow_mut().msg_hwnd = None;
                msg_window::destroy_message_window(hwnd);
            }
        }

        if let Ok(cw) = self.candidate_window.get() {
            cw.destroy();
        }

        if self.crash_handler_installed.swap(false, Ordering::AcqRel) {
            remove_crash_dump_handler();
        }
    }
}

impl Default for TextService {
    fn default() -> Self {
        Self::new()
    }
}

impl TextService_Impl {
    pub(crate) fn self_service(&self) -> &TextService {
        self
    }

    pub(crate) fn try_activate_ex(
        &self,
        ptim: InRef<'_, ITfThreadMgr>,
        tid: u32,
        dwflags: u32,
    ) -> Result<()> {
        let Some(thread_mgr) = ptim.clone() else {
            return Err(Error::from_hresult(E_FAIL));
        };
        lifecycle::activate_ex(self, &thread_mgr, tid, dwflags)
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, ptim: InRef<'_, ITfThreadMgr>, tid: u32) -> Result<()> {
        com_try!(self.try_activate_ex(ptim, tid, 0))
    }

    fn Deactivate(&self) -> Result<()> {
        com_try!(lifecycle::deactivate(self))
    }
}

impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(&self, ptim: InRef<'_, ITfThreadMgr>, tid: u32, dwflags: u32) -> Result<()> {
        com_try!(self.try_activate_ex(ptim, tid, dwflags))
    }
}
