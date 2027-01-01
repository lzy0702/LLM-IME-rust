use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use llm_ime_proto::utf8_to_wide_strict;
use windows::Win32::Foundation::{E_INVALIDARG, E_UNEXPECTED, S_FALSE, S_OK};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink, ITfContext, ITfContextComposition, ITfEditSession,
    ITfEditSession_Impl, ITfInsertAtSelection, ITfRange, GUID_PROP_ATTRIBUTE,
    INSERT_TEXT_AT_SELECTION_FLAGS, TF_AE_NONE, TF_ANCHOR_END, TF_ES_READWRITE, TF_ES_SYNC,
    TF_E_DISCONNECTED, TF_E_INVALIDVIEW, TF_E_NOLAYOUT, TF_E_NOLOCK, TF_E_NOOBJECT,
    TF_IAS_QUERYONLY, TF_SELECTION, TF_SELECTIONSTYLE,
};
use windows_core::{implement, Error, Interface, Result, HRESULT};

use crate::com_try;
use crate::sta_cell::StaCell;

/// Dynamic sink provider invoked on STA when starting a TSF composition, allowing
/// `TextService` to resolve `ITfCompositionSink` weakly without a resting COM self-cycle.
pub type CompositionSinkProvider = Rc<dyn Fn() -> Option<ITfCompositionSink>>;

/// Tracks how far a composition write progressed so callers can avoid double-commits
/// or erroneous state rollbacks when post-write steps fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompositionWriteState {
    #[default]
    NotWritten,
    TextWritten,
    Complete,
}

/// Outcome metadata returned by `CompositionController::commit` and `commit_partial`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompositionOpResult {
    pub state: CompositionWriteState,
    pub error_hr: HRESULT,
}

impl Default for CompositionOpResult {
    fn default() -> Self {
        Self {
            state: CompositionWriteState::NotWritten,
            error_hr: S_OK,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditOperation {
    StartOrUpdate,
    Commit,
    CommitPartial,
    Cancel,
    CleanupResidual,
}

#[derive(Default)]
struct CompositionState {
    sink_provider: Option<CompositionSinkProvider>,
    context: Option<ITfContext>,
    composition: Option<ITfComposition>,
    attribute_atom: u32,
    ending: bool,

    residual_context: Option<ITfContext>,
    residual_composition: Option<ITfComposition>,
    residual_range: Option<ITfRange>,
    residual_error: HRESULT,
    residual_cancelled: bool,
}

struct CompositionInner {
    state: RefCell<CompositionState>,
}

/// STA-bound TSF composition controller with atomic partial commits, micro-borrow
/// discipline, and automatic residual cleanup when a host terminates a composition
/// unexpectedly.
///
/// No `RefMut` borrow is ever held across external COM calls such as
/// `ITfContext::RequestEditSession` or `ITfComposition::EndComposition`, preventing
/// `BorrowMutError` panics on synchronous reentrant `OnCompositionTerminated` callbacks.
#[derive(Clone)]
pub struct CompositionController {
    inner: Arc<StaCell<CompositionInner>>,
}

impl CompositionController {
    pub fn new(sink: Option<ITfCompositionSink>) -> Self {
        let sink_provider =
            sink.map(|s| -> CompositionSinkProvider { Rc::new(move || Some(s.clone())) });
        let state = CompositionState {
            sink_provider,
            residual_error: S_OK,
            ..CompositionState::default()
        };
        Self {
            inner: Arc::new(StaCell::new(CompositionInner {
                state: RefCell::new(state),
            })),
        }
    }

    pub fn set_sink(&self, sink: Option<ITfCompositionSink>) {
        self.set_sink_provider(
            sink.map(|s| -> CompositionSinkProvider { Rc::new(move || Some(s.clone())) }),
        );
    }

    pub fn set_sink_provider(&self, provider: Option<CompositionSinkProvider>) {
        if let Ok(inner) = self.inner.get() {
            inner.state.borrow_mut().sink_provider = provider;
        }
    }

    pub fn has_composition(&self) -> bool {
        self.inner
            .get()
            .map(|inner| inner.state.borrow().composition.is_some())
            .unwrap_or(false)
    }

    pub fn is_ending(&self) -> bool {
        self.inner
            .get()
            .map(|inner| inner.state.borrow().ending)
            .unwrap_or(false)
    }

    pub fn composition(&self) -> Option<ITfComposition> {
        self.inner
            .get()
            .ok()
            .and_then(|inner| inner.state.borrow().composition.clone())
    }

    pub fn active_context(&self) -> Option<ITfContext> {
        self.inner
            .get()
            .ok()
            .and_then(|inner| inner.state.borrow().context.clone())
    }

    /// Returns the active `ITfComposition` if and only if its owning `ITfContext`
    /// matches `target_context` by canonical COM `IUnknown` identity.
    pub fn composition_for_context(&self, target_context: &ITfContext) -> Option<ITfComposition> {
        let (comp, active_ctx) = self.inner.get().ok().map(|inner| {
            let state = inner.state.borrow();
            (state.composition.clone(), state.context.clone())
        })?;
        let active_ctx = active_ctx?;
        if same_com_object(&active_ctx, target_context) {
            comp
        } else {
            None
        }
    }

    pub fn start_or_update(
        &self,
        context: &ITfContext,
        client_id: u32,
        preedit: &str,
        attribute_atom: u32,
    ) -> HRESULT {
        if preedit.is_empty() {
            return E_INVALIDARG;
        }
        let prep_hr = self.prepare_for_context(context, client_id);
        if prep_hr.is_err() {
            return prep_hr;
        }
        let preedit_wide = utf8_to_wide_strict(preedit);
        self.request(
            context,
            client_id,
            EditOperation::StartOrUpdate,
            preedit_wide,
            attribute_atom,
            Vec::new(),
            None,
        )
    }

    pub fn commit(
        &self,
        context: &ITfContext,
        client_id: u32,
        text: &str,
        result: Option<&mut CompositionOpResult>,
    ) -> HRESULT {
        if text.is_empty() {
            if let Some(out) = result {
                *out = CompositionOpResult::default();
            }
            return E_INVALIDARG;
        }
        let prep_hr = self.prepare_for_context(context, client_id);
        if prep_hr.is_err() {
            if let Some(out) = result {
                *out = CompositionOpResult::default();
            }
            return prep_hr;
        }
        let text_wide = utf8_to_wide_strict(text);
        self.request(
            context,
            client_id,
            EditOperation::Commit,
            text_wide,
            0,
            Vec::new(),
            result,
        )
    }

    pub fn commit_partial(
        &self,
        context: &ITfContext,
        client_id: u32,
        prefix: &str,
        remaining: &str,
        attribute_atom: u32,
        result: Option<&mut CompositionOpResult>,
    ) -> HRESULT {
        if prefix.is_empty() || remaining.is_empty() {
            if let Some(out) = result {
                *out = CompositionOpResult::default();
            }
            return E_INVALIDARG;
        }
        let prep_hr = self.prepare_for_context(context, client_id);
        if prep_hr.is_err() {
            if let Some(out) = result {
                *out = CompositionOpResult::default();
            }
            return prep_hr;
        }
        let prefix_wide = utf8_to_wide_strict(prefix);
        let remaining_wide = utf8_to_wide_strict(remaining);
        self.request(
            context,
            client_id,
            EditOperation::CommitPartial,
            prefix_wide,
            attribute_atom,
            remaining_wide,
            result,
        )
    }

    pub fn cancel(&self, client_id: u32) -> HRESULT {
        let residual_ctx = match self.inner.get() {
            Ok(inner) => {
                let mut state = inner.state.borrow_mut();
                if let Some(ctx) = state.residual_context.clone() {
                    state.residual_cancelled = true;
                    Some(ctx)
                } else {
                    None
                }
            }
            Err(err) => return err.code(),
        };

        if let Some(ctx) = residual_ctx {
            let cleanup_hr = self.request(
                &ctx,
                client_id,
                EditOperation::CleanupResidual,
                Vec::new(),
                0,
                Vec::new(),
                None,
            );
            if cleanup_hr.is_err() {
                if cleanup_hr != TF_E_DISCONNECTED && cleanup_hr != TF_E_NOOBJECT {
                    return cleanup_hr;
                }
                self.clear_residual_state();
            }
        }

        let active_ctx = match self.inner.get() {
            Ok(inner) => inner.state.borrow().context.clone(),
            Err(err) => return err.code(),
        };
        let Some(ctx) = active_ctx else {
            self.reset_composition();
            return S_OK;
        };
        self.request(
            &ctx,
            client_id,
            EditOperation::Cancel,
            Vec::new(),
            0,
            Vec::new(),
            None,
        )
    }

    pub fn reset(&self) {
        self.reset_composition();
        self.clear_residual_state();
    }

    pub fn on_composition_terminated(
        &self,
        write_cookie: u32,
        composition: Option<&ITfComposition>,
    ) -> HRESULT {
        let residual_ctx = match self.inner.get() {
            Ok(inner) => {
                let mut state = inner.state.borrow_mut();
                if state.ending {
                    return S_OK;
                }
                if matches!(
                    (composition, state.composition.as_ref()),
                    (Some(incoming), Some(current)) if !same_com_object(incoming, current)
                ) {
                    return S_OK;
                }
                let active_ctx = state.context.clone();
                if composition.is_none() || active_ctx.is_none() {
                    reset_composition_fields(&mut state);
                    return S_OK;
                }
                state.residual_context = active_ctx.clone();
                state.residual_composition = composition.cloned();
                state.residual_range = None;
                state.residual_error = S_OK;
                state.residual_cancelled = false;
                reset_composition_fields(&mut state);
                active_ctx
            }
            Err(err) => return err.code(),
        };

        match residual_ctx {
            Some(ctx) => self.clear_residual(&ctx, write_cookie),
            None => S_OK,
        }
    }

    fn prepare_for_context(&self, context: &ITfContext, client_id: u32) -> HRESULT {
        let (residual_ctx, residual_cancelled, has_same_residual) = match self.inner.get() {
            Ok(inner) => {
                let state = inner.state.borrow();
                let same = state
                    .residual_context
                    .as_ref()
                    .map(|ctx| same_com_object(ctx, context))
                    .unwrap_or(false);
                (
                    state.residual_context.clone(),
                    state.residual_cancelled,
                    same,
                )
            }
            Err(err) => return err.code(),
        };

        if let Some(res_ctx) = residual_ctx {
            if has_same_residual {
                return S_OK;
            }
            if residual_cancelled {
                self.clear_residual_state();
            } else {
                let cleanup_hr = self.request(
                    &res_ctx,
                    client_id,
                    EditOperation::CleanupResidual,
                    Vec::new(),
                    0,
                    Vec::new(),
                    None,
                );
                if cleanup_hr.is_err() {
                    if cleanup_hr != TF_E_DISCONNECTED && cleanup_hr != TF_E_NOOBJECT {
                        return cleanup_hr;
                    }
                    self.clear_residual_state();
                }
            }
        }

        let needs_cancel = match self.inner.get() {
            Ok(inner) => {
                let state = inner.state.borrow();
                if state.composition.is_none() {
                    false
                } else {
                    !state
                        .context
                        .as_ref()
                        .map(|ctx| same_com_object(ctx, context))
                        .unwrap_or(false)
                }
            }
            Err(err) => return err.code(),
        };
        if !needs_cancel {
            return S_OK;
        }

        let cancel_hr = self.cancel(client_id);
        if cancel_hr.is_ok() {
            return S_OK;
        }
        if cancel_hr != TF_E_NOLOCK
            && cancel_hr != TF_E_DISCONNECTED
            && cancel_hr != TF_E_INVALIDVIEW
            && cancel_hr != TF_E_NOOBJECT
            && cancel_hr != TF_E_NOLAYOUT
        {
            return cancel_hr;
        }
        self.reset_composition();
        S_OK
    }

    #[allow(clippy::too_many_arguments)]
    fn request(
        &self,
        context: &ITfContext,
        client_id: u32,
        operation: EditOperation,
        text: Vec<u16>,
        attribute_atom: u32,
        remaining: Vec<u16>,
        mut result: Option<&mut CompositionOpResult>,
    ) -> HRESULT {
        if let Some(out) = result.as_deref_mut() {
            *out = CompositionOpResult::default();
        }
        let shared_result = Arc::new(StaCell::new(RefCell::new(CompositionOpResult::default())));
        let shared_hr = Arc::new(StaCell::new(Cell::new(S_OK)));
        let session: ITfEditSession = CompositionEditSession {
            controller: self.clone(),
            context: StaCell::new(context.clone()),
            operation,
            text: StaCell::new(RefCell::new(text)),
            remaining: StaCell::new(RefCell::new(remaining)),
            attribute_atom,
            result: Arc::clone(&shared_result),
            session_hr: Arc::clone(&shared_hr),
        }
        .into();

        let req_res = unsafe {
            context.RequestEditSession(client_id, &session, TF_ES_READWRITE | TF_ES_SYNC)
        };
        if let (Some(out), Ok(cell)) = (result, shared_result.get()) {
            *out = *cell.borrow();
        }
        let recorded_hr = shared_hr.get().map(|c| c.get()).unwrap_or(S_OK);
        match req_res {
            Ok(session_hr) if session_hr.is_err() => session_hr,
            Ok(_) if recorded_hr != S_OK => recorded_hr,
            Ok(session_hr) => session_hr,
            Err(err) => err.code(),
        }
    }

    fn reset_composition(&self) {
        if let Ok(inner) = self.inner.get() {
            reset_composition_fields(&mut inner.state.borrow_mut());
        }
    }

    fn clear_residual_state(&self) {
        if let Ok(inner) = self.inner.get() {
            let mut state = inner.state.borrow_mut();
            state.residual_context = None;
            state.residual_composition = None;
            state.residual_range = None;
            state.residual_error = S_OK;
            state.residual_cancelled = false;
        }
    }

    fn clear_residual(&self, context: &ITfContext, write_cookie: u32) -> HRESULT {
        let has_residual = match self.inner.get() {
            Ok(inner) => {
                let state = inner.state.borrow();
                let Some(res_ctx) = state.residual_context.as_ref() else {
                    return S_OK;
                };
                if !same_com_object(res_ctx, context) {
                    return E_UNEXPECTED;
                }
                true
            }
            Err(err) => return err.code(),
        };
        if !has_residual {
            return S_OK;
        }

        for attempt in 0..2 {
            let (existing_range, res_comp) = match self.inner.get() {
                Ok(inner) => {
                    let state = inner.state.borrow();
                    (state.residual_range.clone(), state.residual_composition.clone())
                }
                Err(err) => return err.code(),
            };

            let range = match existing_range {
                Some(r) => r,
                None => {
                    let Some(comp) = res_comp else {
                        return E_UNEXPECTED;
                    };
                    match unsafe { comp.GetRange() } {
                        Ok(r) => {
                            if let Ok(inner) = self.inner.get() {
                                inner.state.borrow_mut().residual_range = Some(r.clone());
                            }
                            r
                        }
                        Err(err) => {
                            let hr = err.code();
                            if (hr == TF_E_NOOBJECT || hr == TF_E_INVALIDVIEW) && attempt == 0 {
                                continue;
                            }
                            if let Ok(inner) = self.inner.get() {
                                let mut state = inner.state.borrow_mut();
                                if state.residual_error.is_ok() {
                                    state.residual_error = hr;
                                }
                            }
                            return hr;
                        }
                    }
                }
            };

            clear_display_attribute(context, write_cookie, &range);
            let set_res = unsafe { range.SetText(write_cookie, 0, &[]) };
            match set_res {
                Ok(()) => {
                    self.clear_residual_state();
                    return S_OK;
                }
                Err(err) => {
                    let hr = err.code();
                    if let Ok(inner) = self.inner.get() {
                        let mut state = inner.state.borrow_mut();
                        if state.residual_error.is_ok() {
                            state.residual_error = hr;
                        }
                        if hr == TF_E_NOOBJECT || hr == TF_E_INVALIDVIEW {
                            state.residual_range = None;
                        }
                    }
                    if (hr == TF_E_NOOBJECT || hr == TF_E_INVALIDVIEW) && attempt == 0 {
                        continue;
                    }
                    return hr;
                }
            }
        }
        E_UNEXPECTED
    }
}

fn reset_composition_fields(state: &mut CompositionState) {
    state.composition = None;
    state.context = None;
    state.attribute_atom = 0;
    state.ending = false;
}

pub(crate) fn same_com_object<A: Interface, B: Interface>(a: &A, b: &B) -> bool {
    let a_unk = a.cast::<windows_core::IUnknown>().ok();
    let b_unk = b.cast::<windows_core::IUnknown>().ok();
    match (a_unk, b_unk) {
        (Some(x), Some(y)) => x.as_raw() == y.as_raw(),
        _ => a.as_raw() == b.as_raw(),
    }
}

fn set_caret(context: &ITfContext, cookie: u32, range: &ITfRange) {
    unsafe {
        let _ = range.Collapse(cookie, TF_ANCHOR_END);
        let mut selection = TF_SELECTION {
            range: std::mem::ManuallyDrop::new(Some(range.clone())),
            style: TF_SELECTIONSTYLE {
                ase: TF_AE_NONE,
                fInterimChar: false.into(),
            },
        };
        let _ = context.SetSelection(cookie, std::slice::from_ref(&selection));
        // `ITfContext::SetSelection` takes `[in]` parameters; caller retains ownership.
        std::mem::ManuallyDrop::drop(&mut selection.range);
    }
}

fn set_display_attribute(context: &ITfContext, cookie: u32, range: &ITfRange, atom: u32) {
    if atom == 0 {
        return;
    }
    if let Ok(property) = unsafe { context.GetProperty(&GUID_PROP_ATTRIBUTE) } {
        let value = VARIANT::from(atom as i32);
        let _ = unsafe { property.SetValue(cookie, range, &value) };
    }
}

fn clear_display_attribute(context: &ITfContext, cookie: u32, range: &ITfRange) {
    if let Ok(property) = unsafe { context.GetProperty(&GUID_PROP_ATTRIBUTE) } {
        let _ = unsafe { property.Clear(cookie, range) };
    }
}

fn set_preedit(
    context: &ITfContext,
    composition: &ITfComposition,
    cookie: u32,
    text: &[u16],
    attribute_atom: u32,
) -> HRESULT {
    let range = match unsafe { composition.GetRange() } {
        Ok(r) => r,
        Err(err) => return err.code(),
    };
    let res = unsafe { range.SetText(cookie, 0, text) };
    if let Err(err) = res {
        return err.code();
    }
    set_display_attribute(context, cookie, &range, attribute_atom);
    set_caret(context, cookie, &range);
    S_OK
}

fn hr_to_result(hr: HRESULT) -> Result<()> {
    if hr.is_ok() {
        Ok(())
    } else {
        Err(Error::from_hresult(hr))
    }
}

#[implement(ITfEditSession, Agile = false)]
struct CompositionEditSession {
    controller: CompositionController,
    context: StaCell<ITfContext>,
    operation: EditOperation,
    text: StaCell<RefCell<Vec<u16>>>,
    remaining: StaCell<RefCell<Vec<u16>>>,
    attribute_atom: u32,
    result: Arc<StaCell<RefCell<CompositionOpResult>>>,
    session_hr: Arc<StaCell<Cell<HRESULT>>>,
}

impl CompositionEditSession {
    fn set_result(&self, state: CompositionWriteState, error_hr: HRESULT) {
        if let Ok(cell) = self.result.get() {
            *cell.borrow_mut() = CompositionOpResult { state, error_hr };
        }
    }

    fn get_result(&self) -> CompositionOpResult {
        self.result
            .get()
            .map(|cell| *cell.borrow())
            .unwrap_or_default()
    }

    fn do_start_or_update(&self, context: &ITfContext, cookie: u32) -> HRESULT {
        let (existing_comp, sink_provider) = match self.controller.inner.get() {
            Ok(inner) => {
                let state = inner.state.borrow();
                (state.composition.clone(), state.sink_provider.clone())
            }
            Err(err) => return err.code(),
        };

        let composition = match existing_comp {
            Some(c) => c,
            None => {
                let insert: ITfInsertAtSelection = match context.cast() {
                    Ok(i) => i,
                    Err(err) => return err.code(),
                };
                let range = match unsafe {
                    insert.InsertTextAtSelection(cookie, TF_IAS_QUERYONLY, &[])
                } {
                    Ok(r) => r,
                    Err(err) => return err.code(),
                };
                let ctx_comp: ITfContextComposition = match context.cast() {
                    Ok(c) => c,
                    Err(err) => return err.code(),
                };
                let sink = sink_provider.as_ref().and_then(|provider| provider());
                let created =
                    match unsafe { ctx_comp.StartComposition(cookie, &range, sink.as_ref()) } {
                        Ok(c) => c,
                        Err(err) => return err.code(),
                    };
                if let Ok(inner) = self.controller.inner.get() {
                    let mut state = inner.state.borrow_mut();
                    state.composition = Some(created.clone());
                    state.context = Some(context.clone());
                    state.attribute_atom = self.attribute_atom;
                }
                created
            }
        };

        let text = match self.text.get() {
            Ok(cell) => cell.borrow().clone(),
            Err(err) => return err.code(),
        };
        set_preedit(context, &composition, cookie, &text, self.attribute_atom)
    }

    fn do_commit(&self, context: &ITfContext, cookie: u32) -> HRESULT {
        let existing_comp = match self.controller.inner.get() {
            Ok(inner) => inner.state.borrow().composition.clone(),
            Err(err) => return err.code(),
        };
        let text = match self.text.get() {
            Ok(cell) => cell.borrow().clone(),
            Err(err) => return err.code(),
        };

        let Some(comp) = existing_comp else {
            let insert: ITfInsertAtSelection = match context.cast() {
                Ok(i) => i,
                Err(err) => return err.code(),
            };
            let range = match unsafe {
                insert.InsertTextAtSelection(cookie, INSERT_TEXT_AT_SELECTION_FLAGS(0), &text)
            } {
                Ok(r) => r,
                Err(err) => return err.code(),
            };
            set_caret(context, cookie, &range);
            self.set_result(CompositionWriteState::Complete, S_OK);
            return S_OK;
        };

        let range = match unsafe { comp.GetRange() } {
            Ok(r) => r,
            Err(err) => return err.code(),
        };
        clear_display_attribute(context, cookie, &range);
        if let Err(err) = unsafe { range.SetText(cookie, 0, &text) } {
            return err.code();
        }
        set_caret(context, cookie, &range);

        // Micro-borrow discipline: set `ending = true`, drop borrow before `EndComposition`.
        if let Ok(inner) = self.controller.inner.get() {
            inner.state.borrow_mut().ending = true;
        }
        let end_res = unsafe { comp.EndComposition(cookie) };
        self.controller.reset_composition();

        if let Err(err) = end_res {
            self.set_result(CompositionWriteState::TextWritten, err.code());
            return S_FALSE;
        }
        self.set_result(CompositionWriteState::Complete, S_OK);
        S_OK
    }

    fn do_cancel(&self, context: &ITfContext, cookie: u32) -> HRESULT {
        let existing_comp = match self.controller.inner.get() {
            Ok(inner) => inner.state.borrow().composition.clone(),
            Err(err) => return err.code(),
        };
        let Some(comp) = existing_comp else {
            self.controller.reset_composition();
            return S_OK;
        };

        let range = match unsafe { comp.GetRange() } {
            Ok(r) => r,
            Err(err) => return err.code(),
        };
        clear_display_attribute(context, cookie, &range);
        if let Err(err) = unsafe { range.SetText(cookie, 0, &[]) } {
            return err.code();
        }

        // Micro-borrow discipline: set `ending = true`, drop borrow before `EndComposition`.
        if let Ok(inner) = self.controller.inner.get() {
            inner.state.borrow_mut().ending = true;
        }
        let end_res = unsafe { comp.EndComposition(cookie) };
        self.controller.reset_composition();

        match end_res {
            Ok(()) => S_OK,
            Err(err) => err.code(),
        }
    }
}

impl ITfEditSession_Impl for CompositionEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        com_try!({
            let context = self.context.get()?;
            let residual_hr = self.controller.clear_residual(context, ec);
            if residual_hr.is_err() {
                return Err(Error::from_hresult(residual_hr));
            }

            let hr = match self.operation {
                EditOperation::StartOrUpdate => self.do_start_or_update(context, ec),
                EditOperation::Commit => self.do_commit(context, ec),
                EditOperation::CommitPartial => {
                    let prefix_hr = self.do_commit(context, ec);
                    if prefix_hr.is_err() {
                        return Err(Error::from_hresult(prefix_hr));
                    }
                    let prefix_error = self.get_result().error_hr;
                    let remaining = self
                        .remaining
                        .get()?
                        .borrow_mut()
                        .drain(..)
                        .collect::<Vec<_>>();
                    *self.text.get()?.borrow_mut() = remaining;

                    let start_hr = self.do_start_or_update(context, ec);
                    if start_hr.is_err() {
                        let reported_err = if prefix_error.is_err() {
                            prefix_error
                        } else {
                            start_hr
                        };
                        self.set_result(CompositionWriteState::TextWritten, reported_err);
                        S_FALSE
                    } else {
                        self.set_result(CompositionWriteState::Complete, prefix_error);
                        if prefix_hr == S_FALSE {
                            S_FALSE
                        } else {
                            start_hr
                        }
                    }
                }
                EditOperation::Cancel => self.do_cancel(context, ec),
                EditOperation::CleanupResidual => S_OK,
            };

            if let Ok(cell) = self.session_hr.get() {
                cell.set(hr);
            }
            hr_to_result(hr)
        })
    }
}

#[allow(dead_code)]
fn _assert_send_sync() {
    fn check<T: Send + Sync>() {}
    check::<CompositionController>();
}
