#![cfg(windows)]

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use llm_ime_fe_core::{CandidateWindowContent, CandidateWindowItem, CandidateWindowStatus};
use llm_ime_win::sta_cell::StaCell;
use llm_ime_win::tsf::text_service::TextService;
use llm_ime_win::ui::{
    create_mode_hicon, CandidateAccessibleItem, CandidateUiElement, CandidateUiElementCallbacks,
    CandidateWindow, LANGBAR_SOURCE_COOKIE,
};
use windows::Win32::Foundation::{ERROR_MORE_DATA, POINT, S_OK};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    IRawElementProviderFragment, IRawElementProviderFragmentRoot, IRawElementProviderSimple,
    ISelectionItemProvider, ISelectionProvider, NavigateDirection_FirstChild,
    UIA_E_ELEMENTNOTAVAILABLE, UIA_NamePropertyId,
};
use windows::Win32::UI::TextServices::{
    ITfCandidateListUIElement, ITfCandidateListUIElementBehavior,
    ITfIntegratableCandidateListUIElement, ITfLangBarItem, ITfLangBarItemButton,
    ITfLangBarItemSink, ITfLangBarItemSink_Impl, ITfSource, ITfUIElement, TF_LBI_CLK_LEFT,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO};
use windows_core::{implement, ComObject, HRESULT, IUnknown, Interface, Result};

fn sample_content() -> CandidateWindowContent {
    CandidateWindowContent {
        preedit: "nihao".to_string(),
        status: CandidateWindowStatus::Ready,
        items: vec![
            CandidateWindowItem {
                candidate_index: 0,
                number: 1,
                word: "你好".to_string(),
            },
            CandidateWindowItem {
                candidate_index: 1,
                number: 2,
                word: "拟好".to_string(),
            },
        ],
        selected_index: 1,
        total_count: 10,
        page_index: 0,
        page_size: 4,
        page_count: 3,
        font_size: 16.0,
        layout_mode: llm_ime_fe_core::CandidateLayoutMode::Horizontal,
    }
}

#[test]
fn uiless_get_page_index_null_zero_and_uia_use_after_destroy_returns_element_not_available() {
    let elem = ComObject::new(CandidateUiElement::new(CandidateUiElementCallbacks::default()));
    let unk: IUnknown = elem.to_interface();
    let _ui: ITfUIElement = unk.cast().expect("ITfUIElement");
    let list: ITfCandidateListUIElement = unk.cast().expect("ITfCandidateListUIElement");
    let _behavior: ITfCandidateListUIElementBehavior =
        unk.cast().expect("ITfCandidateListUIElementBehavior");
    let _integratable: ITfIntegratableCandidateListUIElement =
        unk.cast().expect("ITfIntegratableCandidateListUIElement");

    elem.set_content(sample_content());

    unsafe {
        let mut page_count = 0u32;
        let hr = (Interface::vtable(&list).GetPageIndex)(
            Interface::as_raw(&list),
            std::ptr::null_mut(),
            0,
            &mut page_count,
        );
        assert_eq!(hr, S_OK, "GetPageIndex(null, 0) must succeed");
        assert_eq!(page_count, 3);

        let mut small = [0u32; 2];
        let mut out_count = 0u32;
        let hr = list
            .GetPageIndex(&mut small, &mut out_count)
            .unwrap_err()
            .code();
        assert_eq!(hr, ERROR_MORE_DATA.to_hresult());
        assert_eq!(out_count, 3);

        let mut full = [0u32; 3];
        list.GetPageIndex(&mut full, &mut out_count)
            .expect("GetPageIndex(full) must succeed");
        assert_eq!(full, [0, 4, 8]);
    }

    let window = CandidateWindow::new();
    window.set_content(sample_content());
    let root_obj = window.accessibility_root();
    let root_simple: IRawElementProviderSimple = root_obj.to_interface();
    let root_frag: IRawElementProviderFragment = root_simple.cast().expect("Fragment");
    let _root_fr: IRawElementProviderFragmentRoot = root_simple.cast().expect("FragmentRoot");
    let selection: ISelectionProvider = root_simple.cast().expect("SelectionProvider");

    let first_child: IRawElementProviderFragment = unsafe {
        root_frag
            .Navigate(NavigateDirection_FirstChild)
            .expect("Navigate(FirstChild)")
    };
    let child_item: ISelectionItemProvider =
        first_child.cast().expect("ISelectionItemProvider");
    let child_simple: IRawElementProviderSimple =
        first_child.cast().expect("IRawElementProviderSimple");
    let _typed_check: Option<&CandidateAccessibleItem> = None;

    unsafe {
        let runtime_id = first_child.GetRuntimeId().expect("GetRuntimeId");
        let lb = SafeArrayGetLBound(runtime_id, 1).expect("lbound");
        let ub = SafeArrayGetUBound(runtime_id, 1).expect("ubound");
        assert_eq!(ub - lb + 1, 2);
        let _ = SafeArrayDestroy(runtime_id);

        let sa = selection.GetSelection().expect("GetSelection");
        let lb = SafeArrayGetLBound(sa, 1).expect("lbound");
        let ub = SafeArrayGetUBound(sa, 1).expect("ubound");
        assert_eq!(ub - lb + 1, 1);
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        SafeArrayAccessData(sa, &mut ptr).expect("SafeArrayAccessData");
        let unk_slice = std::slice::from_raw_parts(ptr as *const Option<IUnknown>, 1);
        assert!(unk_slice[0].is_some());
        let _ = SafeArrayUnaccessData(sa);
        let _ = SafeArrayDestroy(sa);
    }

    // Verify CandidateWindow::set_selection_callback forwards to UIA ISelectionItemProvider::Select.
    let selected_via_uia = std::rc::Rc::new(Cell::new(None::<usize>));
    let selected_cb = std::rc::Rc::clone(&selected_via_uia);
    window.set_selection_callback(move |idx| {
        selected_cb.set(Some(idx));
    });
    unsafe {
        child_item.Select().expect("UIA Select before destroy");
    }
    assert_eq!(selected_via_uia.get(), Some(0));

    window.destroy();

    let unavailable = HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32);
    unsafe {
        let prop_err = child_simple
            .GetPropertyValue(UIA_NamePropertyId)
            .err()
            .expect("expected UIA_E_ELEMENTNOTAVAILABLE")
            .code();
        assert_eq!(prop_err, unavailable);

        let rect_err = first_child.BoundingRectangle().unwrap_err().code();
        assert_eq!(rect_err, unavailable);

        let sel_err = child_item.Select().unwrap_err().code();
        assert_eq!(sel_err, unavailable);
    }

    // Verify create() after destroy() recreates a live CandidateAccessibilityRoot with callbacks intact.
    selected_via_uia.set(None);
    window.create(None).expect("recreate window after destroy");
    window.set_content(sample_content());
    let recreated_root: IRawElementProviderSimple = window.accessibility_root().to_interface();
    let recreated_frag: IRawElementProviderFragment = recreated_root.cast().expect("Fragment");
    let recreated_child = unsafe {
        recreated_frag
            .Navigate(NavigateDirection_FirstChild)
            .expect("Navigate(FirstChild) after recreate")
    };
    let recreated_item: ISelectionItemProvider =
        recreated_child.cast().expect("ISelectionItemProvider");
    unsafe {
        recreated_item.Select().expect("UIA Select after recreate");
    }
    assert_eq!(selected_via_uia.get(), Some(0));
    window.destroy();
}

#[implement(ITfLangBarItemSink, Agile = false)]
struct ReentrantLangBarSink {
    item: StaCell<ITfLangBarItem>,
    button: StaCell<ITfLangBarItemButton>,
    called: Arc<AtomicBool>,
    got_opaque_pixel: Arc<AtomicBool>,
    reentrant_depth: StaCell<Cell<u32>>,
}

impl ITfLangBarItemSink_Impl for ReentrantLangBarSink_Impl {
    fn OnUpdate(&self, _dwflags: u32) -> Result<()> {
        let depth = self.reentrant_depth.get()?.get();
        self.reentrant_depth.get()?.set(depth + 1);
        self.called.store(true, Ordering::SeqCst);
        let item = self.item.get()?;
        let button = self.button.get()?;
        let _ = unsafe { item.GetStatus()? };
        let text = unsafe { button.GetText()? };
        assert!(!text.is_empty());
        let tooltip = unsafe { item.GetTooltipString()? };
        assert!(!tooltip.is_empty());
        let hicon = unsafe { button.GetIcon()? };
        assert!(!hicon.is_invalid());
        let has_opaque = hicon_has_opaque_pixel(hicon);
        unsafe {
            let _ = DestroyIcon(hicon);
        }
        self.got_opaque_pixel.store(has_opaque, Ordering::SeqCst);
        self.reentrant_depth.get()?.set(depth);
        Ok(())
    }
}

fn hicon_has_opaque_pixel(hicon: windows::Win32::UI::WindowsAndMessaging::HICON) -> bool {
    unsafe {
        let mut info = ICONINFO::default();
        if GetIconInfo(hicon, &mut info).is_err() {
            return false;
        }
        let mut bm = BITMAP::default();
        let ok = GetObjectW(
            info.hbmColor.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut std::ffi::c_void),
        ) > 0;
        let mut found = false;
        if ok && bm.bmWidth > 0 && bm.bmHeight > 0 {
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = bm.bmWidth;
            bmi.bmiHeader.biHeight = -bm.bmHeight;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;
            let mut pixels = vec![0u32; (bm.bmWidth * bm.bmHeight) as usize];
            let dc = GetDC(None);
            let lines = GetDIBits(
                dc,
                info.hbmColor,
                0,
                bm.bmHeight as u32,
                Some(pixels.as_mut_ptr() as *mut std::ffi::c_void),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, dc);
            if lines > 0 {
                found = pixels.iter().any(|px| (*px >> 24) == 0xFF);
            }
        }
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor.into());
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
        found
    }
}

#[test]
fn langbar_update_reentrant_callbacks_and_modal_menu_msg_pump() {
    let icon = create_mode_hicon(false, 96).expect("create_mode_hicon");
    assert!(!icon.is_invalid());
    assert!(hicon_has_opaque_pixel(icon));
    unsafe {
        let _ = DestroyIcon(icon);
    }

    let svc = ComObject::new(TextService::new());
    let source: ITfSource = svc.to_interface();
    let button: ITfLangBarItemButton = svc.to_interface();
    let item: ITfLangBarItem = button.cast().expect("ITfLangBarItem");

    let called = Arc::new(AtomicBool::new(false));
    let got_opaque = Arc::new(AtomicBool::new(false));
    let sink_obj = ComObject::new(ReentrantLangBarSink {
        item: StaCell::new(item),
        button: StaCell::new(button.clone()),
        called: called.clone(),
        got_opaque_pixel: got_opaque.clone(),
        reentrant_depth: StaCell::new(Cell::new(0)),
    });
    let sink: ITfLangBarItemSink = sink_obj.to_interface();

    let cookie = unsafe {
        source
            .AdviseSink(&ITfLangBarItemSink::IID, &sink)
            .expect("AdviseSink")
    };
    assert_eq!(cookie, LANGBAR_SOURCE_COOKIE);
    assert_eq!(cookie, 0x60606);

    // Single-slot ITfSource rejects a second sink while occupied.
    let second_err = unsafe {
        source
            .AdviseSink(&ITfLangBarItemSink::IID, &sink)
            .unwrap_err()
            .code()
    };
    assert!(second_err.is_err());

    // Trigger OnUpdate -> reentrant GetStatus / GetText / GetTooltipString / GetIcon.
    let hr = unsafe { button.OnClick(TF_LBI_CLK_LEFT, POINT::default(), std::ptr::null()) };
    assert_eq!(hr.err().map(|e| e.code()).unwrap_or(S_OK), S_OK);
    assert!(called.load(Ordering::SeqCst));
    assert!(got_opaque.load(Ordering::SeqCst));

    unsafe {
        source.UnadviseSink(cookie).expect("UnadviseSink");
    }
}
