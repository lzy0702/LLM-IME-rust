use std::ffi::c_void;

use windows::Win32::Foundation::{HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleExW;
use windows::Win32::UI::TextServices::ITfTextInputProcessorEx;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HWND_MESSAGE, RegisterClassExW, SetWindowLongPtrW, WINDOW_LONG_PTR_INDEX,
    WM_NCCREATE, WM_NCDESTROY, WNDCLASSEXW, WS_POPUP,
};
use windows_core::{IUnknownImpl, PCWSTR, w};

use crate::dll_state::dll_instance;
use crate::ipc::WM_BACKEND_RESULT;
use crate::tsf::text_service::{TextService_Impl, WM_CANDIDATE_LAYOUT};
use crate::wndproc_try;

const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;

#[cfg(target_pointer_width = "64")]
#[inline]
unsafe fn set_window_long_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: isize) -> isize {
    unsafe { SetWindowLongPtrW(hwnd, index, value) }
}

#[cfg(target_pointer_width = "32")]
#[inline]
unsafe fn set_window_long_ptr(hwnd: HWND, index: WINDOW_LONG_PTR_INDEX, value: isize) -> isize {
    unsafe { SetWindowLongPtrW(hwnd, index, value as i32) as isize }
}

fn resolve_module_hinstance() -> Option<HINSTANCE> {
    let cached = dll_instance();
    if !cached.is_invalid() && !cached.0.is_null() {
        return Some(HINSTANCE(cached.0));
    }
    let mut module = HMODULE::default();
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(message_wnd_proc as *const () as *const u16),
            &mut module,
        )
    };
    if ok.is_ok() && !module.is_invalid() {
        Some(HINSTANCE(module.0))
    } else {
        None
    }
}

/// Registers `LlmImeBackendWindow` and creates a per-activation `HWND_MESSAGE`
/// window bound to `this` (`*const TextService_Impl`) via `GWLP_USERDATA`
/// (cleanly unlinked on `destroy_message_window` / `WM_NCDESTROY` / `TextService::drop`).
pub(crate) fn create_message_window(this: &TextService_Impl) -> Option<HWND> {
    let hinstance = resolve_module_hinstance()?;
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(message_wnd_proc),
        hInstance: hinstance,
        lpszClassName: w!("LlmImeBackendWindow"),
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        let err = unsafe { windows::Win32::Foundation::GetLastError() };
        if err.0 != ERROR_CLASS_ALREADY_EXISTS {
            return None;
        }
    }

    let service_ptr = (this as *const TextService_Impl).cast::<c_void>();
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("LlmImeBackendWindow"),
            w!("LLM IME backend"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            Some(service_ptr),
        )
    }
    .ok()?;
    if hwnd.is_invalid() { None } else { Some(hwnd) }
}

/// Unlinks `GWLP_USERDATA` immediately (safe even across threads before `TextService`
/// memory is freed) without destroying the `HWND`.
pub(crate) fn unlink_message_window(hwnd: HWND) {
    if !hwnd.is_invalid() && !hwnd.0.is_null() {
        unsafe {
            set_window_long_ptr(hwnd, GWLP_USERDATA, 0);
        }
    }
}

/// Unlinks `GWLP_USERDATA` and destroys the STA `HWND_MESSAGE` window.
pub(crate) fn destroy_message_window(hwnd: HWND) {
    if !hwnd.is_invalid() && !hwnd.0.is_null() {
        unlink_message_window(hwnd);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

pub(crate) unsafe extern "system" fn message_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    wndproc_try!(
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        {
            if msg == WM_NCCREATE {
                let cs = lparam.0 as *const CREATESTRUCTW;
                if !cs.is_null() {
                    let raw = unsafe { (*cs).lpCreateParams as isize };
                    unsafe {
                        set_window_long_ptr(hwnd, GWLP_USERDATA, raw);
                    }
                }
            }
            let ptr =
                unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TextService_Impl };
            if !ptr.is_null() {
                if msg == WM_BACKEND_RESULT {
                    let _keep_alive: ITfTextInputProcessorEx = unsafe { (&*ptr).to_interface() };
                    let impl_ref = unsafe { &*ptr };
                    impl_ref.drain_worker_events();
                    return LRESULT(0);
                }
                if msg == WM_CANDIDATE_LAYOUT {
                    let _keep_alive: ITfTextInputProcessorEx = unsafe { (&*ptr).to_interface() };
                    let impl_ref = unsafe { &*ptr };
                    impl_ref.on_candidate_layout_message();
                    return LRESULT(0);
                }
            }
            if msg == WM_NCDESTROY {
                unsafe {
                    set_window_long_ptr(hwnd, GWLP_USERDATA, 0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    )
}
