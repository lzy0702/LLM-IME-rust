#![allow(clippy::collapsible_if)]

use std::cell::RefCell;

use llm_ime_fe_core::{limit_work_area_for_input_pane, RectI};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfContext, ITfContextView, ITfEditSession, ITfEditSession_Impl, ITfRange,
    TF_DEFAULT_SELECTION, TF_ES_READ, TF_ES_SYNC, TF_SELECTION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetAncestor, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo,
    GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId, IsWindow, IsWindowVisible, GA_ROOT,
    GA_ROOTOWNER, GUITHREADINFO, SM_CXSCREEN, SM_CYSCREEN,
};
use windows_core::{implement, w, BOOL, Result};

use crate::com_try;
use crate::sta_cell::StaCell;
use crate::ui::candidate_window::CANDIDATE_WINDOW_CLASS;

/// Result of resolving the active caret / composition anchor rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaretResolution {
    pub rect: RectI,
    pub host_hwnd: Option<HWND>,
    /// `true` only when resolved from a live caret source (Tier 1 `GetTextExt` or
    /// Tier 3 `GetGUIThreadInfo`); `false` for Tier 2 `last_caret` or Tier 4 center fallback.
    pub from_live_caret: bool,
}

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

/// Normalizes a Win32 caret or text-extent `RECT`, expanding 0-width vertical caret lines
/// (`bottom > top && right == left`, common in Chromium/Electron `TSFTextStore` and collapsed
/// TSF selections) to `1px` width while still rejecting degenerate `{0, 0, 0, 0}` or inverted rects.
pub fn normalize_caret_rect(raw: RECT) -> Option<RectI> {
    if raw.bottom <= raw.top || raw.right < raw.left {
        return None;
    }
    let right = if raw.right == raw.left {
        raw.left.saturating_add(1)
    } else {
        raw.right
    };
    let r = RectI {
        left: raw.left,
        top: raw.top,
        right,
        bottom: raw.bottom,
    };
    if rect_is_valid(r) { Some(r) } else { None }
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

fn is_candidate_window_hwnd(hwnd: HWND, candidate_hwnd: HWND) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    if !candidate_hwnd.is_invalid() && hwnd == candidate_hwnd {
        return true;
    }
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        let mut class_buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut class_buf) } as usize;
        if len > 0
            && class_buf[..len]
                .iter()
                .copied()
                .eq(CANDIDATE_WINDOW_CLASS.encode_utf16())
        {
            return true;
        }
    }
    false
}

fn non_candidate(hwnd: HWND, candidate_hwnd: HWND) -> Option<HWND> {
    if hwnd.is_invalid() || is_candidate_window_hwnd(hwnd, candidate_hwnd) {
        None
    } else {
        Some(hwnd)
    }
}

/// Returns `true` only when `hwnd` is a live window owned by the current process.
pub fn is_same_process_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid != 0 && pid == unsafe { GetCurrentProcessId() }
}

fn resolve_host_window(view_hwnd: Option<HWND>, candidate_hwnd: HWND) -> Option<HWND> {
    let focused = unsafe { GetFocus() };
    if let Some(h) = non_candidate(focused, candidate_hwnd) {
        if unsafe { IsWindow(Some(h)) }.as_bool() {
            return Some(h);
        }
    }
    if let Some(vh) = view_hwnd {
        if let Some(h) = non_candidate(vh, candidate_hwnd) {
            return Some(h);
        }
    }
    let fg = unsafe { GetForegroundWindow() };
    if !fg.is_invalid() && unsafe { IsWindow(Some(fg)) }.as_bool() {
        let root = unsafe { GetAncestor(fg, GA_ROOTOWNER) };
        let candidate =
            non_candidate(root, candidate_hwnd).or_else(|| non_candidate(fg, candidate_hwnd));
        if let Some(h) = candidate {
            if is_same_process_window(h) {
                return Some(h);
            }
        }
    }
    None
}

fn caret_overlaps_window(candidate: RectI, check_hwnd: Option<HWND>) -> bool {
    let Some(h) = check_hwnd else {
        return true;
    };
    if h.is_invalid() || !unsafe { IsWindow(Some(h)) }.as_bool() {
        return true;
    }
    let target = {
        let root = unsafe { GetAncestor(h, GA_ROOT) };
        if !root.is_invalid() && unsafe { IsWindow(Some(root)) }.as_bool() {
            root
        } else {
            h
        }
    };
    let mut hrc = RECT::default();
    if unsafe { GetWindowRect(target, &mut hrc) }.is_err() {
        return true;
    }
    // Ignore tiny hidden focus-proxy HWNDs (<= 2x2 px) used by some GUI toolkits.
    if (hrc.right - hrc.left) <= 2 || (hrc.bottom - hrc.top) <= 2 {
        return true;
    }
    // Allow an 8px border tolerance so 1px carets right on a frameless/client edge are kept.
    const EDGE_SLACK: i32 = 8;
    candidate.left <= hrc.right.saturating_add(EDGE_SLACK)
        && candidate.right >= hrc.left.saturating_sub(EDGE_SLACK)
        && candidate.top <= hrc.bottom.saturating_add(EDGE_SLACK)
        && candidate.bottom >= hrc.top.saturating_sub(EDGE_SLACK)
}

fn try_range_text_ext(
    view: &ITfContextView,
    ec: u32,
    range: &ITfRange,
    containment_hwnd: Option<HWND>,
) -> Option<RectI> {
    let mut rect = RECT::default();
    let mut clipped = BOOL::default();
    let hr = unsafe { view.GetTextExt(ec, range, &mut rect, &mut clipped) };
    if hr.is_err() || clipped.as_bool() {
        return None;
    }
    let candidate = normalize_caret_rect(rect)?;
    if caret_overlaps_window(candidate, containment_hwnd) {
        Some(candidate)
    } else {
        None
    }
}

fn query_gui_thread_caret(candidate_hwnd: HWND) -> Option<RectI> {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let cur_tid = unsafe { GetCurrentThreadId() };
    let ok_cur = unsafe { GetGUIThreadInfo(cur_tid, &mut info) }.is_ok()
        && !info.hwndCaret.is_invalid();
    if !ok_cur {
        info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(0, &mut info) }.is_err() {
            return None;
        }
    }
    let hwnd_caret = non_candidate(info.hwndCaret, candidate_hwnd)?;
    // Never accept a Win32 caret belonging to a foreign process when falling back
    // via `GetGUIThreadInfo(0)` during cross-process focus transitions.
    if !is_same_process_window(hwnd_caret) {
        return None;
    }
    if info.rcCaret.bottom <= info.rcCaret.top || info.rcCaret.right < info.rcCaret.left {
        return None;
    }
    let right_client = info.rcCaret.right.max(info.rcCaret.left.saturating_add(1));
    let mut tl = POINT {
        x: info.rcCaret.left,
        y: info.rcCaret.top,
    };
    let mut br = POINT {
        x: right_client,
        y: info.rcCaret.bottom,
    };
    if !unsafe { ClientToScreen(hwnd_caret, &mut tl) }.as_bool()
        || !unsafe { ClientToScreen(hwnd_caret, &mut br) }.as_bool()
    {
        return None;
    }
    let screen_rc = RectI {
        left: tl.x,
        top: tl.y,
        right: br.x.max(tl.x.saturating_add(1)),
        bottom: br.y.max(tl.y.saturating_add(1)),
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
        Some(h) if !h.is_invalid() && unsafe { IsWindow(Some(h)) }.as_bool() => unsafe {
            MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST)
        },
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

/// Synchronous read-only TSF edit session that extracts the active composition's
/// (or selection's) screen bounding box via `ITfContextView::GetTextExt`.
#[implement(ITfEditSession, Agile = false)]
pub struct CaretEditSession {
    context: StaCell<ITfContext>,
    composition: StaCell<Option<ITfComposition>>,
    candidate_hwnd: StaCell<HWND>,
    text_ext: StaCell<RefCell<Option<RectI>>>,
    host_hwnd: StaCell<RefCell<Option<HWND>>>,
}

impl CaretEditSession {
    pub fn new(context: ITfContext, candidate_hwnd: HWND) -> Self {
        Self::with_composition(context, None, candidate_hwnd)
    }

    pub fn with_composition(
        context: ITfContext,
        composition: Option<ITfComposition>,
        candidate_hwnd: HWND,
    ) -> Self {
        Self {
            context: StaCell::new(context),
            composition: StaCell::new(composition),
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
            let composition = self.composition.get()?.clone();
            let candidate_hwnd = *self.candidate_hwnd.get()?;
            let view = unsafe { context.GetActiveView() }?;
            let view_hwnd = unsafe { view.GetWnd() }.ok();

            if view_hwnd.is_some_and(|vh| is_candidate_window_hwnd(vh, candidate_hwnd)) {
                *self.host_hwnd.get()?.borrow_mut() = resolve_host_window(None, candidate_hwnd);
                return Ok(());
            }

            let host = resolve_host_window(view_hwnd, candidate_hwnd);
            *self.host_hwnd.get()?.borrow_mut() = host;

            // Validate `GetTextExt` against the TSF view's own HWND (or current-thread focus),
            // never against an unrelated foreground window from another process.
            let containment_hwnd = view_hwnd
                .and_then(|vh| non_candidate(vh, candidate_hwnd))
                .or_else(|| non_candidate(unsafe { GetFocus() }, candidate_hwnd));

            // 1. Prefer the active `ITfComposition` range first (matches C++ `candidate_position.cpp`),
            // because `CompositionController::set_caret` collapses `GetSelection` to `TF_ANCHOR_END`.
            if let Some(comp) = composition.as_ref() {
                if let Ok(comp_range) = unsafe { comp.GetRange() } {
                    if let Some(ext) = try_range_text_ext(&view, ec, &comp_range, containment_hwnd)
                    {
                        *self.text_ext.get()?.borrow_mut() = Some(ext);
                        return Ok(());
                    }
                }
            }

            // 2. Fall back to `ITfContext::GetSelection(TF_DEFAULT_SELECTION)` (0-width normalized).
            let mut selections = [TF_SELECTION::default()];
            let mut fetched = 0u32;
            let got_sel = unsafe {
                context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut selections, &mut fetched)
            };
            let range = (*selections[0].range).clone();
            // Explicitly drop the ManuallyDrop<Option<ITfRange>> inside TF_SELECTION.
            unsafe {
                std::mem::ManuallyDrop::drop(&mut selections[0].range);
            }
            if got_sel.is_ok() && fetched > 0 {
                if let Some(sel_range) = range {
                    if let Some(ext) = try_range_text_ext(&view, ec, &sel_range, containment_hwnd) {
                        *self.text_ext.get()?.borrow_mut() = Some(ext);
                    }
                }
            }
            Ok(())
        })
    }
}

/// Resolves the caret rectangle with optional active `ITfComposition` awareness,
/// returning `from_live_caret = true` only when Tier 1 (`GetTextExt`) or Tier 3
/// (`GetGUIThreadInfo`) succeeded so callers never cache Tier-4 window-center fallbacks.
pub fn resolve_caret_rect_with_composition(
    context: &ITfContext,
    composition: Option<&ITfComposition>,
    client_id: u32,
    last_caret: Option<RectI>,
    candidate_hwnd: HWND,
) -> CaretResolution {
    let session_obj = windows_core::ComObject::new(CaretEditSession::with_composition(
        context.clone(),
        composition.cloned(),
        candidate_hwnd,
    ));
    let session: ITfEditSession = session_obj.to_interface();
    let _ = unsafe { context.RequestEditSession(client_id, &session, TF_ES_READ | TF_ES_SYNC) };
    let (raw_text_ext, session_host) = session_obj.take_result();
    let text_ext = raw_text_ext.filter(|r| rect_is_valid(*r));
    let valid_last_caret = last_caret.filter(|r| rect_is_valid(*r));
    let host_hwnd = session_host.or_else(|| resolve_host_window(None, candidate_hwnd));

    let gui_caret = if text_ext.is_none() && valid_last_caret.is_none() {
        query_gui_thread_caret(candidate_hwnd).filter(|r| rect_is_valid(*r))
    } else {
        None
    };

    let host_rect = host_hwnd.and_then(|h| {
        if h.is_invalid() || !unsafe { IsWindow(Some(h)) }.as_bool() {
            return None;
        }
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

    let fallback_pt = match text_ext.or(valid_last_caret).or(gui_caret).or(host_rect) {
        Some(r) => POINT {
            x: r.left,
            y: r.top,
        },
        None => POINT::default(),
    };
    let work_area = monitor_work_area_for(host_hwnd, fallback_pt);
    let from_live_caret = text_ext.is_some() || gui_caret.is_some();
    let chosen = select_caret_tier(text_ext, valid_last_caret, gui_caret, host_rect, work_area);
    CaretResolution {
        rect: chosen,
        host_hwnd,
        from_live_caret,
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
    let res =
        resolve_caret_rect_with_composition(context, None, client_id, last_caret, candidate_hwnd);
    (res.rect, res.host_hwnd)
}
