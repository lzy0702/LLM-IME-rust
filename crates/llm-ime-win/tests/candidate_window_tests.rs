#![cfg(windows)]

#[path = "common/mock_tsf.rs"]
mod mock_tsf;

use std::cell::Cell;
use std::rc::Rc;

use llm_ime_fe_core::{
    limit_work_area_for_input_pane, CandidateLayoutMode, CandidateWindowContent,
    CandidateWindowItem, CandidateWindowStatus, RectI,
};
use llm_ime_win::tsf::composition::CompositionController;
use llm_ime_win::ui::candidate_window::{
    colors_for_theme, is_dark_color, CandidateWindow, CANDIDATE_WINDOW_CLASS,
};
use llm_ime_win::ui::caret_position::{
    is_same_process_window, normalize_caret_rect, resolve_caret_rect,
    resolve_caret_rect_with_composition, select_caret_tier,
};
use mock_tsf::MockTsfHost;
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, LPARAM, RECT, S_OK, WPARAM};
use windows::Win32::UI::TextServices::TF_E_NOLAYOUT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetDesktopWindow, GetWindowLongPtrW, SendMessageW, EVENT_OBJECT_IME_CHANGE,
    EVENT_OBJECT_IME_HIDE, EVENT_OBJECT_IME_SHOW, GWL_EXSTYLE, MA_NOACTIVATE, WM_DPICHANGED,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST,
};

fn sample_content(mode: CandidateLayoutMode, count: usize) -> CandidateWindowContent {
    let items = (0..count)
        .map(|i| CandidateWindowItem {
            candidate_index: i,
            number: (i + 1) as u32,
            word: format!("候选{}", i + 1),
        })
        .collect();
    CandidateWindowContent {
        preedit: "nihao".to_string(),
        items,
        selected_index: 0,
        page_index: 0,
        page_count: if count > 5 { 2 } else { 1 },
        page_size: 9,
        total_count: count,
        font_size: 16.0,
        layout_mode: mode,
        status: CandidateWindowStatus::Ready,
    }
}

fn make_lparam_point(x: i16, y: i16) -> LPARAM {
    let lo = (x as u16) as usize;
    let hi = ((y as u16) as usize) << 16;
    LPARAM((lo | hi) as isize)
}

#[test]
fn hidden_window_creation_and_noactivate_styles() {
    let win = CandidateWindow::new();
    win.create(None).expect("CandidateWindow::create failed");
    let hwnd = win.hwnd().expect("hwnd should be present after create");
    assert!(!hwnd.is_invalid());
    assert!(!win.is_visible());

    let mut class_buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut class_buf) } as usize;
    let class_name = String::from_utf16_lossy(&class_buf[..len]);
    assert_eq!(class_name, CANDIDATE_WINDOW_CLASS);

    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    assert_ne!(ex_style & WS_EX_NOACTIVATE.0, 0);
    assert_ne!(ex_style & WS_EX_TOOLWINDOW.0, 0);
    assert_ne!(ex_style & WS_EX_TOPMOST.0, 0);

    let activate_res = unsafe { SendMessageW(hwnd, WM_MOUSEACTIVATE, Some(WPARAM(0)), Some(LPARAM(0))) };
    assert_eq!(activate_res.0 as u32, MA_NOACTIVATE);

    win.destroy();
    assert!(win.hwnd().is_none());
}

#[test]
fn d2d_render_horizontal_and_vertical_and_recreate_recovery() {
    let win = CandidateWindow::new();
    win.create(None).expect("create failed");

    win.set_content(sample_content(CandidateLayoutMode::Horizontal, 6));
    win.set_font_size(16.0);
    win.set_layout_mode(CandidateLayoutMode::Horizontal);
    win.render().expect("horizontal render should succeed");

    win.set_layout_mode(CandidateLayoutMode::Vertical);
    win.render().expect("vertical render should succeed");

    let before_recreate = win.render_target_recreate_count();
    win.handle_draw_error_for_test(D2DERR_RECREATE_TARGET);
    assert_eq!(win.render_target_recreate_count(), before_recreate + 1);
    win.render()
        .expect("render should recover after D2DERR_RECREATE_TARGET");

    win.destroy();
}

#[test]
fn theme_palette_switch_uses_luminance_threshold_128() {
    let dark_color = 0x0020_2124u32;
    let light_color = 0x00FF_FFFFu32;
    assert!(is_dark_color(dark_color));
    assert!(!is_dark_color(light_color));

    let dark_palette = colors_for_theme(true);
    let light_palette = colors_for_theme(false);
    assert_ne!(dark_palette.background.r, light_palette.background.r);
    assert_ne!(dark_palette.foreground.r, light_palette.foreground.r);
}

#[test]
fn dpi_changed_relayouts_and_set_window_pos_is_deduplicated() {
    let win = CandidateWindow::new();
    win.create(None).expect("create failed");
    win.set_content(sample_content(CandidateLayoutMode::Horizontal, 6));

    let caret = RectI {
        left: 100,
        top: 100,
        right: 102,
        bottom: 120,
    };
    win.show_at(caret, true).expect("first show_at failed");
    assert_eq!(win.last_win_event(), Some(EVENT_OBJECT_IME_SHOW));
    let pos_count_1 = win.set_window_pos_count();
    assert!(pos_count_1 >= 1);

    // Repeating show_at with unchanged caret and content must not call SetWindowPos or emit win event.
    let event_count_1 = win.win_event_count();
    win.show_at(caret, true).expect("second show_at failed");
    assert_eq!(win.set_window_pos_count(), pos_count_1);
    assert_eq!(win.win_event_count(), event_count_1);

    // Updating content while visible emits exactly one CHANGE event.
    win.set_content(sample_content(CandidateLayoutMode::Horizontal, 4));
    win.show_at(caret, true).expect("third show_at failed");
    assert_eq!(win.last_win_event(), Some(EVENT_OBJECT_IME_CHANGE));
    assert_eq!(win.win_event_count(), event_count_1 + 1);

    // WM_DPICHANGED updates DPI and rebuilds layout.
    let hwnd = win.hwnd().unwrap();
    let rebuilds_before = win.layout_rebuild_count();
    let suggested = RECT {
        left: 120,
        top: 140,
        right: 600,
        bottom: 240,
    };
    let dpi_wparam = WPARAM((144usize << 16) | 144usize);
    let dpi_lparam = LPARAM((&suggested as *const RECT) as isize);
    unsafe {
        SendMessageW(hwnd, WM_DPICHANGED, Some(dpi_wparam), Some(dpi_lparam));
    }
    assert_eq!(win.dpi(), 144);
    assert!(win.layout_rebuild_count() > rebuilds_before);

    win.hide();
    assert_eq!(win.last_win_event(), Some(EVENT_OBJECT_IME_HIDE));
    win.destroy();
}

#[test]
fn mouse_wheel_clips_scroll_offset() {
    let win = CandidateWindow::new();
    win.create(None).expect("create failed");
    win.set_content(sample_content(CandidateLayoutMode::Vertical, 9));
    win.set_viewport_height_limit(60.0);

    let hwnd = win.hwnd().unwrap();
    let wheel_up = WPARAM((120u16 as usize) << 16);
    let wheel_down = WPARAM(((-120i16) as u16 as usize) << 16);
    let max_offset = (win.layout().height - 60.0).max(0.0);
    assert!(max_offset > 0.0, "expected scrollable overflow");

    for _ in 0..20 {
        unsafe {
            SendMessageW(hwnd, WM_MOUSEWHEEL, Some(wheel_down), Some(LPARAM(0)));
        }
    }
    assert!(
        win.scroll_offset() > 0.0,
        "wheel down should advance scroll_offset"
    );
    assert!(win.scroll_offset() <= max_offset + 0.01);

    for _ in 0..40 {
        unsafe {
            SendMessageW(hwnd, WM_MOUSEWHEEL, Some(wheel_up), Some(LPARAM(0)));
        }
    }
    assert!((win.scroll_offset() - 0.0).abs() < 0.01);

    win.destroy();
}

#[test]
fn mouse_click_select_reentrant_hide_commits_cleanly() {
    let win = Rc::new(CandidateWindow::new());
    win.create(None).expect("create failed");
    win.set_content(sample_content(CandidateLayoutMode::Horizontal, 4));
    win.show_at(
        RectI {
            left: 100,
            top: 100,
            right: 102,
            bottom: 120,
        },
        true,
    )
    .expect("show_at failed");

    let selected = Rc::new(Cell::new(None::<usize>));
    let selected_cb = Rc::clone(&selected);
    let win_cb = Rc::clone(&win);
    win.set_selection_callback(move |idx| {
        selected_cb.set(Some(idx));
        // Reentrantly hide inside the callback to verify no RefCell borrow panic occurs.
        win_cb.hide();
    });

    let layout = win.layout();
    let first = layout.items[0].bounds;
    let dpi = win.dpi() as f32;
    let cx = (((first.left + first.right) * 0.5) * dpi / 96.0).round() as i16;
    let cy = (((first.top + first.bottom) * 0.5) * dpi / 96.0).round() as i16;

    let hwnd = win.hwnd().unwrap();
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(make_lparam_point(cx, cy)));
    }

    assert_eq!(selected.get(), Some(0));
    assert!(!win.is_visible());
    win.destroy();
}

#[test]
fn four_tier_caret_fallback_and_input_pane_avoidance() {
    let work = RectI {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let text_ext = RectI {
        left: 200,
        top: 300,
        right: 204,
        bottom: 320,
    };
    let last_caret = RectI {
        left: 100,
        top: 120,
        right: 102,
        bottom: 140,
    };
    let gui_caret = RectI {
        left: 400,
        top: 500,
        right: 402,
        bottom: 520,
    };
    let host_rect = RectI {
        left: 100,
        top: 100,
        right: 700,
        bottom: 500,
    };

    // Tier 1: valid GetTextExt
    assert_eq!(
        select_caret_tier(Some(text_ext), Some(last_caret), Some(gui_caret), Some(host_rect), work),
        text_ext
    );
    // Tier 2: fallback to last_caret
    assert_eq!(
        select_caret_tier(None, Some(last_caret), Some(gui_caret), Some(host_rect), work),
        last_caret
    );
    // Tier 3: fallback to GetGUIThreadInfo
    assert_eq!(
        select_caret_tier(None, None, Some(gui_caret), Some(host_rect), work),
        gui_caret
    );
    // Tier 4a: fallback to host window center
    let host_center = select_caret_tier(None, None, None, Some(host_rect), work);
    assert_eq!(host_center.left, 400);
    assert_eq!(host_center.top, 300);
    // Tier 4b: fallback to work-area center
    let work_center = select_caret_tier(None, None, None, None, work);
    assert_eq!(work_center.left, 960);
    assert_eq!(work_center.top, 520);

    // Input pane avoidance (IPTip_Main_Window)
    let pane = RectI {
        left: 0,
        top: 700,
        right: 1920,
        bottom: 1040,
    };
    let limited = limit_work_area_for_input_pane(work, pane);
    assert_eq!(limited.bottom, 700);

    // Ensure resolve_caret_rect symbol signature matches contract.
    type ResolveCaretFn =
        fn(&windows::Win32::UI::TextServices::ITfContext, u32, Option<RectI>, HWND) -> (RectI, Option<HWND>);
    let _fn_ptr: ResolveCaretFn = resolve_caret_rect;
}

#[test]
fn composition_range_preferred_over_collapsed_selection_and_zero_width_caret_normalized() {
    // 1. Direct unit check on `normalize_caret_rect`:
    // Degenerate `{0, 0, 0, 0}` and 0-height rects are rejected, while 0-width vertical carets
    // (`bottom > top && right == left`, as returned by Chromium/Electron `TSFTextStore`) expand to 1px.
    assert_eq!(
        normalize_caret_rect(RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        }),
        None
    );
    assert_eq!(
        normalize_caret_rect(RECT {
            left: 480,
            top: 920,
            right: 480,
            bottom: 920,
        }),
        None
    );
    assert_eq!(
        normalize_caret_rect(RECT {
            left: 480,
            top: 920,
            right: 480,
            bottom: 944,
        }),
        Some(RectI {
            left: 480,
            top: 920,
            right: 481,
            bottom: 944,
        })
    );

    // 2. Active `ITfComposition` range is queried FIRST before collapsed/empty `GetSelection`.
    let host = MockTsfHost::new();
    let controller = CompositionController::new(None);
    assert_eq!(controller.start_or_update(&host.context, 1, "ce", 77), S_OK);
    let active_comp = controller
        .composition_for_context(&host.context)
        .expect("active composition for host.context");

    {
        let mut doc = host.doc().borrow_mut();
        // Composition preedit `"ce"` sits at the bottom of the Electron window, while
        // `GetSelection` is collapsed/uninitialized `{0, 0, 0, 0}`.
        doc.caret = RECT {
            left: 420,
            top: 920,
            right: 452,
            bottom: 944,
        };
        doc.selection_caret = Some(RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        });
    }

    let with_comp = resolve_caret_rect_with_composition(
        &host.context,
        Some(&active_comp),
        1,
        None,
        HWND::default(),
    );
    assert!(with_comp.from_live_caret);
    assert_eq!(
        with_comp.rect,
        RectI {
            left: 420,
            top: 920,
            right: 452,
            bottom: 944,
        }
    );

    // 3. Even when `GetSelection` itself returns a 0-width vertical caret `{510, 920, 510, 944}`
    // (and no composition is passed), Tier 1 normalizes and accepts it as a live caret.
    {
        let mut doc = host.doc().borrow_mut();
        doc.selection_caret = Some(RECT {
            left: 510,
            top: 920,
            right: 510,
            bottom: 944,
        });
    }
    let zero_width_sel =
        resolve_caret_rect_with_composition(&host.context, None, 1, None, HWND::default());
    assert!(zero_width_sel.from_live_caret);
    assert_eq!(
        zero_width_sel.rect,
        RectI {
            left: 510,
            top: 920,
            right: 511,
            bottom: 944,
        }
    );

    // 4. Tier-4 center fallback (`TF_E_NOLAYOUT` and no `last_caret`) sets `from_live_caret = false`,
    // and Tier-2 (`last_caret`) also sets `from_live_caret = false`.
    host.doc().borrow_mut().caret_hr = TF_E_NOLAYOUT;
    let tier4 = resolve_caret_rect_with_composition(
        &host.context,
        Some(&active_comp),
        1,
        None,
        HWND::default(),
    );
    assert!(
        !tier4.from_live_caret,
        "Tier-4 center fallback must never mark from_live_caret = true"
    );

    let saved = RectI {
        left: 420,
        top: 920,
        right: 452,
        bottom: 944,
    };
    let tier2 = resolve_caret_rect_with_composition(
        &host.context,
        Some(&active_comp),
        1,
        Some(saved),
        HWND::default(),
    );
    assert!(!tier2.from_live_caret);
    assert_eq!(tier2.rect, saved);
}

#[test]
fn candidate_window_hide_clears_cached_caret_and_placement() {
    let win = CandidateWindow::new();
    win.create(None).expect("create failed");
    win.set_content(sample_content(CandidateLayoutMode::Horizontal, 4));

    let caret_bottom = RectI {
        left: 360,
        top: 860,
        right: 362,
        bottom: 884,
    };
    win.show_at(caret_bottom, true).expect("show_at 1");
    assert_eq!(win.last_valid_caret(), Some(caret_bottom));
    assert!(win.placement_point().is_some());
    let pos_count_before_hide = win.set_window_pos_count();

    // `hide()` must clear both `last_valid_caret` and `placement_valid` so showing again
    // never reuses stale placement from an earlier focus location.
    win.hide();
    assert_eq!(win.last_valid_caret(), None);
    assert_eq!(win.placement_point(), None);

    win.show_at(caret_bottom, true).expect("show_at after hide");
    assert!(
        win.set_window_pos_count() > pos_count_before_hide,
        "show_at after hide() must recompute and apply SetWindowPos"
    );

    // P1-FE1: Same-process HWND check accepts in-process HWNDs and rejects null / foreign-process HWNDs.
    let own_hwnd = win.hwnd().expect("in-process candidate window hwnd");
    assert!(is_same_process_window(own_hwnd));
    assert!(!is_same_process_window(HWND::default()));
    let desktop_hwnd = unsafe { GetDesktopWindow() };
    if !desktop_hwnd.is_invalid() {
        assert!(
            !is_same_process_window(desktop_hwnd),
            "foreign-process desktop HWND must be rejected by is_same_process_window"
        );
    }

    win.destroy();
}
