#![allow(clippy::collapsible_if)]

pub mod compartments;
pub mod functions;
pub mod key_sink;
pub mod lifecycle;
pub mod msg_window;

use std::cell::{Cell, RefCell};
use std::sync::Mutex;

use llm_ime_fe_core::{
    FrontendSettings, InputStateMachine, KeyAction, KeyDecision, KeyModifiers, LanguageBarState,
    RectI, query_advanced_special_candidates,
};
use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::UI::TextServices::{
    ITfCompartmentEventSink, ITfCompositionSink, ITfContext, ITfDisplayAttributeProvider,
    ITfFnConfigure, ITfFnGetPreferredTouchKeyboardLayout, ITfFunctionProvider, ITfKeyEventSink,
    ITfLangBarItemButton, ITfLangBarItemSink, ITfSource, ITfTextInputProcessorEx,
    ITfTextInputProcessorEx_Impl, ITfTextInputProcessor_Impl, ITfTextLayoutSink,
    ITfThreadFocusSink, ITfThreadMgr, ITfThreadMgrEventSink,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;
use windows_core::{implement, Error, IUnknownImpl, InRef, Result};

use crate::com_try;
use crate::dll_state::ModuleRefGuard;
use crate::ipc::{BackendWorker, WorkerEvent};
use crate::sta_cell::StaCell;
use crate::tsf::composition::CompositionController;
use crate::ui::caret_position::resolve_caret_rect;

/// Async layout-reposition message posted from `ITfTextLayoutSink::OnLayoutChange`
/// and handled on the STA message window.
pub const WM_CANDIDATE_LAYOUT: u32 = WM_APP + 42;

pub(crate) const TF_INVALID_COOKIE: u32 = u32::MAX;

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
    pub preserve_input_across_context_change: bool,
    pub pending_select: Option<PendingSelect>,
    pub last_preview: Option<PreviewCacheEntry>,
    pub pending_layout_update: bool,
    #[allow(dead_code)]
    pub candidate_hwnd: Option<HWND>,
    pub last_caret_rect: Option<RectI>,
}

#[derive(Default)]
pub(crate) struct TsfHandles {
    pub thread_mgr: Option<ITfThreadMgr>,
    pub focused_context: Option<ITfContext>,
    pub text_layout_context: Option<ITfContext>,
    pub msg_hwnd: Option<HWND>,
    pub langbar_item_sink: Option<ITfLangBarItemSink>,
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
    #[allow(dead_code)]
    pub(crate) langbar_enabled: StaCell<Cell<bool>>,

    // Orthogonal RefCells for micro-borrow discipline.
    pub(crate) input: StaCell<RefCell<InputStateMachine>>,
    pub(crate) composition: StaCell<RefCell<CompositionController>>,
    pub(crate) ui: StaCell<RefCell<UiState>>,
    pub(crate) tsf: StaCell<RefCell<TsfHandles>>,

    // `worker` MUST be declared before `_module_ref` and outside `StaCell` so its
    // `Drop` ALWAYS joins the worker thread even if final `Release()` runs on a
    // non-owner thread without prior `Deactivate()`, before `G_MODULE_REFS` drops to zero.
    pub(crate) worker: Mutex<Option<BackendWorker>>,
    _module_ref: ModuleRefGuard,
}

impl TextService {
    pub fn new() -> Self {
        let ui = UiState {
            preserve_input_across_context_change: true,
            ..UiState::default()
        };
        Self {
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
            langbar_enabled: StaCell::new(Cell::new(true)),
            input: StaCell::new(RefCell::new(InputStateMachine::new())),
            composition: StaCell::new(RefCell::new(CompositionController::new(None))),
            ui: StaCell::new(RefCell::new(ui)),
            tsf: StaCell::new(RefCell::new(TsfHandles::default())),
            worker: Mutex::new(None),
            _module_ref: ModuleRefGuard::new(),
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
                let special = query_advanced_special_candidates(
                    input.special_mode(),
                    keys,
                    input.page_size(),
                );
                if !special.is_empty() && merged.is_empty() {
                    merged = special;
                }
                input.set_punct_style(*punct_style);
                input.apply_candidates(*generation, keys, &merged);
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

        match &event {
            WorkerEvent::CandidatesReady { generation, .. } => {
                if let Ok(cell) = self.input.get() {
                    let mut input = cell.borrow_mut();
                    Self::apply_event_to_input(&mut input, &event);
                }
                if let Ok(ui_cell) = self.ui.get() {
                    let mut ui = ui_cell.borrow_mut();
                    if ui
                        .pending_select
                        .as_ref()
                        .map(|p| p.generation == *generation)
                        .unwrap_or(false)
                    {
                        replay_pending = ui.pending_select.take();
                    }
                }
            }
            WorkerEvent::Offline { generation, .. } => {
                if let Ok(cell) = self.input.get() {
                    let mut input = cell.borrow_mut();
                    Self::apply_event_to_input(&mut input, &event);
                }
                if let Ok(ui_cell) = self.ui.get() {
                    let mut ui = ui_cell.borrow_mut();
                    if ui
                        .pending_select
                        .as_ref()
                        .map(|p| p.generation == *generation)
                        .unwrap_or(false)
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
                    ui_cell.borrow_mut().settings = settings.clone();
                }
            }
            WorkerEvent::SessionReady | WorkerEvent::Committed => {}
        }

        if let (Some(pending), Some(ctx)) = (replay_pending, context) {
            self.replay_pending_select(ctx, client_id, pending);
        }
    }

    #[allow(dead_code)]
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
        let ctx = self
            .tsf
            .get()
            .ok()
            .and_then(|c| c.borrow().focused_context.clone());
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
            let key = key_sink::vk_to_virtual_key(pending.vk);
            let d = input.preview_key(key, &pending.modifiers);
            drop(input);
            d
        };

        if matches!(
            decision.action,
            KeyAction::CommitCandidate | KeyAction::CommitRaw | KeyAction::CommitPunctuation
        ) {
            let _ = self.execute_decision(context, client_id, &decision);
        }
    }

    pub(crate) fn execute_decision(
        &self,
        context: &ITfContext,
        client_id: u32,
        decision: &KeyDecision,
    ) -> Result<bool> {
        // Apply state transition under a short micro-borrow, then drop before COM/IPC calls.
        let (raw_keys, generation, limit, should_query, attr_atom) = {
            let mut input = self.input.get()?.borrow_mut();
            input.apply(decision);
            let raw = input.raw_keys().to_string();
            let gen_id = input.generation();
            let lim = (input.page_size().max(9) * 4).min(64) as u16;
            let q = decision.requests_candidates() && !raw.is_empty();
            let atom = self.display_attribute_atom.get()?.get();
            (raw, gen_id, lim, q, atom)
        };

        // Invalidate single-step preview cache after consuming a decision.
        if let Ok(ui_cell) = self.ui.get() {
            ui_cell.borrow_mut().last_preview = None;
        }

        // Snapshot CompositionController clone so we never hold `self.composition` borrow across COM calls.
        let controller = self.composition.get()?.borrow().clone();

        match decision.action {
            KeyAction::Pass => return Ok(false),
            KeyAction::Append | KeyAction::Backspace | KeyAction::StartSpecial => {
                if raw_keys.is_empty() {
                    let _ = controller.cancel(client_id);
                } else {
                    let _ = controller.start_or_update(context, client_id, &raw_keys, attr_atom);
                }
            }
            KeyAction::CommitCandidate => {
                if !decision.commit_text.is_empty() {
                    if raw_keys.is_empty() {
                        let _ = controller.commit(context, client_id, &decision.commit_text, None);
                    } else {
                        let _ = controller.commit_partial(
                            context,
                            client_id,
                            &decision.commit_text,
                            &raw_keys,
                            attr_atom,
                            None,
                        );
                    }
                    let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(w) = guard.as_ref() {
                        let learn = !decision.learning_text.is_empty();
                        w.commit(&decision.commit_text, false, true, learn);
                    }
                }
            }
            KeyAction::CommitRaw => {
                if !decision.commit_text.is_empty() {
                    let _ = controller.commit(context, client_id, &decision.commit_text, None);
                }
            }
            KeyAction::CommitPunctuation => {
                if !decision.punctuation.is_empty() {
                    let _ = controller.commit(context, client_id, &decision.punctuation, None);
                }
            }
            KeyAction::Cancel => {
                let _ = controller.cancel(client_id);
            }
            KeyAction::PagePrevious | KeyAction::PageNext => {}
        }

        if should_query {
            let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = guard.as_ref() {
                w.request_candidates(generation, raw_keys, limit);
            }
        }

        Ok(true)
    }

    pub(crate) fn toggle_ascii_mode(&self) {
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
            ui_cell.borrow_mut().langbar_state.ascii_mode = ascii;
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
                let _ = s.OnUpdate(windows::Win32::UI::TextServices::TF_LBI_TEXT);
            }
        }
    }

    pub(crate) fn bind_composition_sink(&self, sink: ITfCompositionSink) {
        let controller = self.composition.get().ok().map(|c| c.borrow().clone());
        if let Some(ctrl) = controller {
            ctrl.set_sink(Some(sink));
        }
    }

    pub(crate) fn unbind_composition_sink(&self) {
        let controller = self.composition.get().ok().map(|c| c.borrow().clone());
        if let Some(ctrl) = controller {
            ctrl.set_sink(None);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn reposition_candidate_window(&self) -> Option<RectI> {
        let ctx = self
            .tsf
            .get()
            .ok()
            .and_then(|c| c.borrow().focused_context.clone())?;
        let cid = self.client_id.get().map(|c| c.get()).unwrap_or(0);
        let (last_caret, cand_hwnd) = self
            .ui
            .get()
            .ok()
            .map(|c| {
                let mut ui = c.borrow_mut();
                ui.pending_layout_update = false;
                (ui.last_caret_rect, ui.candidate_hwnd.unwrap_or_default())
            })
            .unwrap_or((None, HWND::default()));
        let (caret, _host) = resolve_caret_rect(&ctx, cid, last_caret, cand_hwnd);
        if let Ok(ui_cell) = self.ui.get() {
            ui_cell.borrow_mut().last_caret_rect = Some(caret);
        }
        Some(caret)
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

    pub(crate) fn as_composition_sink(&self) -> Result<ITfCompositionSink> {
        Ok(self.to_interface())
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
        let sink: ITfCompositionSink = self.as_composition_sink()?;
        self.bind_composition_sink(sink);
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
