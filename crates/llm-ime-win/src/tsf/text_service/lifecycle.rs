use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, ITfCategoryMgr, ITfComposition, ITfCompositionSink_Impl, ITfContext,
    ITfContextView, ITfDocumentMgr, ITfFunctionProvider, ITfKeyEventSink, ITfKeystrokeMgr,
    ITfLangBarItemButton, ITfLangBarItemMgr, ITfSource, ITfSourceSingle,
    ITfTextInputProcessorEx, ITfTextLayoutSink, ITfTextLayoutSink_Impl, ITfThreadFocusSink,
    ITfThreadFocusSink_Impl, ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl,
    ITfUIElementMgr, TF_LC_CHANGE, TF_MOD_ON_KEYUP, TF_PRESERVEDKEY, TfLayoutCode,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows_core::{ComObject, IUnknown, IUnknownImpl, InRef, Interface, Result};

use crate::com_try;
use crate::ipc::BackendWorker;
use crate::sta_cell::StaCell;
use crate::system::diagnostics::{install_crash_dump_handler_tracked, remove_crash_dump_handler};
use crate::tsf::composition::same_com_object;
use crate::tsf::guids::{GUID_DISPLAY_ATTRIBUTE, GUID_IME_MODE_PRESERVED_KEY};
use crate::tsf::text_service::{
    TF_INVALID_COOKIE, TextService, TextService_Impl, WM_CANDIDATE_LAYOUT, compartments, msg_window,
};
use crate::ui::uiless_element::{CandidateUiElement, CandidateUiElementCallbacks};

pub(crate) fn invoke_with_bridge<R>(
    bridge: &Arc<StaCell<Cell<*const TextService_Impl>>>,
    f: impl FnOnce(&TextService_Impl) -> R,
) -> Option<R> {
    let cell = bridge.get().ok()?;
    let ptr = cell.get();
    if ptr.is_null() {
        return None;
    }
    // Hold a temporary strong COM reference across the callback so reentrant
    // deactivation/release cannot free `TextService_Impl` mid-call.
    let impl_ref = unsafe { &*ptr };
    let _keep_alive: ITfTextInputProcessorEx = impl_ref.to_interface();
    Some(f(impl_ref))
}

fn build_ui_element_callbacks(
    bridge: &Arc<StaCell<Cell<*const TextService_Impl>>>,
) -> CandidateUiElementCallbacks {
    let b_doc = Arc::clone(bridge);
    let b_page = Arc::clone(bridge);
    let b_hl = Arc::clone(bridge);
    let b_sel = Arc::clone(bridge);
    let b_abort = Arc::clone(bridge);
    let b_raw = Arc::clone(bridge);

    CandidateUiElementCallbacks {
        document_mgr: Some(Box::new(move || {
            invoke_with_bridge(&b_doc, |svc| {
                let tm = svc.tsf.get().ok()?.borrow().thread_mgr.clone()?;
                unsafe { tm.GetFocus() }.ok()
            })
            .flatten()
        })),
        set_page_start: Some(Box::new(move |start| {
            let _ = invoke_with_bridge(&b_page, |svc| {
                svc.set_page_start_for_display(start);
            });
        })),
        highlight: Some(Box::new(move |idx| {
            let _ = invoke_with_bridge(&b_hl, |svc| {
                svc.highlight_candidate_for_display(idx);
            });
        })),
        select: Some(Box::new(move |idx| {
            let _ = invoke_with_bridge(&b_sel, |svc| {
                svc.select_candidate(idx);
            });
        })),
        abort: Some(Box::new(move || {
            let _ = invoke_with_bridge(&b_abort, |svc| {
                svc.cancel_input();
            });
        })),
        finalize_raw: Some(Box::new(move || {
            let _ = invoke_with_bridge(&b_raw, |svc| {
                svc.finalize_raw_input();
            });
        })),
    }
}

fn same_document_mgr(a: &ITfDocumentMgr, b: &ITfDocumentMgr) -> bool {
    match (a.cast::<IUnknown>().ok(), b.cast::<IUnknown>().ok()) {
        (Some(x), Some(y)) => x.as_raw() == y.as_raw(),
        _ => a.as_raw() == b.as_raw(),
    }
}

pub(crate) fn activate_ex(
    this: &TextService_Impl,
    thread_mgr: &ITfThreadMgr,
    tid: u32,
    dwflags: u32,
) -> Result<()> {
    let service: &TextService = this.self_service();
    if service.active.get()?.get() {
        let _ = deactivate(this);
    }

    service.client_id.get()?.set(tid);
    service.activate_flags.get()?.set(dwflags);
    service.active.get()?.set(true);
    service
        .callback_bridge
        .get()?
        .set(this as *const TextService_Impl);
    service.bind_composition_sink_provider();

    let ui_element_mgr = thread_mgr.cast::<ITfUIElementMgr>().ok();
    let ui_elem = ComObject::new(CandidateUiElement::new(build_ui_element_callbacks(
        &service.callback_bridge,
    )));

    {
        let mut tsf = service.tsf.get()?.borrow_mut();
        tsf.thread_mgr = Some(thread_mgr.clone());
        tsf.ui_element_mgr = ui_element_mgr;
        tsf.candidate_ui_element = Some(ui_elem);
    }

    // Wire CandidateWindow mouse/UIA selection and page navigation callbacks.
    {
        let cand_win = Rc::clone(service.candidate_window.get()?);
        let b_sel = Arc::clone(&service.callback_bridge);
        cand_win.set_selection_callback(move |idx| {
            let _ = invoke_with_bridge(&b_sel, |svc| {
                svc.select_candidate(idx);
            });
        });
        let b_page = Arc::clone(&service.callback_bridge);
        cand_win.set_page_callback(move |next| {
            let _ = invoke_with_bridge(&b_page, |svc| {
                svc.page_candidates(next);
            });
        });
    }

    // Register inline preedit display attribute GUID atom via ITfCategoryMgr.
    if let Ok(cat_mgr) =
        unsafe { CoCreateInstance::<_, ITfCategoryMgr>(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER) }
    {
        if let Ok(atom) = unsafe { cat_mgr.RegisterGUID(&GUID_DISPLAY_ATTRIBUTE) } {
            service.display_attribute_atom.get()?.set(atom);
        }
    }

    // Advise ITfFunctionProvider via ITfSourceSingle.
    if let Ok(source_single) = thread_mgr.cast::<ITfSourceSingle>() {
        let fp: ITfFunctionProvider = this.to_interface();
        if unsafe { source_single.AdviseSingleSink(tid, &ITfFunctionProvider::IID, &fp) }.is_ok() {
            service.function_provider_advised.get()?.set(true);
        }
    }

    // Create hidden STA message window for async backend events & layout updates.
    let msg_hwnd = msg_window::create_message_window(this);
    if let Some(hwnd) = msg_hwnd {
        service
            .msg_hwnd_raw
            .store(hwnd.0 as isize, Ordering::Release);
        service.tsf.get()?.borrow_mut().msg_hwnd = Some(hwnd);
    }

    // Start background IPC worker using the session pipe path (joined before `_module_ref` drops).
    let worker = BackendWorker::start(service.pipe_path.clone(), msg_hwnd);
    worker.request_settings();
    *service.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);

    // Advise ThreadMgrEventSink & ThreadFocusSink.
    if let Ok(source) = thread_mgr.cast::<ITfSource>() {
        let sink: ITfThreadMgrEventSink = this.to_interface();
        if let Ok(cookie) = unsafe { source.AdviseSink(&ITfThreadMgrEventSink::IID, &sink) } {
            service.thread_mgr_cookie.get()?.set(cookie);
        }
        let focus_sink: ITfThreadFocusSink = this.to_interface();
        if let Ok(cookie) = unsafe { source.AdviseSink(&ITfThreadFocusSink::IID, &focus_sink) } {
            service.thread_focus_cookie.get()?.set(cookie);
        }
    }

    // Advise KeyEventSink & register lone-Shift preserved key ({ VK_SHIFT, TF_MOD_ON_KEYUP }).
    if let Ok(km) = thread_mgr.cast::<ITfKeystrokeMgr>() {
        let sink: ITfKeyEventSink = this.to_interface();
        let _ = unsafe { km.AdviseKeyEventSink(tid, &sink, true) };
        register_preserved_key(&km, tid);
    }

    // Advise compartment event sinks and capture original CONVERSIONMODE.
    compartments::advise_compartments(this, thread_mgr);

    // Add language bar item.
    if let Ok(lb) = thread_mgr.cast::<ITfLangBarItemMgr>() {
        let item: ITfLangBarItemButton = this.to_interface();
        let _ = unsafe { lb.AddItem(&item) };
    }

    // Initialize focused context layout sink and per-focus session if one is already focused.
    if let Ok(doc_mgr) = unsafe { thread_mgr.GetFocus() } {
        if let Ok(ctx) = unsafe { doc_mgr.GetTop() } {
            update_text_layout_sink(this, Some(&ctx));
        }
        service.sync_focus_session(Some(&doc_mgr));
    }

    service.notify_langbar_sink();

    if install_crash_dump_handler_tracked() {
        service
            .crash_handler_installed
            .store(true, Ordering::Release);
    }

    Ok(())
}

pub(crate) fn deactivate(this: &TextService_Impl) -> Result<()> {
    let service: &TextService = this.self_service();
    if !service.active.get()?.replace(false) {
        service.client_id.get()?.set(0);
        return Ok(());
    }

    if service.crash_handler_installed.swap(false, Ordering::AcqRel) {
        remove_crash_dump_handler();
    }

    service.callback_bridge.get()?.set(std::ptr::null());
    let tid = service.client_id.get()?.get();

    // Cancel active input, hide candidate UI, and unbind layout sink first.
    service.cancel_input();
    update_text_layout_sink(this, None);

    // Synchronously stop & join worker thread before destroying message window or releasing handles.
    let mut worker_opt = service
        .worker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(w) = worker_opt.as_mut() {
        w.stop();
    }

    // Restore original CONVERSIONMODE and unadvise TSF sinks.
    // Unadvise our compartment sinks FIRST so restoring CONVERSIONMODE does not
    // re-enter `OnChange` and flip `input.ascii_mode` during deactivation.
    let thread_mgr = service.tsf.get()?.borrow().thread_mgr.clone();
    if let Some(tm) = thread_mgr.as_ref() {
        compartments::unadvise_compartments(service, tm);
        compartments::restore_conversion_mode(service, tm, tid);

        if let Ok(km) = tm.cast::<ITfKeystrokeMgr>() {
            unregister_preserved_key(&km);
            let _ = unsafe { km.UnadviseKeyEventSink(tid) };
        }

        if service.function_provider_advised.get()?.replace(false) {
            if let Ok(source_single) = tm.cast::<ITfSourceSingle>() {
                let _ = unsafe {
                    source_single.UnadviseSingleSink(tid, &ITfFunctionProvider::IID)
                };
            }
        }

        if let Ok(lb) = tm.cast::<ITfLangBarItemMgr>() {
            let item: ITfLangBarItemButton = this.to_interface();
            let _ = unsafe { lb.RemoveItem(&item) };
        }

        if let Ok(source) = tm.cast::<ITfSource>() {
            let tm_cookie = service.thread_mgr_cookie.get()?.replace(TF_INVALID_COOKIE);
            if tm_cookie != TF_INVALID_COOKIE {
                let _ = unsafe { source.UnadviseSink(tm_cookie) };
            }
            let focus_cookie = service.thread_focus_cookie.get()?.replace(TF_INVALID_COOKIE);
            if focus_cookie != TF_INVALID_COOKIE {
                let _ = unsafe { source.UnadviseSink(focus_cookie) };
            }
        }
    }

    // End UILess element and destroy self-drawn candidate window.
    service.end_candidate_ui_element();
    {
        let cand_win = Rc::clone(service.candidate_window.get()?);
        cand_win.destroy();
    }

    // Detach composition sink and reset composition state.
    let controller = service.composition.get()?.borrow().clone();
    controller.reset();
    service.unbind_composition_sink();

    // Destroy hidden message window and release TSF references (dropping RefMut before Release).
    service.msg_hwnd_raw.store(0, Ordering::Release);
    let (hwnd, old_handles) = {
        let mut tsf = service.tsf.get()?.borrow_mut();
        let h = tsf.msg_hwnd.take();
        let prev = std::mem::take(&mut *tsf);
        (h, prev)
    };
    drop(old_handles);
    if let Some(h) = hwnd {
        msg_window::destroy_message_window(h);
    }

    if let Ok(ui_cell) = service.ui.get() {
        let mut ui = ui_cell.borrow_mut();
        ui.pending_select = None;
        ui.last_preview = None;
        ui.pending_layout_update = false;
        ui.candidate_hwnd = None;
        ui.last_caret_rect = None;
    }

    service.display_attribute_atom.get()?.set(0);
    service.client_id.get()?.set(0);
    service.activate_flags.get()?.set(0);
    service.shift_combo_used.get()?.set(false);
    Ok(())
}

fn register_preserved_key(km: &ITfKeystrokeMgr, tid: u32) {
    let prekey = TF_PRESERVEDKEY {
        uVKey: VK_SHIFT.0 as u32,
        uModifiers: TF_MOD_ON_KEYUP,
    };
    let desc: Vec<u16> = "LLM IME Chinese/English mode".encode_utf16().collect();
    let _ = unsafe { km.PreserveKey(tid, &GUID_IME_MODE_PRESERVED_KEY, &prekey, &desc) };
}

fn unregister_preserved_key(km: &ITfKeystrokeMgr) {
    let prekey = TF_PRESERVEDKEY {
        uVKey: VK_SHIFT.0 as u32,
        uModifiers: TF_MOD_ON_KEYUP,
    };
    let _ = unsafe { km.UnpreserveKey(&GUID_IME_MODE_PRESERVED_KEY, &prekey) };
}

pub(crate) fn update_text_layout_sink(this: &TextService_Impl, new_ctx: Option<&ITfContext>) {
    let service = this.self_service();
    if let Some(target) = new_ctx {
        let cur_ctx = match (service.tsf.get(), service.text_layout_cookie.get()) {
            (Ok(tsf_cell), Ok(cookie_cell)) if cookie_cell.get() != TF_INVALID_COOKIE => {
                tsf_cell.borrow().text_layout_context.clone()
            }
            _ => None,
        };
        if cur_ctx
            .as_ref()
            .is_some_and(|cur| same_com_object(cur, target))
        {
            if let Ok(tsf_cell) = service.tsf.get() {
                tsf_cell.borrow_mut().focused_context = Some(target.clone());
            }
            return;
        }
    }

    let (old_ctx, old_cookie) = match (service.tsf.get(), service.text_layout_cookie.get()) {
        (Ok(tsf_cell), Ok(cookie_cell)) => {
            let ctx = tsf_cell.borrow_mut().text_layout_context.take();
            let ck = cookie_cell.replace(TF_INVALID_COOKIE);
            (ctx, ck)
        }
        _ => return,
    };

    if let Some(ctx) = old_ctx {
        if old_cookie != TF_INVALID_COOKIE {
            if let Ok(source) = ctx.cast::<ITfSource>() {
                let _ = unsafe { source.UnadviseSink(old_cookie) };
            }
        }
    }

    if let Some(ctx) = new_ctx {
        if let Ok(tsf_cell) = service.tsf.get() {
            let mut tsf = tsf_cell.borrow_mut();
            tsf.focused_context = Some(ctx.clone());
            tsf.text_layout_context = Some(ctx.clone());
        }
        if let Ok(source) = ctx.cast::<ITfSource>() {
            let sink: ITfTextLayoutSink = this.to_interface();
            if let Ok(cookie) = unsafe { source.AdviseSink(&ITfTextLayoutSink::IID, &sink) } {
                if let Ok(cookie_cell) = service.text_layout_cookie.get() {
                    cookie_cell.set(cookie);
                }
            }
        }
    }
}

fn active_composition_context(service: &TextService) -> Option<ITfContext> {
    let ctrl = service.composition.get().ok().map(|c| c.borrow().clone())?;
    if ctrl.has_composition() {
        ctrl.active_context()
    } else {
        None
    }
}

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: InRef<'_, ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, _pdim: InRef<'_, ITfDocumentMgr>) -> Result<()> {
        com_try!({
            self.cancel_input();
            Ok(())
        })
    }

    fn OnSetFocus(
        &self,
        pdimfocus: InRef<'_, ITfDocumentMgr>,
        pdimprevfocus: InRef<'_, ITfDocumentMgr>,
    ) -> Result<()> {
        com_try!({
            self.clear_last_caret_rect();
            let switched_between_distinct_docs =
                match (pdimfocus.as_ref(), pdimprevfocus.as_ref()) {
                    (Some(focus), Some(prev)) => !same_document_mgr(focus, prev),
                    _ => false,
                };
            if switched_between_distinct_docs {
                self.cancel_input();
                let next_ctx = pdimfocus
                    .as_ref()
                    .and_then(|dm| unsafe { dm.GetTop() }.ok());
                update_text_layout_sink(self, next_ctx.as_ref());
            } else {
                self.preserve_input_across_context_change();
                let layout_ctx = active_composition_context(self).or_else(|| {
                    pdimfocus
                        .as_ref()
                        .and_then(|dm| unsafe { dm.GetTop() }.ok())
                });
                update_text_layout_sink(self, layout_ctx.as_ref());
            }
            self.sync_focus_session(pdimfocus.as_ref());
            Ok(())
        })
    }

    fn OnPushContext(&self, pic: InRef<'_, ITfContext>) -> Result<()> {
        com_try!({
            self.clear_last_caret_rect();
            self.preserve_input_across_context_change();
            let layout_ctx =
                active_composition_context(self).or_else(|| pic.as_ref().cloned());
            update_text_layout_sink(self, layout_ctx.as_ref());
            Ok(())
        })
    }

    fn OnPopContext(&self, _pic: InRef<'_, ITfContext>) -> Result<()> {
        com_try!({
            self.clear_last_caret_rect();
            self.preserve_input_across_context_change();
            let layout_ctx = active_composition_context(self).or_else(|| {
                self.tsf
                    .get()
                    .ok()
                    .and_then(|c| c.borrow().thread_mgr.clone())
                    .and_then(|tm| unsafe { tm.GetFocus() }.ok())
                    .and_then(|dm| unsafe { dm.GetTop() }.ok())
            });
            update_text_layout_sink(self, layout_ctx.as_ref());
            Ok(())
        })
    }
}

impl ITfThreadFocusSink_Impl for TextService_Impl {
    fn OnSetThreadFocus(&self) -> Result<()> {
        com_try!({
            self.clear_last_caret_rect();
            let tm = self.tsf.get()?.borrow().thread_mgr.clone();
            let focused_dm = tm
                .as_ref()
                .and_then(|thread_mgr| unsafe { thread_mgr.GetFocus() }.ok());
            let layout_ctx = active_composition_context(self).or_else(|| {
                focused_dm
                    .as_ref()
                    .and_then(|dm| unsafe { dm.GetTop() }.ok())
            });
            if let Some(ctx) = layout_ctx.as_ref() {
                update_text_layout_sink(self, Some(ctx));
            }
            self.sync_focus_session(focused_dm.as_ref());
            let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = guard.as_ref() {
                w.request_settings();
            }
            Ok(())
        })
    }

    fn OnKillThreadFocus(&self) -> Result<()> {
        com_try!({
            self.cancel_input();
            Ok(())
        })
    }
}

impl ITfTextLayoutSink_Impl for TextService_Impl {
    fn OnLayoutChange(
        &self,
        _pic: InRef<'_, ITfContext>,
        lcode: TfLayoutCode,
        _pview: InRef<'_, ITfContextView>,
    ) -> Result<()> {
        com_try!({
            if lcode != TF_LC_CHANGE {
                return Ok(());
            }
            let visible = self
                .candidate_window
                .get()
                .map(|w| w.is_visible())
                .unwrap_or(false);
            if !visible {
                return Ok(());
            }
            let hwnd = {
                if let Ok(ui_cell) = self.ui.get() {
                    ui_cell.borrow_mut().pending_layout_update = true;
                }
                self.tsf.get()?.borrow().msg_hwnd
            };
            if let Some(h) = hwnd {
                unsafe {
                    let _ = PostMessageW(Some(h), WM_CANDIDATE_LAYOUT, WPARAM(0), LPARAM(0));
                }
            }
            Ok(())
        })
    }
}

impl ITfCompositionSink_Impl for TextService_Impl {
    fn OnCompositionTerminated(
        &self,
        ecwrite: u32,
        pcomposition: InRef<'_, ITfComposition>,
    ) -> Result<()> {
        com_try!({
            // Micro-borrow discipline: clone controller and drop RefCell guard before calling into it.
            let controller = self.composition.get()?.borrow().clone();
            let was_ending = controller.is_ending();
            let _ = controller.on_composition_terminated(ecwrite, pcomposition.as_ref());
            if !was_ending {
                if let Ok(input_cell) = self.input.get() {
                    input_cell.borrow_mut().cancel();
                }
                if let Ok(ui_cell) = self.ui.get() {
                    let mut ui = ui_cell.borrow_mut();
                    ui.pending_select = None;
                    ui.last_preview = None;
                }
                self.update_candidate_ui(false);
            }
            Ok(())
        })
    }
}
