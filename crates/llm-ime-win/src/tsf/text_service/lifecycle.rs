use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink_Impl, ITfContext, ITfDocumentMgr, ITfKeyEventSink,
    ITfKeystrokeMgr, ITfLangBarItemButton, ITfLangBarItemMgr, ITfSource, ITfTextLayoutSink,
    ITfTextLayoutSink_Impl, ITfThreadFocusSink, ITfThreadFocusSink_Impl, ITfThreadMgr,
    ITfThreadMgrEventSink, ITfThreadMgrEventSink_Impl, TfLayoutCode, TF_PRESERVEDKEY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_SPACE;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows_core::{IUnknownImpl, InRef, Interface, Result};

use crate::com_try;
use crate::ipc::native_lim2::DEFAULT_LIM2_PIPE_NAME;
use crate::ipc::BackendWorker;
use crate::tsf::guids::GUID_IME_MODE_PRESERVED_KEY;
use crate::tsf::text_service::{
    compartments, msg_window, TextService, TextService_Impl, TF_INVALID_COOKIE, WM_CANDIDATE_LAYOUT,
};

const MOD_CONTROL_SHIFT: u32 = 0x0002 | 0x0004; // TF_MOD_CONTROL | TF_MOD_SHIFT

pub(crate) fn activate_ex(
    this: &TextService_Impl,
    thread_mgr: &ITfThreadMgr,
    tid: u32,
    dwflags: u32,
) -> Result<()> {
    let service: &TextService = this.self_service();
    service.client_id.get()?.set(tid);
    service.activate_flags.get()?.set(dwflags);
    service.active.get()?.set(true);

    {
        let mut tsf = service.tsf.get()?.borrow_mut();
        tsf.thread_mgr = Some(thread_mgr.clone());
    }

    // Create hidden STA message window for async backend events & layout updates.
    let msg_hwnd = msg_window::create_message_window();
    if let Some(hwnd) = msg_hwnd {
        service.tsf.get()?.borrow_mut().msg_hwnd = Some(hwnd);
    }

    // Start background full-duplex IPC worker (joined automatically before `_module_ref` drops).
    let worker = BackendWorker::start(DEFAULT_LIM2_PIPE_NAME, msg_hwnd);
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

    // Advise KeyEventSink & register preserved key.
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

    // Initialize focused context layout sink if one is already focused.
    if let Ok(doc_mgr) = unsafe { thread_mgr.GetFocus() } {
        if let Ok(ctx) = unsafe { doc_mgr.GetTop() } {
            update_text_layout_sink(this, Some(&ctx));
        }
    }

    Ok(())
}

pub(crate) fn deactivate(this: &TextService_Impl) -> Result<()> {
    let service: &TextService = this.self_service();
    let tid = service.client_id.get()?.get();

    // Unbind layout sink first.
    update_text_layout_sink(this, None);

    // Restore original CONVERSIONMODE and unadvise compartments.
    let thread_mgr = service.tsf.get()?.borrow().thread_mgr.clone();
    if let Some(tm) = thread_mgr.as_ref() {
        compartments::restore_conversion_mode(service, tm, tid);
        compartments::unadvise_compartments(service, tm);

        if let Ok(km) = tm.cast::<ITfKeystrokeMgr>() {
            unregister_preserved_key(&km);
            let _ = unsafe { km.UnadviseKeyEventSink(tid) };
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

    // Cancel any active composition and detach sink.
    let controller = service.composition.get()?.borrow().clone();
    let _ = controller.cancel(tid);
    service.unbind_composition_sink();

    // Synchronously stop & join worker thread before releasing handles.
    let mut worker_opt = service
        .worker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(w) = worker_opt.as_mut() {
        w.stop();
    }

    // Destroy hidden message window and release TSF references.
    let hwnd = {
        let mut tsf = service.tsf.get()?.borrow_mut();
        tsf.thread_mgr = None;
        tsf.focused_context = None;
        tsf.text_layout_context = None;
        tsf.langbar_item_sink = None;
        tsf.msg_hwnd.take()
    };
    if let Some(h) = hwnd {
        msg_window::destroy_message_window(h);
    }

    if let Ok(ui_cell) = service.ui.get() {
        let mut ui = ui_cell.borrow_mut();
        ui.pending_select = None;
        ui.last_preview = None;
        ui.pending_layout_update = false;
    }

    service.active.get()?.set(false);
    Ok(())
}

fn register_preserved_key(km: &ITfKeystrokeMgr, tid: u32) {
    let prekey = TF_PRESERVEDKEY {
        uVKey: VK_SPACE.0 as u32,
        uModifiers: MOD_CONTROL_SHIFT,
    };
    let desc: Vec<u16> = "Toggle LLM IME".encode_utf16().collect();
    let _ = unsafe { km.PreserveKey(tid, &GUID_IME_MODE_PRESERVED_KEY, &prekey, &desc) };
}

fn unregister_preserved_key(km: &ITfKeystrokeMgr) {
    let prekey = TF_PRESERVEDKEY {
        uVKey: VK_SPACE.0 as u32,
        uModifiers: MOD_CONTROL_SHIFT,
    };
    let _ = unsafe { km.UnpreserveKey(&GUID_IME_MODE_PRESERVED_KEY, &prekey) };
}

pub(crate) fn update_text_layout_sink(this: &TextService_Impl, new_ctx: Option<&ITfContext>) {
    let service = this.self_service();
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

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: InRef<'_, ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, _pdim: InRef<'_, ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }

    fn OnSetFocus(
        &self,
        pdimfocus: InRef<'_, ITfDocumentMgr>,
        _pdimprevfocus: InRef<'_, ITfDocumentMgr>,
    ) -> Result<()> {
        com_try!({
            let next_ctx = pdimfocus
                .as_ref()
                .and_then(|dm| unsafe { dm.GetTop() }.ok());
            update_text_layout_sink(self, next_ctx.as_ref());

            let preserve = self
                .ui
                .get()
                .map(|c| c.borrow().preserve_input_across_context_change)
                .unwrap_or(true);
            if !preserve {
                let cid = self.client_id.get()?.get();
                let ctrl = self.composition.get()?.borrow().clone();
                let _ = ctrl.cancel(cid);
                self.input.get()?.borrow_mut().cancel();
            }
            Ok(())
        })
    }

    fn OnPushContext(&self, pic: InRef<'_, ITfContext>) -> Result<()> {
        com_try!({
            update_text_layout_sink(self, pic.as_ref());
            Ok(())
        })
    }

    fn OnPopContext(&self, _pic: InRef<'_, ITfContext>) -> Result<()> {
        Ok(())
    }
}

impl ITfThreadFocusSink_Impl for TextService_Impl {
    fn OnSetThreadFocus(&self) -> Result<()> {
        com_try!({
            let tm = self.tsf.get()?.borrow().thread_mgr.clone();
            if let Some(thread_mgr) = tm {
                if let Ok(dm) = unsafe { thread_mgr.GetFocus() } {
                    if let Ok(ctx) = unsafe { dm.GetTop() } {
                        update_text_layout_sink(self, Some(&ctx));
                    }
                }
            }
            Ok(())
        })
    }

    fn OnKillThreadFocus(&self) -> Result<()> {
        com_try!({
            let preserve = self
                .ui
                .get()
                .map(|c| c.borrow().preserve_input_across_context_change)
                .unwrap_or(true);
            if !preserve {
                let cid = self.client_id.get()?.get();
                let ctrl = self.composition.get()?.borrow().clone();
                let _ = ctrl.cancel(cid);
                self.input.get()?.borrow_mut().cancel();
            }
            Ok(())
        })
    }
}

impl ITfTextLayoutSink_Impl for TextService_Impl {
    fn OnLayoutChange(
        &self,
        _pic: InRef<'_, ITfContext>,
        _lcode: TfLayoutCode,
        _pview: InRef<'_, windows::Win32::UI::TextServices::ITfContextView>,
    ) -> Result<()> {
        com_try!({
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
            }
            Ok(())
        })
    }
}
