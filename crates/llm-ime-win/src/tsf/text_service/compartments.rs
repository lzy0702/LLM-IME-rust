use std::cell::Cell;

use llm_ime_fe_core::{TF_CONVERSIONMODE_NATIVE, conversion_mode_for_ascii};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, ITfCompartmentEventSink, ITfCompartmentEventSink_Impl,
    ITfCompartmentMgr, ITfSource, ITfThreadMgr,
};
use windows_core::{GUID, IUnknownImpl, Interface, Result};

use crate::com_try;
use crate::sta_cell::StaCell;
use crate::tsf::text_service::{TextService, TextService_Impl, TF_INVALID_COOKIE};

pub(crate) fn read_compartment_i4(mgr: &ITfCompartmentMgr, guid: &GUID) -> Option<i32> {
    let comp = unsafe { mgr.GetCompartment(guid) }.ok()?;
    let var = unsafe { comp.GetValue() }.ok()?;
    let vt = unsafe { var.Anonymous.Anonymous.vt };
    if vt == VT_I4 {
        Some(unsafe { var.Anonymous.Anonymous.Anonymous.lVal })
    } else {
        None
    }
}

fn advise_one(
    mgr: &ITfCompartmentMgr,
    guid: &GUID,
    sink: &ITfCompartmentEventSink,
    cookie_cell: &StaCell<Cell<u32>>,
) {
    if let Ok(comp) = unsafe { mgr.GetCompartment(guid) } {
        if let Ok(source) = comp.cast::<ITfSource>() {
            if let Ok(cookie) =
                unsafe { source.AdviseSink(&ITfCompartmentEventSink::IID, sink) }
            {
                if let Ok(c) = cookie_cell.get() {
                    c.set(cookie);
                }
            }
        }
    }
}

fn unadvise_one(mgr: &ITfCompartmentMgr, guid: &GUID, cookie_cell: &StaCell<Cell<u32>>) {
    let cookie = match cookie_cell.get() {
        Ok(c) => c.replace(TF_INVALID_COOKIE),
        Err(_) => return,
    };
    if cookie == TF_INVALID_COOKIE {
        return;
    }
    if let Ok(comp) = unsafe { mgr.GetCompartment(guid) } {
        if let Ok(source) = comp.cast::<ITfSource>() {
            let _ = unsafe { source.UnadviseSink(cookie) };
        }
    }
}

pub(crate) fn advise_compartments(this: &TextService_Impl, thread_mgr: &ITfThreadMgr) {
    let service = this.self_service();
    let mgr = unsafe { thread_mgr.GetGlobalCompartment() }
        .ok()
        .or_else(|| thread_mgr.cast::<ITfCompartmentMgr>().ok());
    if let Some(conv_mgr) = mgr.as_ref() {
        if let Some(orig) =
            read_compartment_i4(conv_mgr, &GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION)
        {
            if let Ok(c) = service.original_conversion_mode.get() {
                c.set(orig);
            }
            if let Ok(h) = service.has_original_conversion_mode.get() {
                h.set(true);
            }
        }
    }

    let Ok(tm_mgr) = thread_mgr.cast::<ITfCompartmentMgr>() else {
        return;
    };
    let sink: ITfCompartmentEventSink = this.to_interface();
    advise_one(
        &tm_mgr,
        &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
        &sink,
        &service.open_close_cookie,
    );
    advise_one(
        &tm_mgr,
        &GUID_COMPARTMENT_KEYBOARD_DISABLED,
        &sink,
        &service.disabled_cookie,
    );
    advise_one(
        &tm_mgr,
        &GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
        &sink,
        &service.conversion_cookie,
    );
    sync_from_compartment(service, &GUID_COMPARTMENT_KEYBOARD_DISABLED);
    sync_from_compartment(service, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE);
}

pub(crate) fn unadvise_compartments(service: &TextService, thread_mgr: &ITfThreadMgr) {
    let Ok(mgr) = thread_mgr.cast::<ITfCompartmentMgr>() else {
        return;
    };
    unadvise_one(
        &mgr,
        &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
        &service.open_close_cookie,
    );
    unadvise_one(
        &mgr,
        &GUID_COMPARTMENT_KEYBOARD_DISABLED,
        &service.disabled_cookie,
    );
    unadvise_one(
        &mgr,
        &GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
        &service.conversion_cookie,
    );
}

pub(crate) fn restore_conversion_mode(
    service: &TextService,
    thread_mgr: &ITfThreadMgr,
    tid: u32,
) {
    let has_orig = service
        .has_original_conversion_mode
        .get()
        .map(|c| c.get())
        .unwrap_or(false);
    if !has_orig {
        return;
    }
    let orig = service
        .original_conversion_mode
        .get()
        .map(|c| c.get())
        .unwrap_or(0);
    let mgr = unsafe { thread_mgr.GetGlobalCompartment() }
        .ok()
        .or_else(|| thread_mgr.cast::<ITfCompartmentMgr>().ok());
    if let Some(mgr) = mgr {
        if let Ok(comp) =
            unsafe { mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION) }
        {
            let var = VARIANT::from(orig);
            let _ = unsafe { comp.SetValue(tid, &var) };
        }
    }
}

pub(crate) fn sync_conversion_mode(service: &TextService, tid: u32, ascii_mode: bool) {
    let tm = service
        .tsf
        .get()
        .ok()
        .and_then(|c| c.borrow().thread_mgr.clone());
    let Some(thread_mgr) = tm else {
        return;
    };
    let mgr = unsafe { thread_mgr.GetGlobalCompartment() }
        .ok()
        .or_else(|| thread_mgr.cast::<ITfCompartmentMgr>().ok());
    let Some(mgr) = mgr else {
        return;
    };
    let current = read_compartment_i4(&mgr, &GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION)
        .unwrap_or(0) as u32;
    let next = conversion_mode_for_ascii(current, ascii_mode);
    if let Ok(comp) = unsafe { mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION) }
    {
        let var = VARIANT::from(next as i32);
        // No RefCell borrow is held across SetValue so synchronous OnChange callbacks cannot panic.
        let _ = unsafe { comp.SetValue(tid, &var) };
    }
}

pub(crate) fn sync_from_compartment(service: &TextService, guid: &GUID) {
    let tm = service
        .tsf
        .get()
        .ok()
        .and_then(|c| c.borrow().thread_mgr.clone());
    let Some(thread_mgr) = tm else {
        return;
    };
    let Ok(mgr) = thread_mgr.cast::<ITfCompartmentMgr>() else {
        return;
    };

    if *guid == GUID_COMPARTMENT_KEYBOARD_DISABLED {
        let disabled = read_compartment_i4(&mgr, guid).unwrap_or(0) != 0;
        if let Ok(c) = service.keyboard_disabled.get() {
            c.set(disabled);
        }
        let open = read_compartment_i4(&mgr, &GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)
            .map(|v| v != 0)
            .unwrap_or(true);
        if let Ok(input_cell) = service.input.get() {
            input_cell.borrow_mut().set_enabled(open && !disabled);
        }
        if disabled {
            service.cancel_input();
        }
    } else if *guid == GUID_COMPARTMENT_KEYBOARD_OPENCLOSE {
        let open = read_compartment_i4(&mgr, guid).map(|v| v != 0).unwrap_or(true);
        let disabled = service
            .keyboard_disabled
            .get()
            .map(|c| c.get())
            .unwrap_or(false);
        if let Ok(input_cell) = service.input.get() {
            input_cell.borrow_mut().set_enabled(open && !disabled);
        }
        if !open {
            service.cancel_input();
        }
        service.notify_langbar_sink();
    } else if *guid == GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION {
        let conv_mgr = unsafe { thread_mgr.GetGlobalCompartment() }
            .ok()
            .unwrap_or(mgr);
        if let Some(mode) = read_compartment_i4(&conv_mgr, guid) {
            let ascii = (mode as u32 & TF_CONVERSIONMODE_NATIVE) == 0;
            if let Ok(input_cell) = service.input.get() {
                input_cell.borrow_mut().set_ascii_mode(ascii);
            }
            if let Ok(ui_cell) = service.ui.get() {
                ui_cell.borrow_mut().langbar_state.ascii_mode = ascii;
            }
            service.notify_langbar_sink();
        }
    }
}

impl ITfCompartmentEventSink_Impl for TextService_Impl {
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn OnChange(&self, rguid: *const GUID) -> Result<()> {
        com_try!({
            if rguid.is_null() {
                return Ok(());
            }
            let guid = unsafe { *rguid };
            sync_from_compartment(self, &guid);
            Ok(())
        })
    }
}
