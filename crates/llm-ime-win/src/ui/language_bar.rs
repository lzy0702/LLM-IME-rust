#![allow(clippy::collapsible_if)]

use llm_ime_fe_core::{
    build_language_bar_menu, CandidateLayoutMode, LanguageBarState, MenuCommand,
};
use llm_ime_proto::FrontendSettings;
use windows::Win32::Foundation::{COLORREF, E_FAIL, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    DrawTextW, SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_NOCLIP,
    DT_SINGLELINE, DT_VCENTER, FW_BOLD, HBITMAP, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};
use windows::Win32::UI::TextServices::{ITfMenu, TF_LBMENUF_CHECKED, TF_LBMENUF_SEPARATOR};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};
use windows_core::{w, Error, Result};

/// Single-slot `ITfSource` cookie for the language bar item sink.
pub const LANGBAR_SOURCE_COOKIE: u32 = 0x60606;

struct DcGuard(HDC);
impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct GdiObjGuard(HGDIOBJ);
impl Drop for GdiObjGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct SelectGuard {
    dc: HDC,
    prev: HGDIOBJ,
}
impl Drop for SelectGuard {
    fn drop(&mut self) {
        if !self.dc.is_invalid() && !self.prev.is_invalid() {
            unsafe {
                SelectObject(self.dc, self.prev);
            }
        }
    }
}

fn icon_size_for_dpi(dpi: u32) -> i32 {
    let eff = dpi.max(96);
    ((16i64 * eff as i64 + 48) / 96).max(16) as i32
}

/// Renders a crisp 32-bit top-down DIB `"中"`/`"英"` icon and forces `0xFF` alpha
/// on every non-zero pixel before calling `CreateIconIndirect` with a 1bpp mask.
///
/// Every call returns a freshly allocated `HICON` owned by the caller.
pub fn create_mode_hicon(ascii_mode: bool, dpi: u32) -> Result<HICON> {
    let size = icon_size_for_dpi(dpi);
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return Err(Error::from_hresult(E_FAIL));
    }
    let _dc_guard = DcGuard(dc);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let color_bmp = unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)? };
    let _color_guard = BitmapGuard(color_bmp);
    if bits_ptr.is_null() {
        return Err(Error::from_hresult(E_FAIL));
    }

    let pixel_count = (size as usize).saturating_mul(size as usize);
    unsafe {
        std::ptr::write_bytes(bits_ptr as *mut u32, 0, pixel_count);
    }

    let prev_bmp = unsafe { SelectObject(dc, color_bmp.into()) };
    let _sel_bmp = SelectGuard { dc, prev: prev_bmp };

    let font_height = -((size as f32 * 0.82).round() as i32).max(10);
    let font: HFONT = unsafe {
        CreateFontW(
            font_height,
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        )
    };
    let _font_guard = GdiObjGuard(font.into());
    let prev_font = if !font.is_invalid() {
        unsafe { SelectObject(dc, font.into()) }
    } else {
        HGDIOBJ::default()
    };
    let _sel_font = SelectGuard { dc, prev: prev_font };

    unsafe {
        SetBkMode(dc, TRANSPARENT);
        // Dark-blue glyph for Chinese mode, neutral slate for ASCII mode.
        let color = if ascii_mode { 0x0044_4444 } else { 0x00D8_5C10 };
        SetTextColor(dc, COLORREF(color));
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: size,
            bottom: size,
        };
        let label = if ascii_mode { "英" } else { "中" };
        let mut wide: Vec<u16> = label.encode_utf16().collect();
        let _ = DrawTextW(
            dc,
            &mut wide,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
        );
    }

    // Force `0xFF` alpha on every non-zero RGB pixel so GDI-drawn text is opaque on taskbar.
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u32, pixel_count) };
    let mut has_opaque = false;
    for px in pixels.iter_mut() {
        if (*px & 0x00FF_FFFF) != 0 {
            *px |= 0xFF00_0000;
            has_opaque = true;
        }
    }
    // Guarantee a valid visible icon even on headless environments without ClearType fonts.
    if !has_opaque {
        let fg = if ascii_mode { 0xFF44_4444 } else { 0xFFD8_5C10 };
        let pad = (size / 4).max(2);
        for y in pad..(size - pad) {
            for x in pad..(size - pad) {
                pixels[(y * size + x) as usize] = fg;
            }
        }
    }

    let stride_bytes = (((size + 15) / 16) * 2) as usize;
    let mask_bits = vec![0u8; stride_bytes * size as usize];
    let mask_bmp = unsafe { CreateBitmap(size, size, 1, 1, Some(mask_bits.as_ptr() as *const _)) };
    if mask_bmp.is_invalid() {
        return Err(Error::from_hresult(E_FAIL));
    }
    let _mask_guard = BitmapGuard(mask_bmp);

    let icon_info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };
    unsafe { CreateIconIndirect(&icon_info) }
}

/// Populates an `ITfMenu` with the 11-entry model produced by `llm_ime_fe_core::build_language_bar_menu`.
pub fn populate_language_bar_menu(
    menu: &ITfMenu,
    state: &LanguageBarState,
    settings: &FrontendSettings,
    layout_mode: CandidateLayoutMode,
) -> Result<()> {
    let entries = build_language_bar_menu(state, settings, layout_mode);
    for entry in entries {
        if entry.separator {
            let _ = unsafe {
                menu.AddMenuItem(
                    0,
                    TF_LBMENUF_SEPARATOR,
                    HBITMAP::default(),
                    HBITMAP::default(),
                    &[],
                    std::ptr::null_mut(),
                )
            };
            continue;
        }
        let Some(cmd) = entry.command else {
            continue;
        };
        let flags = if entry.checked { TF_LBMENUF_CHECKED } else { 0 };
        let wide: Vec<u16> = entry.text.encode_utf16().collect();
        let _ = unsafe {
            menu.AddMenuItem(
                cmd.id(),
                flags,
                HBITMAP::default(),
                HBITMAP::default(),
                &wide,
                std::ptr::null_mut(),
            )
        };
    }
    Ok(())
}

/// Maps a TSF menu item ID back to `MenuCommand`.
pub fn menu_command_from_id(id: u32) -> Option<MenuCommand> {
    MenuCommand::from_id(id)
}
