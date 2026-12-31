#![allow(clippy::collapsible_if)]

use std::cell::RefCell;

use llm_ime_fe_core::{limit_work_area_for_input_pane, RectI};
use windows::Win32::Foundation::{E_FAIL, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::TextServices::{
    ITfContext, ITfEditSession, ITfEditSession_Impl, TF_DEFAULT_SELECTION, TF_ES_READ, TF_ES_SYNC,
    TF_SELECTION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics,
    GetWindowRect, IsWindowVisible, GA_ROOTOWNER, GUITHREADINFO, SM_CXSCREEN, SM_CYSCREEN,
};
use windows_core::{implement, w, BOOL, Result};

use crate::com_try;
use crate::sta_cell::StaCell;

fn rect_is_valid(r: RectI) -> bool {
    r.right > r.left && r.bottom > r.top
}

fn rect_from_win32(r: RECT) -> RectI {
    RectI {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn rect_center(r: RectI) -> RectI {
    let cx = r.left + (r.right - r.left) / 2;
    let cy = r.top + (r.bottom - r.top) / 2;
    RectI {
        left: cx,
        top: cy,
        right: cx + 1,
        bottom: cy + 1,
    }
}

/// Pure 4-tier caret selection helper:
/// 1. Valid `ITfContextView::GetTextExt`
/// 2. `last_caret`
/// 3. `GetGUIThreadInfo` caret rect (in screen coordinates)
/// 4. Host window center, or monitor work-area center.
pub fn select_caret_tier(
    text_ext: Option<RectI>,
    last_caret: Option<RectI>,
    gui_caret: Option<RectI>,
    host_rect: Option<RectI>,
    work_area: RectI,
) -> RectI {
    if let Some(r) = text_ext {
        if rect_is_valid(r) {
            return r;
        }
    }
    if let Some(r) = last_caret {
        if rect_is_valid(r) {
            return r;
        }
    }
    if let Some(r) = gui_caret {
        if rect_is_valid(r) {
            return r;
        }
    }
    if let Some(r) = host_rect {
        if rect_is_valid(r) {
            return rect_center(r);
        }
    }
    rect_center(work_area)
}

/// Queries the visible Windows touch keyboard (`IPTip_Main_Window`) rectangle if shown.
pub fn get_input_pane_rect() -> Option<RectI> {
    let pane = unsafe { FindWindowW(w!("IPTip_Main_Window"), None) }.ok()?;
    if pane.is_invalid() || !unsafe { IsWindowVisible(pane) }.as_bool() {
        return None;
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(pane, &mut rc) }.is_err() {
        return None;
    }
    Some(rect_from_win32(rc))
}

fn non_candidate(hwnd: HWND, candidate_hwnd: HWND) -> Option<HWND> {
    if hwnd.is_invalid() || (!candidate_hwnd.is_invalid() && hwnd == candidate_hwnd) {
        None
    } else {
        Some(hwnd)
    }
}

fn resolve_host_window(view_hwnd: Option<HWND>, candidate_hwnd: HWND) -> Option<HWND> {
    let focused = unsafe { GetFocus() };
    if let Some(h) = non_candidate(focused, candidate_hwnd) {
        return Some(h);
    }
    if let Some(vh) = view_hwnd {
        if let Some(h) = non_candidate(vh, candidate_hwnd) {
            return Some(h);
        }
    }
    let fg = unsafe { GetForegroundWindow() };
    if !fg.is_invalid() {
        let root = unsafe { GetAncestor(fg, GA_ROOTOWNER) };
        if let Some(h) = non_candidate(root, candidate_hwnd) {
            return Some(h);
        }
    }
    None
}

fn query_gui_thread_caret(candidate_hwnd: HWND) -> Option<RectI> {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetGUIThreadInfo(0, &mut info) }.is_err() {
        return None;
    }
    let hwnd_caret = non_candidate(info.hwndCaret, candidate_hwnd)?;
    let rc = rect_from_win32(info.rcCaret);
    if !rect_is_valid(rc) {
        return None;
    }
    let mut tl = POINT {
        x: rc.left,
        y: rc.top,
    };
    let mut br = POINT {
        x: rc.right,
        y: rc.bottom,
    };
    if !unsafe { ClientToScreen(hwnd_caret, &mut tl) }.as_bool()
        || !unsafe { ClientToScreen(hwnd_caret, &mut br) }.as_bool()
    {
        return None;
    }
    let screen_rc = RectI {
        left: tl.x,
        top: tl.y,
        right: br.x,
        bottom: br.y,
    };
    if rect_is_valid(screen_rc) {
        Some(screen_rc)
    } else {
        None
    }
}

fn monitor_work_area_for(host_hwnd: Option<HWND>, fallback_pt: POINT) -> RectI {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = match host_hwnd {
        Some(h) if !h.is_invalid() => unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) },
        _ => unsafe { MonitorFromPoint(fallback_pt, MONITOR_DEFAULTTONEAREST) },
    };
    let base = if !monitor.is_invalid() && unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        rect_from_win32(mi.rcWork)
    } else {
        RectI {
            left: 0,
            top: 0,
            right: unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1),
            bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1),
        }
    };
    match get_input_pane_rect() {
        Some(pane) => limit_work_area_for_input_pane(base, pane),
        None => base,
    }
}

/// Synchronous read-only TSF edit session that extracts the active selection's
/// screen bounding box via `ITfContextView::GetTextExt`.
#[implement(ITfEditSession, Agile = false)]
pub struct CaretEditSession {
    context: StaCell<ITfContext>,
    candidate_hwnd: StaCell<HWND>,
    text_ext: StaCell<RefCell<Option<RectI>>>,
    host_hwnd: StaCell<RefCell<Option<HWND>>>,
}

impl CaretEditSession {
    pub fn new(context: ITfContext, candidate_hwnd: HWND) -> Self {
        Self {
            context: StaCell::new(context),
            candidate_hwnd: StaCell::new(candidate_hwnd),
            text_ext: StaCell::new(RefCell::new(None)),
            host_hwnd: StaCell::new(RefCell::new(None)),
        }
    }

    pub fn take_result(&self) -> (Option<RectI>, Option<HWND>) {
        let ext = self
            .text_ext
            .get()
            .ok()
            .and_then(|c| c.borrow_mut().take());
        let host = self
            .host_hwnd
            .get()
            .ok()
            .and_then(|c| c.borrow_mut().take());
        (ext, host)
    }
}

impl ITfEditSession_Impl for CaretEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        com_try!({
            let context = self.context.get()?.clone();
            let candidate_hwnd = *self.candidate_hwnd.get()?;
            let view = unsafe { context.GetActiveView() }?;
            let view_hwnd = unsafe { view.GetWnd() }.ok();
            let host = resolve_host_window(view_hwnd, candidate_hwnd);
            *self.host_hwnd.get()?.borrow_mut() = host;

            let mut selections = [TF_SELECTION::default()];
            let mut fetched = 0u32;
            let got_sel = unsafe {
                context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut selections, &mut fetched)
            };
            if got_sel.is_err() || fetched == 0 {
                return Err(windows_core::Error::from_hresult(E_FAIL));
            }

            let range = (*selections[0].range).clone();
            // Explicitly drop the ManuallyDrop<Option<ITfRange>> inside TF_SELECTION.
            unsafe {
                std::mem::ManuallyDrop::drop(&mut selections[0].range);
            }
            let Some(range) = range else {
                return Err(windows_core::Error::from_hresult(E_FAIL));
            };

            let mut rect = RECT::default();
            let mut clipped = BOOL::default();
            let hr = unsafe { view.GetTextExt(ec, &range, &mut rect, &mut clipped) };
            if hr.is_ok() && !clipped.as_bool() {
                let candidate = rect_from_win32(rect);
                if rect_is_valid(candidate) {
                    let contained = if let Some(h) = host {
                        let mut hrc = RECT::default();
                        if unsafe { GetWindowRect(h, &mut hrc) }.is_ok()
                            && rect_is_valid(rect_from_win32(hrc))
                        {
                            candidate.left < hrc.right
                                && candidate.right > hrc.left
                                && candidate.top < hrc.bottom
                                && candidate.bottom > hrc.top
                        } else {
                            true
                        }
                    } else {
                        true
                    };
                    if contained {
                        *self.text_ext.get()?.borrow_mut() = Some(candidate);
                    }
                }
            }
            Ok(())
        })
    }
}

/// Resolves the caret rectangle using the 4-tier fallback chain and applies
/// visible `IPTip_Main_Window` work-area avoidance.
pub fn resolve_caret_rect(
    context: &ITfContext,
    client_id: u32,
    last_caret: Option<RectI>,
    candidate_hwnd: HWND,
) -> (RectI, Option<HWND>) {
    let session_obj = windows_core::ComObject::new(CaretEditSession::new(
        context.clone(),
        candidate_hwnd,
    ));
    let session: ITfEditSession = session_obj.to_interface();
    let _ = unsafe { context.RequestEditSession(client_id, &session, TF_ES_READ | TF_ES_SYNC) };
    let (text_ext, session_host) = session_obj.take_result();
    let host_hwnd = session_host.or_else(|| resolve_host_window(None, candidate_hwnd));

    let gui_caret = if text_ext.is_none() && last_caret.filter(|r| rect_is_valid(*r)).is_none() {
        query_gui_thread_caret(candidate_hwnd)
    } else {
        None
    };

    let host_rect = host_hwnd.and_then(|h| {
        let mut rc = RECT::default();
        if unsafe { GetWindowRect(h, &mut rc) }.is_ok() {
            let r = rect_from_win32(rc);
            if rect_is_valid(r) {
                Some(r)
            } else {
                None
            }
        } else {
            None
        }
    });

    let fallback_pt = match last_caret.or(host_rect) {
        Some(r) => POINT {
            x: r.left,
            y: r.top,
        },
        None => POINT::default(),
    };
    let work_area = monitor_work_area_for(host_hwnd, fallback_pt);
    let chosen = select_caret_tier(text_ext, last_caret, gui_caret, host_rect, work_area);
    (chosen, host_hwnd)
}
