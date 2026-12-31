#![cfg(windows)]

use std::collections::HashSet;
use std::ptr;
use std::sync::Arc;
use std::thread;

use llm_ime_win::com::class_factory::{dll_can_unload_now, dll_get_class_object, ClassFactory};
use llm_ime_win::dll_state::ModuleRefGuard;
use llm_ime_win::sta_cell::StaCell;
use llm_ime_win::tsf::display_attribute::DisplayAttributeEnum;
use llm_ime_win::tsf::guids::{tsf_categories, GUID_DISPLAY_ATTRIBUTE, GUID_TEXT_SERVICE_CLSID};
use windows::Win32::Foundation::{
    E_INVALIDARG, E_POINTER, RPC_E_WRONG_THREAD, S_FALSE, S_OK,
};
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::UI::TextServices::{
    IEnumTfDisplayAttributeInfo, ITfDisplayAttributeInfo, TF_ATTR_INPUT, TF_DISPLAYATTRIBUTE,
    TF_LS_SOLID,
};
use windows_core::{GUID, IUnknown, Interface};

// IID_IAgileObject: {94EA2B94-E9CC-49E0-C0FF-EE64CA8F5B90}
const IID_IAGILE_OBJECT: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
// IID_IMarshal: {00000003-0000-0000-C000-000000000046}
const IID_IMARSHAL: GUID = GUID::from_u128(0x00000003_0000_0000_c000_000000000046);

#[test]
fn sta_cell_allows_same_thread_and_rejects_other_thread() {
    let cell = Arc::new(StaCell::new(42u32));
    assert_eq!(*cell.get().expect("same thread access should succeed"), 42);

    let cloned = Arc::clone(&cell);
    let err = thread::spawn(move || cloned.get().unwrap_err())
        .join()
        .expect("worker thread should not panic");
    assert_eq!(err.code(), RPC_E_WRONG_THREAD);
}

#[test]
fn class_factory_rejects_agile_and_marshal_interfaces() {
    let factory: IClassFactory = ClassFactory::new().into();
    let mut out = ptr::null_mut();

    let hr_agile = unsafe { factory.query(&IID_IAGILE_OBJECT, &mut out) };
    assert!(hr_agile.is_err());
    assert!(out.is_null());

    let hr_marshal = unsafe { factory.query(&IID_IMARSHAL, &mut out) };
    assert!(hr_marshal.is_err());
    assert!(out.is_null());

    let hr_factory = unsafe { factory.query(&IClassFactory::IID, &mut out) };
    assert_eq!(hr_factory, S_OK);
    assert!(!out.is_null());
    unsafe {
        drop(IUnknown::from_raw(out));
    }
}

#[test]
fn enum_display_attribute_null_out_pointers_safe() {
    let enumerator: IEnumTfDisplayAttributeInfo = DisplayAttributeEnum::new().into();

    // Call raw COM vtable directly to test exact Next(1, null, null) safety without
    // constructing an invalid Rust slice.
    let hr_null = unsafe {
        (enumerator.vtable().Next)(enumerator.as_raw(), 1, ptr::null_mut(), ptr::null_mut())
    };
    assert!(hr_null == E_INVALIDARG || hr_null == E_POINTER);

    let mut items: [Option<ITfDisplayAttributeInfo>; 2] = [None, None];
    let mut fetched = 0u32;
    let hr_next = unsafe {
        (enumerator.vtable().Next)(
            enumerator.as_raw(),
            2,
            items.as_mut_ptr().cast(),
            &mut fetched,
        )
    };
    assert_eq!(hr_next, S_FALSE);
    assert_eq!(fetched, 1);

    let info = items[0].as_ref().expect("first display attribute item");
    let guid = unsafe { info.GetGUID().expect("GetGUID should succeed") };
    assert_eq!(guid, GUID_DISPLAY_ATTRIBUTE);

    let mut attr = TF_DISPLAYATTRIBUTE::default();
    unsafe {
        info.GetAttributeInfo(&mut attr)
            .expect("GetAttributeInfo should succeed")
    };
    assert_eq!(attr.lsStyle, TF_LS_SOLID);
    assert_eq!(attr.bAttr, TF_ATTR_INPUT);
    assert!(items[1].is_none());
}

#[test]
fn tsf_categories_has_exactly_13_unique_entries() {
    let cats = tsf_categories();
    assert_eq!(cats.len(), 13);
    let unique: HashSet<[u8; 16]> = cats
        .iter()
        .map(|g| {
            let mut b = [0u8; 16];
            b[0..4].copy_from_slice(&g.data1.to_le_bytes());
            b[4..6].copy_from_slice(&g.data2.to_le_bytes());
            b[6..8].copy_from_slice(&g.data3.to_le_bytes());
            b[8..16].copy_from_slice(&g.data4);
            b
        })
        .collect();
    assert_eq!(unique.len(), 13);
}

#[test]
fn module_ref_guard_flips_dll_can_unload_now() {
    let before = llm_ime_win::dll_state::module_ref_count();
    {
        let _guard = ModuleRefGuard::new();
        assert_eq!(llm_ime_win::dll_state::module_ref_count(), before + 1);
        assert_eq!(dll_can_unload_now(), S_FALSE);
    }
    let after = llm_ime_win::dll_state::module_ref_count();
    if after == 0 {
        assert_eq!(dll_can_unload_now(), S_OK);
    }
}

#[test]
fn dll_get_class_object_returns_factory_for_known_clsid() {
    let mut out = ptr::null_mut();
    let hr =
        unsafe { dll_get_class_object(&GUID_TEXT_SERVICE_CLSID, &IClassFactory::IID, &mut out) };
    assert_eq!(hr, S_OK);
    assert!(!out.is_null());
    unsafe {
        drop(IClassFactory::from_raw(out));
    }
}
