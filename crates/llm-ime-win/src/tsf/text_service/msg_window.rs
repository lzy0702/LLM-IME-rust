use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, DestroyWindow};

use crate::tsf::text_service::WM_CANDIDATE_LAYOUT;
use crate::wndproc_try;

/// Placeholder hidden message-window creation hook for Stage 1C-2/1D.
pub(crate) fn create_message_window() -> Option<HWND> {
    None
}

pub(crate) fn destroy_message_window(hwnd: HWND) {
    if !hwnd.is_invalid() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

#[allow(dead_code)]
pub(crate) unsafe extern "system" fn message_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    wndproc_try!(
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        {
            if msg == WM_CANDIDATE_LAYOUT {
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    )
}
