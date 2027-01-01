#![allow(clippy::collapsible_if)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};

type SelectionCallback = Rc<dyn Fn(usize)>;
type PageCallback = Rc<dyn Fn(bool)>;

use llm_ime_fe_core::{
    build_candidate_layout, candidate_window_pixel_size, hit_test_candidate,
    hit_test_page_navigation, limit_work_area_for_input_pane, place_candidate_window_with_gap,
    CandidateLayout, CandidateLayoutMode, CandidateMeasure, CandidateWindowContent,
    CandidateWindowStatus, PointI, RectI, SizeI,
};
use windows::Win32::Foundation::{
    D2DERR_RECREATE_TARGET, E_UNEXPECTED, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateRoundRectRgn, DeleteObject, EndPaint, GetMonitorInfoW, GetSysColor,
    InvalidateRect, MonitorFromRect, MonitorFromWindow, ScreenToClient, SetWindowRgn,
    COLOR_WINDOW, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleExW;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, NotifyWinEvent, UiaReturnRawElementProvider,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetSystemMetrics,
    GetWindowLongPtrW, LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, CHILDID_SELF, CREATESTRUCTW, EVENT_OBJECT_IME_CHANGE,
    EVENT_OBJECT_IME_HIDE, EVENT_OBJECT_IME_SHOW, GWLP_HWNDPARENT, GWLP_USERDATA, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, MA_NOACTIVATE, OBJID_CLIENT, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_LONG_PTR_INDEX, WM_APP,
    WM_DPICHANGED, WM_ERASEBKGND, WM_GETOBJECT, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SIZE, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{w, ComObject, Error, HRESULT, PCWSTR, Result};

use crate::sta_cell::StaCell;
use crate::ui::accessibility::{CandidateAccessibilityRoot, UiaSelectionCallback};
use crate::ui::caret_position::get_input_pane_rect;
use crate::wndproc_try;

const UIA_ROOT_OBJECT_ID: i32 = -25; // UiaRootObjectId
const WM_UIA_SELECT: u32 = WM_APP + 43;

pub const CANDIDATE_WINDOW_CLASS: &str = "LlmImeCandidateWindow";
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;
const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
const PADDING: f32 = 12.0;

#[derive(Debug, Clone, Copy)]
pub struct CandidateColors {
    pub background: D2D1_COLOR_F,
    pub foreground: D2D1_COLOR_F,
    pub secondary: D2D1_COLOR_F,
    pub selected: D2D1_COLOR_F,
    pub hovered: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
}

const fn color_rgb(hex: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

/// Computes perceptual luminance (`0.299R + 0.587G + 0.114B < 128`) from a Win32 `COLORREF`.
pub fn is_dark_color(colorref: u32) -> bool {
    let r = (colorref & 0xFF) as f32;
    let g = ((colorref >> 8) & 0xFF) as f32;
    let b = ((colorref >> 16) & 0xFF) as f32;
    (0.299 * r + 0.587 * g + 0.114 * b) < 128.0
}

pub fn colors_for_theme(dark: bool) -> CandidateColors {
    CandidateColors {
        background: color_rgb(if dark { 0x202124 } else { 0xFFFFFF }),
        foreground: color_rgb(if dark { 0xF1F3F4 } else { 0x202124 }),
        secondary: color_rgb(if dark { 0xBDC1C6 } else { 0x5F6368 }),
        selected: color_rgb(if dark { 0x385574 } else { 0xCFE5FF }),
        hovered: color_rgb(if dark { 0x303B48 } else { 0xE8F2FC }),
        border: color_rgb(if dark { 0x5F6368 } else { 0xDADCE0 }),
    }
}

fn scale_px(value: i32, dpi: u32) -> i32 {
    ((value as i64 * dpi as i64 + 48) / 96) as i32
}

fn pixels_to_dips(value: i32, dpi: u32) -> f32 {
    value as f32 * 96.0 / dpi.max(1) as f32
}

fn loword(val: usize) -> u16 {
    (val & 0xFFFF) as u16
}

fn hiword(val: usize) -> u16 {
    ((val >> 16) & 0xFFFF) as u16
}

#[derive(Default)]
struct D2dBrushes {
    background: Option<ID2D1SolidColorBrush>,
    text: Option<ID2D1SolidColorBrush>,
    secondary: Option<ID2D1SolidColorBrush>,
    selected: Option<ID2D1SolidColorBrush>,
    hover: Option<ID2D1SolidColorBrush>,
    border: Option<ID2D1SolidColorBrush>,
    dark: bool,
    valid: bool,
}

impl D2dBrushes {
    fn clear(&mut self) {
        self.background = None;
        self.text = None;
        self.secondary = None;
        self.selected = None;
        self.hover = None;
        self.border = None;
        self.valid = false;
    }
}

#[derive(Default)]
struct D2dResources {
    d2d_factory: Option<ID2D1Factory>,
    dwrite_factory: Option<IDWriteFactory>,
    render_target: Option<ID2D1HwndRenderTarget>,
    text_format: Option<IDWriteTextFormat>,
    footer_format: Option<IDWriteTextFormat>,
    format_font_size: f32,
    brushes: D2dBrushes,
}

impl D2dResources {
    fn discard_render_target(&mut self) {
        self.brushes.clear();
        self.render_target = None;
    }
}

struct CandidateWindowInner {
    // Scalar state stored in `Cell` so no `RefCell` borrow is ever held across
    // external Win32 calls or user callbacks.
    hwnd_raw: Cell<isize>,
    hwnd_atomic: Arc<AtomicIsize>,
    dpi: Cell<u32>,
    visible: Cell<bool>,
    scroll_offset: Cell<f32>,
    viewport_height: Cell<f32>,
    viewport_height_limit: Cell<f32>,
    layout_dirty: Cell<bool>,
    content_changed: Cell<bool>,
    layout_max_width: Cell<f32>,
    hover_index: Cell<Option<usize>>,
    last_valid_caret: Cell<Option<RectI>>,
    placement_valid: Cell<bool>,
    placement_point: Cell<PointI>,
    placement_size: Cell<SizeI>,
    region_dpi: Cell<u32>,
    region_size: Cell<SizeI>,
    set_window_pos_count: Cell<usize>,
    layout_rebuild_count: Cell<usize>,
    region_rebuild_count: Cell<usize>,
    render_target_recreate_count: Cell<usize>,
    last_win_event: Cell<Option<u32>>,
    win_event_count: Cell<usize>,
    is_dark_theme: Cell<bool>,

    // Callbacks are cloned out as `Rc` and invoked only after dropping the `RefCell` borrow.
    selection_callback: RefCell<Option<SelectionCallback>>,
    page_callback: RefCell<Option<PageCallback>>,

    // Compound state split across orthogonal `RefCell`s.
    content: RefCell<CandidateWindowContent>,
    layout: RefCell<CandidateLayout>,
    item_text: RefCell<Vec<String>>,
    d2d: RefCell<D2dResources>,
    uia_root: RefCell<ComObject<CandidateAccessibilityRoot>>,
}

impl CandidateWindowInner {
    fn new() -> Self {
        Self {
            hwnd_raw: Cell::new(0),
            hwnd_atomic: Arc::new(AtomicIsize::new(0)),
            dpi: Cell::new(96),
            visible: Cell::new(false),
            scroll_offset: Cell::new(0.0),
            viewport_height: Cell::new(0.0),
            viewport_height_limit: Cell::new(0.0),
            layout_dirty: Cell::new(true),
            content_changed: Cell::new(false),
            layout_max_width: Cell::new(0.0),
            hover_index: Cell::new(None),
            last_valid_caret: Cell::new(None),
            placement_valid: Cell::new(false),
            placement_point: Cell::new(PointI::default()),
            placement_size: Cell::new(SizeI::default()),
            region_dpi: Cell::new(0),
            region_size: Cell::new(SizeI::default()),
            set_window_pos_count: Cell::new(0),
            layout_rebuild_count: Cell::new(0),
            region_rebuild_count: Cell::new(0),
            render_target_recreate_count: Cell::new(0),
            last_win_event: Cell::new(None),
            win_event_count: Cell::new(0),
            is_dark_theme: Cell::new(false),
            selection_callback: RefCell::new(None),
            page_callback: RefCell::new(None),
            content: RefCell::new(CandidateWindowContent::default()),
            layout: RefCell::new(CandidateLayout::default()),
            item_text: RefCell::new(Vec::new()),
            d2d: RefCell::new(D2dResources::default()),
            uia_root: RefCell::new(CandidateAccessibilityRoot::new(None)),
        }
    }

    fn make_uia_selection_callback(inner: &Rc<Self>) -> UiaSelectionCallback {
        let sta_weak = StaCell::new(Rc::downgrade(inner));
        let hwnd_atomic = Arc::clone(&inner.hwnd_atomic);
        Arc::new(move |idx: usize| {
            if let Ok(weak) = sta_weak.get() {
                if let Some(rc_inner) = weak.upgrade() {
                    let cb = rc_inner.selection_callback.borrow().clone();
                    if let Some(cb) = cb {
                        cb(idx);
                    }
                }
                return;
            }
            let raw = hwnd_atomic.load(Ordering::Acquire);
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut std::ffi::c_void)),
                        WM_UIA_SELECT,
                        WPARAM(idx),
                        LPARAM(0),
                    );
                }
            }
        })
    }

    fn hwnd(&self) -> Option<HWND> {
        let raw = self.hwnd_raw.get();
        if raw == 0 {
            None
        } else {
            let h = HWND(raw as *mut std::ffi::c_void);
            if h.is_invalid() {
                None
            } else {
                Some(h)
            }
        }
    }

    fn notify_event(&self, event: u32) {
        self.last_win_event.set(Some(event));
        self.win_event_count
            .set(self.win_event_count.get().saturating_add(1));
        if let Some(hwnd) = self.hwnd() {
            unsafe {
                NotifyWinEvent(event, hwnd, OBJID_CLIENT.0, CHILDID_SELF as i32);
            }
        }
    }

    fn ensure_text_formats(d2d: &mut D2dResources, font_size: f32) -> Result<()> {
        let safe_font = font_size.clamp(8.0, 32.0);
        if d2d.text_format.is_some()
            && d2d.footer_format.is_some()
            && (d2d.format_font_size - safe_font).abs() < f32::EPSILON
        {
            return Ok(());
        }
        let Some(factory) = d2d.dwrite_factory.as_ref() else {
            return Err(Error::from_hresult(E_UNEXPECTED));
        };
        let text_format = unsafe {
            factory.CreateTextFormat(
                w!("Microsoft YaHei UI"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                safe_font,
                w!("zh-CN"),
            )
        }?;
        unsafe {
            let _ = text_format.SetWordWrapping(DWRITE_WORD_WRAPPING_CHARACTER);
            let _ = text_format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        }
        let footer_format = unsafe {
            factory.CreateTextFormat(
                w!("Microsoft YaHei UI"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                (safe_font - 2.0).max(10.0),
                w!("zh-CN"),
            )
        }?;
        unsafe {
            let _ = footer_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = footer_format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        d2d.text_format = Some(text_format);
        d2d.footer_format = Some(footer_format);
        d2d.format_font_size = safe_font;
        Ok(())
    }

    fn measure_text(
        dwrite: &IDWriteFactory,
        text: &str,
        format: &IDWriteTextFormat,
        fallback_font_size: f32,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout_res = unsafe { dwrite.CreateTextLayout(&wide, format, 4096.0, 256.0) };
        let Ok(text_layout) = layout_res else {
            return wide.len() as f32 * fallback_font_size * 0.55;
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        if unsafe { text_layout.GetMetrics(&mut metrics) }.is_err() {
            return 0.0;
        }
        metrics.widthIncludingTrailingWhitespace
    }

    fn ensure_layout(&self, max_width: f32) -> Result<()> {
        if !self.layout_dirty.get()
            && (max_width < 0.0 || (max_width - self.layout_max_width.get()).abs() < 0.5)
        {
            return Ok(());
        }
        let target_max_width = if max_width < 0.0 {
            self.layout_max_width.get()
        } else {
            max_width
        };

        let content_snapshot = self.content.borrow().clone();
        let mut texts = Vec::with_capacity(content_snapshot.items.len());
        let mut measures = Vec::with_capacity(content_snapshot.items.len());

        let (status_width, page_indicator_width) = {
            let mut d2d = self.d2d.borrow_mut();
            if d2d.dwrite_factory.is_none() {
                return Ok(());
            }
            Self::ensure_text_formats(&mut d2d, content_snapshot.font_size)?;
            let dwrite = d2d.dwrite_factory.as_ref().unwrap();
            let text_fmt = d2d.text_format.as_ref().unwrap();
            let footer_fmt = d2d.footer_format.as_ref().unwrap();

            for item in &content_snapshot.items {
                let text = format!("{}. {}", item.number, item.word);
                let w = Self::measure_text(dwrite, &text, text_fmt, content_snapshot.font_size);
                measures.push(CandidateMeasure {
                    candidate_index: item.candidate_index,
                    text_width: w,
                });
                texts.push(text);
            }

            let status = status_text(content_snapshot.status);
            let sw = Self::measure_text(dwrite, status, text_fmt, content_snapshot.font_size);
            let current_footer = format!(
                "{} / {}",
                content_snapshot.page_index + 1,
                content_snapshot.page_count
            );
            let last_footer = format!(
                "{} / {}",
                content_snapshot.page_count, content_snapshot.page_count
            );
            let piw = Self::measure_text(
                dwrite,
                &current_footer,
                footer_fmt,
                content_snapshot.font_size,
            )
            .max(Self::measure_text(
                dwrite,
                &last_footer,
                footer_fmt,
                content_snapshot.font_size,
            ))
            .max(Self::measure_text(
                dwrite,
                "99 / 99",
                footer_fmt,
                content_snapshot.font_size,
            )) + 8.0;
            (sw, piw)
        };

        let new_layout = build_candidate_layout(
            status_width,
            &measures,
            content_snapshot.font_size,
            content_snapshot.page_count > 1,
            content_snapshot.layout_mode,
            target_max_width,
            page_indicator_width,
        );

        *self.item_text.borrow_mut() = texts;
        *self.layout.borrow_mut() = new_layout.clone();
        self.uia_root.borrow().set_layout(
            new_layout,
            self.dpi.get(),
            self.scroll_offset.get(),
            self.viewport_height.get(),
        );
        self.layout_max_width.set(target_max_width);
        self.layout_dirty.set(false);
        self.layout_rebuild_count
            .set(self.layout_rebuild_count.get().saturating_add(1));
        Ok(())
    }

    fn clamp_scroll_offset(&self) {
        let layout_height = self.layout.borrow().height;
        let vh = self.viewport_height.get();
        let visible_height = if vh > 0.0 { vh } else { layout_height };
        let max_scroll = (layout_height - visible_height).max(0.0);
        let next = self.scroll_offset.get().clamp(0.0, max_scroll);
        self.scroll_offset.set(next);
    }

    fn scroll_by_lines(&self, lines: i32) {
        let _ = self.ensure_layout(-1.0);
        let font_size = self.content.borrow().font_size;
        let delta = lines as f32 * font_size * 1.25;
        self.scroll_offset.set(self.scroll_offset.get() + delta);
        self.clamp_scroll_offset();
        if let Some(hwnd) = self.hwnd() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    fn update_window_region(&self) {
        let Some(hwnd) = self.hwnd() else {
            return;
        };
        let mut client = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
            return;
        }
        let dpi = self.dpi.get();
        let size = SizeI {
            width: client.right,
            height: client.bottom,
        };
        if self.region_dpi.get() == dpi && self.region_size.get() == size {
            return;
        }
        let radius = scale_px(16, dpi);
        let region = unsafe { CreateRoundRectRgn(0, 0, client.right + 1, client.bottom + 1, radius, radius) };
        if !region.is_invalid() {
            let applied = unsafe { SetWindowRgn(hwnd, Some(region), false) };
            if applied != 0 {
                self.region_size.set(size);
                self.region_dpi.set(dpi);
                self.region_rebuild_count
                    .set(self.region_rebuild_count.get().saturating_add(1));
            } else {
                unsafe {
                    let _ = DeleteObject(region.into());
                }
            }
        }
    }

    fn ensure_render_target(&self) -> Result<()> {
        let Some(hwnd) = self.hwnd() else {
            return Err(Error::from_hresult(E_UNEXPECTED));
        };
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &mut client) }?;
        let width = (client.right - client.left).max(1) as u32;
        let height = (client.bottom - client.top).max(1) as u32;
        let dpi = self.dpi.get() as f32;

        let mut d2d = self.d2d.borrow_mut();
        if d2d.render_target.is_some() {
            return Ok(());
        }
        let Some(factory) = d2d.d2d_factory.as_ref() else {
            return Err(Error::from_hresult(E_UNEXPECTED));
        };
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES::default();
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width, height },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let rt = unsafe { factory.CreateHwndRenderTarget(&rt_props, &hwnd_props) }?;
        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        }
        d2d.render_target = Some(rt);
        Ok(())
    }

    fn ensure_brushes(d2d: &mut D2dResources, dark: bool) -> Result<()> {
        if d2d.brushes.valid && d2d.brushes.dark == dark {
            return Ok(());
        }
        d2d.brushes.clear();
        let Some(rt) = d2d.render_target.as_ref() else {
            return Err(Error::from_hresult(E_UNEXPECTED));
        };
        let colors = colors_for_theme(dark);
        d2d.brushes.background = Some(unsafe { rt.CreateSolidColorBrush(&colors.background, None) }?);
        d2d.brushes.text = Some(unsafe { rt.CreateSolidColorBrush(&colors.foreground, None) }?);
        d2d.brushes.secondary = Some(unsafe { rt.CreateSolidColorBrush(&colors.secondary, None) }?);
        d2d.brushes.selected = Some(unsafe { rt.CreateSolidColorBrush(&colors.selected, None) }?);
        d2d.brushes.hover = Some(unsafe { rt.CreateSolidColorBrush(&colors.hovered, None) }?);
        d2d.brushes.border = Some(unsafe { rt.CreateSolidColorBrush(&colors.border, None) }?);
        d2d.brushes.dark = dark;
        d2d.brushes.valid = true;
        Ok(())
    }

    fn handle_draw_result(&self, hr: HRESULT) -> Result<()> {
        if hr == D2DERR_RECREATE_TARGET {
            self.d2d.borrow_mut().discard_render_target();
            self.render_target_recreate_count
                .set(self.render_target_recreate_count.get().saturating_add(1));
        }
        if hr.is_err() {
            Err(Error::from_hresult(hr))
        } else {
            Ok(())
        }
    }

    fn on_paint(&self) -> Result<()> {
        self.ensure_render_target()?;
        self.ensure_layout(-1.0)?;

        let sys_bg = unsafe { GetSysColor(COLOR_WINDOW) };
        let dark = is_dark_color(sys_bg);
        self.is_dark_theme.set(dark);
        let colors = colors_for_theme(dark);

        let content_snapshot = self.content.borrow().clone();
        let layout_snapshot = self.layout.borrow().clone();
        let item_texts = self.item_text.borrow().clone();
        let scroll_offset = self.scroll_offset.get();
        let hover_index = self.hover_index.get();
        let vh = self.viewport_height.get();
        let visible_height = if vh > 0.0 { vh } else { layout_snapshot.height };

        let end_hr = {
            let mut d2d = self.d2d.borrow_mut();
            Self::ensure_brushes(&mut d2d, dark)?;
            let rt = d2d.render_target.as_ref().unwrap();
            let bg_brush = d2d.brushes.background.as_ref().unwrap();
            let text_brush = d2d.brushes.text.as_ref().unwrap();
            let secondary_brush = d2d.brushes.secondary.as_ref().unwrap();
            let selected_brush = d2d.brushes.selected.as_ref().unwrap();
            let hover_brush = d2d.brushes.hover.as_ref().unwrap();
            let border_brush = d2d.brushes.border.as_ref().unwrap();
            let text_fmt = d2d.text_format.as_ref();
            let footer_fmt = d2d.footer_format.as_ref();

            unsafe {
                rt.BeginDraw();
                rt.Clear(Some(&colors.background));
                let window_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 0.5,
                        top: 0.5,
                        right: (layout_snapshot.width - 0.5).max(0.5),
                        bottom: (visible_height - 0.5).max(0.5),
                    },
                    radiusX: 8.0,
                    radiusY: 8.0,
                };
                rt.FillRoundedRectangle(&window_rect, bg_brush);
                rt.DrawRoundedRectangle(&window_rect, border_brush, 1.0, None);

                for (idx, item) in layout_snapshot.items.iter().enumerate() {
                    let top = item.bounds.top - scroll_offset;
                    let bottom = item.bounds.bottom - scroll_offset;
                    if bottom <= 0.0 || top >= visible_height {
                        continue;
                    }
                    let clip = D2D_RECT_F {
                        left: item.bounds.left,
                        top: top.max(0.0),
                        right: item.bounds.right,
                        bottom: bottom.min(visible_height),
                    };
                    let bounds = D2D_RECT_F {
                        left: item.bounds.left,
                        top,
                        right: item.bounds.right,
                        bottom,
                    };
                    rt.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
                    if item.candidate_index == content_snapshot.selected_index {
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: bounds,
                                radiusX: 4.0,
                                radiusY: 4.0,
                            },
                            selected_brush,
                        );
                    } else if hover_index == Some(item.candidate_index) {
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: bounds,
                                radiusX: 4.0,
                                radiusY: 4.0,
                            },
                            hover_brush,
                        );
                    }
                    if let (Some(text), Some(fmt)) = (item_texts.get(idx), text_fmt) {
                        let wide: Vec<u16> = text.encode_utf16().collect();
                        let inset = 8.0f32.min((bounds.right - bounds.left) / 4.0);
                        let text_rect = D2D_RECT_F {
                            left: bounds.left + inset,
                            top: bounds.top,
                            right: bounds.right - inset,
                            bottom: bounds.bottom,
                        };
                        rt.DrawText(
                            &wide,
                            fmt,
                            &text_rect,
                            text_brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                    rt.PopAxisAlignedClip();
                }

                if layout_snapshot.items.is_empty()
                    && content_snapshot.status != CandidateWindowStatus::Ready
                {
                    if let Some(fmt) = text_fmt {
                        let wide: Vec<u16> = status_text(content_snapshot.status)
                            .encode_utf16()
                            .collect();
                        let rect = D2D_RECT_F {
                            left: PADDING,
                            top: PADDING,
                            right: (layout_snapshot.width - PADDING).max(PADDING),
                            bottom: (visible_height - PADDING).max(PADDING),
                        };
                        rt.DrawText(
                            &wide,
                            fmt,
                            &rect,
                            secondary_brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }

                if content_snapshot.page_count > 1 {
                    if let (Some(tfmt), Some(ffmt)) = (text_fmt, footer_fmt) {
                        let prev_w: Vec<u16> = "‹".encode_utf16().collect();
                        let next_w: Vec<u16> = "›".encode_utf16().collect();
                        let prev_rc = to_d2d_rect(layout_snapshot.previous_page_button);
                        let next_rc = to_d2d_rect(layout_snapshot.next_page_button);
                        let ind_rc = to_d2d_rect(layout_snapshot.page_indicator);
                        let footer_w: Vec<u16> = format!(
                            "{} / {}",
                            content_snapshot.page_index + 1,
                            content_snapshot.page_count
                        )
                        .encode_utf16()
                        .collect();
                        rt.DrawText(
                            &prev_w,
                            tfmt,
                            &prev_rc,
                            secondary_brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                        );
                        rt.DrawText(
                            &next_w,
                            tfmt,
                            &next_rc,
                            secondary_brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                        );
                        rt.DrawText(
                            &footer_w,
                            ffmt,
                            &ind_rc,
                            secondary_brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }

                match rt.EndDraw(None, None) {
                    Ok(()) => HRESULT(0),
                    Err(e) => e.code(),
                }
            }
        };

        self.handle_draw_result(end_hr)
    }

    fn update_hover(&self, pt: POINT) {
        let _ = self.ensure_layout(-1.0);
        let dpi = self.dpi.get();
        let x = pixels_to_dips(pt.x, dpi);
        let y = pixels_to_dips(pt.y, dpi) + self.scroll_offset.get();
        let hit = hit_test_candidate(&self.layout.borrow(), x, y);
        let prev = self.hover_index.replace(hit);
        if prev != hit {
            if let Some(hwnd) = self.hwnd() {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
        }
    }

    fn handle_message(&self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                }
                let _ = self.on_paint();
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_UIA_SELECT => {
                let cb = self.selection_callback.borrow().clone();
                if let Some(cb) = cb {
                    cb(wparam.0);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                let w = loword(lparam.0 as usize) as u32;
                let h = hiword(lparam.0 as usize) as u32;
                if let Some(rt) = self.d2d.borrow().render_target.as_ref() {
                    let _ = unsafe {
                        rt.Resize(&D2D_SIZE_U {
                            width: w.max(1),
                            height: h.max(1),
                        })
                    };
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = (hiword(wparam.0) as u32).max(96);
                self.dpi.set(new_dpi);
                if let Some(rt) = self.d2d.borrow().render_target.as_ref() {
                    unsafe {
                        rt.SetDpi(new_dpi as f32, new_dpi as f32);
                    }
                }
                let suggested = if lparam.0 != 0 {
                    Some(unsafe { *(lparam.0 as *const RECT) })
                } else {
                    None
                };
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let monitor = match suggested.as_ref() {
                    Some(rc) => unsafe { MonitorFromRect(rc, MONITOR_DEFAULTTONEAREST) },
                    None => unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) },
                };
                let monitor_width = if !monitor.is_invalid()
                    && unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool()
                {
                    mi.rcMonitor.right - mi.rcMonitor.left
                } else {
                    unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1)
                };
                self.layout_dirty.set(true);
                let _ = self.ensure_layout(pixels_to_dips(monitor_width, new_dpi) / 2.0);
                let mut size = candidate_window_pixel_size(&self.layout.borrow(), new_dpi);
                let limit = self.viewport_height_limit.get();
                if limit > 0.0 {
                    let layout_h = self.layout.borrow().height;
                    let vh = layout_h.min(limit);
                    self.viewport_height.set(vh);
                    size.height = ((vh * new_dpi as f32 / 96.0).round() as i32).max(1);
                }
                if let Some(rc) = suggested {
                    if unsafe {
                        SetWindowPos(
                            hwnd,
                            None,
                            rc.left,
                            rc.top,
                            size.width,
                            size.height,
                            SWP_NOACTIVATE | SWP_NOZORDER,
                        )
                    }
                    .is_ok()
                    {
                        self.set_window_pos_count
                            .set(self.set_window_pos_count.get().saturating_add(1));
                        self.placement_valid.set(true);
                        self.placement_point.set(PointI {
                            x: rc.left,
                            y: rc.top,
                        });
                        self.placement_size.set(size);
                    }
                }
                self.update_window_region();
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = hiword(wparam.0) as i16;
                self.scroll_by_lines(if delta > 0 { -1 } else { 1 });
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE => {
                let pt = POINT {
                    x: loword(lparam.0 as usize) as i16 as i32,
                    y: hiword(lparam.0 as usize) as i16 as i32,
                };
                self.update_hover(pt);
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = unsafe { TrackMouseEvent(&mut tracking) };
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                self.hover_index.set(None);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let pt = POINT {
                    x: loword(lparam.0 as usize) as i16 as i32,
                    y: hiword(lparam.0 as usize) as i16 as i32,
                };
                let _ = self.ensure_layout(-1.0);
                let dpi = self.dpi.get();
                let x = pixels_to_dips(pt.x, dpi);
                let y = pixels_to_dips(pt.y, dpi);
                let (nav, hit, page_index, page_count) = {
                    let layout = self.layout.borrow();
                    let content = self.content.borrow();
                    (
                        hit_test_page_navigation(&layout, x, y),
                        hit_test_candidate(&layout, x, y + self.scroll_offset.get()),
                        content.page_index,
                        content.page_count,
                    )
                };
                if let Some(next_page) = nav {
                    let allowed = if next_page {
                        page_index + 1 < page_count
                    } else {
                        page_index > 0
                    };
                    if allowed {
                        let cb = self.page_callback.borrow().clone();
                        if let Some(cb) = cb {
                            cb(next_page);
                        }
                        return LRESULT(0);
                    }
                }
                if let Some(idx) = hit {
                    let cb = self.selection_callback.borrow().clone();
                    if let Some(cb) = cb {
                        cb(idx);
                    }
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
                let _ = self.ensure_layout(-1.0);
                let dpi = self.dpi.get();
                let hit = hit_test_candidate(
                    &self.layout.borrow(),
                    pixels_to_dips(pt.x, dpi),
                    pixels_to_dips(pt.y, dpi) + self.scroll_offset.get(),
                );
                let cursor_name = if hit.is_some() { IDC_HAND } else { IDC_ARROW };
                if let Ok(cursor) = unsafe { LoadCursorW(None, cursor_name) } {
                    unsafe {
                        let _ = SetCursor(Some(cursor));
                    }
                }
                LRESULT(1)
            }
            WM_GETOBJECT => {
                if lparam.0 as i32 == UIA_ROOT_OBJECT_ID {
                    let simple: IRawElementProviderSimple = self.uia_root.borrow().to_interface();
                    return unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &simple) };
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCDESTROY => {
                self.d2d.borrow_mut().discard_render_target();
                self.visible.set(false);
                self.hwnd_raw.set(0);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

fn status_text(status: CandidateWindowStatus) -> &'static str {
    match status {
        CandidateWindowStatus::Loading => "正在获取候选…",
        CandidateWindowStatus::Offline => "后端离线，Enter 上屏拼音",
        CandidateWindowStatus::Ready => "",
    }
}

fn to_d2d_rect(r: llm_ime_fe_core::RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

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

unsafe extern "system" fn candidate_wnd_proc(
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
                    let raw_inner = unsafe { (*cs).lpCreateParams as *const CandidateWindowInner };
                    if !raw_inner.is_null() {
                        unsafe {
                            let inner = &*raw_inner;
                            inner.hwnd_raw.set(hwnd.0 as isize);
                            set_window_long_ptr(hwnd, GWLP_USERDATA, raw_inner as isize);
                        }
                    }
                }
            }
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const CandidateWindowInner };
            let result = if !ptr.is_null() {
                // Keep a local Rc clone on the stack so reentrant `destroy()` during a
                // callback cannot free `CandidateWindowInner` while handling this message.
                unsafe {
                    Rc::increment_strong_count(ptr);
                    let holder = Rc::from_raw(ptr);
                    let res = holder.handle_message(hwnd, msg, wparam, lparam);
                    drop(holder);
                    res
                }
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            };
            if msg == WM_NCDESTROY {
                unsafe {
                    set_window_long_ptr(hwnd, GWLP_USERDATA, 0);
                }
            }
            result
        }
    )
}

/// Direct2D / DirectWrite self-drawn IME candidate window (`LlmImeCandidateWindow`).
pub struct CandidateWindow {
    inner: Rc<CandidateWindowInner>,
}

impl Default for CandidateWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl CandidateWindow {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(CandidateWindowInner::new()),
        }
    }

    pub fn create(&self, owner: Option<HWND>) -> Result<()> {
        if let Some(hwnd) = self.inner.hwnd() {
            let owner_val = owner.map(|h| h.0 as isize).unwrap_or(0);
            unsafe {
                set_window_long_ptr(hwnd, GWLP_HWNDPARENT, owner_val);
            }
            return Ok(());
        }

        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?;
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
        {
            let mut d2d = self.inner.d2d.borrow_mut();
            d2d.d2d_factory = Some(d2d_factory);
            d2d.dwrite_factory = Some(dwrite_factory);
        }

        let mut module = windows::Win32::Foundation::HMODULE::default();
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(candidate_wnd_proc as *const () as *const u16),
                &mut module,
            )?;
        }
        let hinstance = HINSTANCE(module.0);

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(candidate_wnd_proc),
            hInstance: hinstance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: w!("LlmImeCandidateWindow"),
            ..Default::default()
        };
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            let err = unsafe { windows::Win32::Foundation::GetLastError() };
            if err.0 != ERROR_CLASS_ALREADY_EXISTS {
                return Err(Error::from_hresult(err.to_hresult()));
            }
        }

        let inner_ptr = Rc::as_ptr(&self.inner) as *const std::ffi::c_void;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("LlmImeCandidateWindow"),
                w!("LLM IME Candidates"),
                WS_POPUP,
                0,
                0,
                320,
                96,
                owner,
                None,
                Some(hinstance),
                Some(inner_ptr),
            )?
        };
        self.inner.hwnd_raw.set(hwnd.0 as isize);
        self.inner.hwnd_atomic.store(hwnd.0 as isize, Ordering::Release);
        if self.inner.uia_root.borrow().is_destroyed() {
            let new_root = CandidateAccessibilityRoot::new(Some(hwnd));
            if self.inner.selection_callback.borrow().is_some() {
                let uia_cb = CandidateWindowInner::make_uia_selection_callback(&self.inner);
                new_root.set_selection_callback(Some(uia_cb));
            }
            let content_snapshot = self.inner.content.borrow().clone();
            CandidateAccessibilityRoot::set_content(&new_root, content_snapshot);
            *self.inner.uia_root.borrow_mut() = new_root;
        } else {
            self.inner.uia_root.borrow().set_hwnd(Some(hwnd));
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        self.inner.dpi.set(dpi);
        self.inner.ensure_layout(0.0)
    }

    pub fn set_font_size(&self, font_size: f32) {
        let clamped = font_size.clamp(8.0, 32.0);
        {
            let mut content = self.inner.content.borrow_mut();
            if (content.font_size - clamped).abs() < f32::EPSILON {
                return;
            }
            content.font_size = clamped;
        }
        self.inner.layout_dirty.set(true);
        if let Some(hwnd) = self.inner.hwnd() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    pub fn set_layout_mode(&self, mode: CandidateLayoutMode) {
        {
            let mut content = self.inner.content.borrow_mut();
            if content.layout_mode == mode {
                return;
            }
            content.layout_mode = mode;
        }
        self.inner.layout_dirty.set(true);
        if let Some(hwnd) = self.inner.hwnd() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    pub fn layout_mode(&self) -> CandidateLayoutMode {
        self.inner.content.borrow().layout_mode
    }

    pub fn has_items(&self) -> bool {
        !self.inner.content.borrow().items.is_empty()
    }

    pub fn set_selection_callback(&self, cb: impl Fn(usize) + 'static) {
        *self.inner.selection_callback.borrow_mut() = Some(Rc::new(cb));
        let uia_cb = CandidateWindowInner::make_uia_selection_callback(&self.inner);
        self.inner.uia_root.borrow().set_selection_callback(Some(uia_cb));
    }

    pub fn set_page_callback(&self, cb: impl Fn(bool) + 'static) {
        *self.inner.page_callback.borrow_mut() = Some(Rc::new(cb));
    }

    pub fn set_content(&self, content: CandidateWindowContent) {
        *self.inner.content.borrow_mut() = content.clone();
        self.inner.hover_index.set(None);
        self.inner.scroll_offset.set(0.0);
        self.inner.viewport_height.set(0.0);
        self.inner.layout_dirty.set(true);
        self.inner.content_changed.set(true);
        let root = self.inner.uia_root.borrow().clone();
        CandidateAccessibilityRoot::set_content(&root, content);
        if let Some(hwnd) = self.inner.hwnd() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    pub fn set_viewport_height_limit(&self, height_dips: f32) {
        let limit = height_dips.max(0.0);
        self.inner.viewport_height_limit.set(limit);
        let _ = self.inner.ensure_layout(-1.0);
        let layout_height = self.inner.layout.borrow().height;
        let vh = if limit > 0.0 {
            layout_height.min(limit)
        } else {
            layout_height
        };
        self.inner.viewport_height.set(vh);
        self.inner.clamp_scroll_offset();
        if let Some(hwnd) = self.inner.hwnd() {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    pub fn scroll_by_lines(&self, lines: i32) {
        self.inner.scroll_by_lines(lines);
    }

    pub fn show_at(&self, caret_rect: RectI, show_window: bool) -> Result<()> {
        let Some(hwnd) = self.inner.hwnd() else {
            return Err(Error::from_hresult(E_UNEXPECTED));
        };
        let effective_caret =
            if caret_rect.right <= caret_rect.left || caret_rect.bottom <= caret_rect.top {
                self.inner.last_valid_caret.get().unwrap_or(caret_rect)
            } else {
                self.inner.last_valid_caret.set(Some(caret_rect));
                caret_rect
            };

        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        self.inner.dpi.set(dpi);
        if let Some(rt) = self.inner.d2d.borrow().render_target.as_ref() {
            unsafe {
                rt.SetDpi(dpi as f32, dpi as f32);
            }
        }

        let win32_caret = RECT {
            left: effective_caret.left,
            top: effective_caret.top,
            right: effective_caret.right,
            bottom: effective_caret.bottom,
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = unsafe { MonitorFromRect(&win32_caret, MONITOR_DEFAULTTONEAREST) };
        let mut screen_area = RectI {
            left: 0,
            top: 0,
            right: unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1),
            bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1),
        };
        let mut work_area = screen_area;
        if !monitor.is_invalid() && unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
            screen_area = RectI {
                left: mi.rcMonitor.left,
                top: mi.rcMonitor.top,
                right: mi.rcMonitor.right,
                bottom: mi.rcMonitor.bottom,
            };
            work_area = RectI {
                left: mi.rcWork.left,
                top: mi.rcWork.top,
                right: mi.rcWork.right,
                bottom: mi.rcWork.bottom,
            };
        }
        if let Some(pane) = get_input_pane_rect() {
            work_area = limit_work_area_for_input_pane(work_area, pane);
        }

        self.inner
            .ensure_layout(pixels_to_dips(screen_area.right - screen_area.left, dpi) / 2.0)?;

        let layout_snapshot = self.inner.layout.borrow().clone();
        let mut avail_h = pixels_to_dips(work_area.bottom - work_area.top, dpi);
        let limit = self.inner.viewport_height_limit.get();
        if limit > 0.0 {
            avail_h = avail_h.min(limit);
        }
        let vh = layout_snapshot.height.min(avail_h.max(1.0));
        self.inner.viewport_height.set(vh);
        self.inner.clamp_scroll_offset();

        let mut size = candidate_window_pixel_size(&layout_snapshot, dpi);
        size.width = size
            .width
            .min((work_area.right - work_area.left).max(1));
        size.height = ((vh * dpi as f32 / 96.0).round() as i32).max(1);

        let (pt, _) = place_candidate_window_with_gap(
            effective_caret,
            size,
            work_area,
            scale_px(4, dpi),
        );

        let was_visible = self.inner.visible.get();
        let placement_changed = !self.inner.placement_valid.get()
            || self.inner.placement_size.get() != size
            || self.inner.placement_point.get() != pt;

        if placement_changed {
            let flags = SWP_NOACTIVATE
                | if show_window && !was_visible {
                    SWP_SHOWWINDOW
                } else {
                    windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0)
                };
            unsafe {
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    pt.x,
                    pt.y,
                    size.width,
                    size.height,
                    flags,
                )?;
            }
            self.inner
                .set_window_pos_count
                .set(self.inner.set_window_pos_count.get().saturating_add(1));
            self.inner.placement_valid.set(true);
            self.inner.placement_size.set(size);
            self.inner.placement_point.set(pt);
        } else if show_window && !was_visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }

        self.inner.update_window_region();
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }

        if show_window && !was_visible {
            self.inner.visible.set(true);
            self.inner.notify_event(EVENT_OBJECT_IME_SHOW);
        } else if show_window && self.inner.content_changed.get() {
            self.inner.notify_event(EVENT_OBJECT_IME_CHANGE);
        }
        self.inner.content_changed.set(false);
        Ok(())
    }

    pub fn hide(&self) {
        self.inner.last_valid_caret.set(None);
        self.inner.placement_valid.set(false);
        let Some(hwnd) = self.inner.hwnd() else {
            return;
        };
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        self.inner.hover_index.set(None);
        if self.inner.visible.replace(false) {
            self.inner.notify_event(EVENT_OBJECT_IME_HIDE);
        }
    }

    pub fn destroy(&self) {
        self.inner.last_valid_caret.set(None);
        self.inner.hwnd_atomic.store(0, Ordering::Release);
        {
            let root = self.inner.uia_root.borrow().clone();
            CandidateAccessibilityRoot::disconnect(&root);
        }
        if let Some(hwnd) = self.inner.hwnd() {
            self.hide();
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        self.inner.d2d.borrow_mut().discard_render_target();
        self.inner.hwnd_raw.set(0);
        self.inner.visible.set(false);
        self.inner.placement_valid.set(false);
    }

    pub fn accessibility_root(&self) -> ComObject<CandidateAccessibilityRoot> {
        self.inner.uia_root.borrow().clone()
    }

    pub fn render(&self) -> Result<()> {
        self.inner.ensure_layout(-1.0)?;
        self.inner.on_paint()
    }

    pub fn hwnd(&self) -> Option<HWND> {
        self.inner.hwnd()
    }

    pub fn is_visible(&self) -> bool {
        self.inner.visible.get()
    }

    pub fn dpi(&self) -> u32 {
        self.inner.dpi.get()
    }

    pub fn scroll_offset(&self) -> f32 {
        self.inner.scroll_offset.get()
    }

    pub fn layout(&self) -> CandidateLayout {
        let _ = self.inner.ensure_layout(-1.0);
        self.inner.layout.borrow().clone()
    }

    pub fn set_window_pos_count(&self) -> usize {
        self.inner.set_window_pos_count.get()
    }

    pub fn placement_point(&self) -> Option<PointI> {
        if self.inner.placement_valid.get() {
            Some(self.inner.placement_point.get())
        } else {
            None
        }
    }

    pub fn last_valid_caret(&self) -> Option<RectI> {
        self.inner.last_valid_caret.get()
    }

    pub fn layout_rebuild_count(&self) -> usize {
        self.inner.layout_rebuild_count.get()
    }

    pub fn region_rebuild_count(&self) -> usize {
        self.inner.region_rebuild_count.get()
    }

    pub fn render_target_recreate_count(&self) -> usize {
        self.inner.render_target_recreate_count.get()
    }

    pub fn last_win_event(&self) -> Option<u32> {
        self.inner.last_win_event.get()
    }

    pub fn win_event_count(&self) -> usize {
        self.inner.win_event_count.get()
    }

    pub fn is_dark_theme(&self) -> bool {
        self.inner.is_dark_theme.get()
    }

    pub fn handle_draw_error_for_test(&self, hr: HRESULT) {
        let _ = self.inner.handle_draw_result(hr);
    }
}

impl Drop for CandidateWindow {
    fn drop(&mut self) {
        self.destroy();
    }
}
