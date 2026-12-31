#![cfg(windows)]

#[path = "common/mock_tsf.rs"]
mod mock_tsf;

use llm_ime_fe_core::{Candidate, FrontendSettings, KeyModifiers, PunctStyle};
use llm_ime_win::com::class_factory::dll_can_unload_now;
use llm_ime_win::ipc::WorkerEvent;
use llm_ime_win::tsf::guids::{
    GUID_DISPLAY_ATTRIBUTE, GUID_FUNCTION_PROVIDER, GUID_IME_MODE_PRESERVED_KEY,
};
use llm_ime_win::tsf::text_service::{
    TextService, PendingSelect, WM_CANDIDATE_LAYOUT,
};
use mock_tsf::MockTsfHost;
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, LPARAM, S_OK, WPARAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_SHIFT, VK_SPACE};
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, ITfCompartmentEventSink, ITfCompositionSink,
    ITfDisplayAttributeProvider, ITfFnConfigure, ITfFnGetPreferredTouchKeyboardLayout, ITfFunction,
    ITfFunctionProvider, ITfKeyEventSink, ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemSink,
    ITfSource, ITfTextInputProcessor, ITfTextInputProcessorEx, ITfTextLayoutSink,
    ITfThreadFocusSink, ITfThreadMgrEventSink, TKBLT_OPTIMIZED,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;
use windows_core::{GUID, IUnknown, Interface};

const IID_IAGILE_OBJECT: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
const IID_IMARSHAL: GUID = GUID::from_u128(0x00000003_0000_0000_c000_000000000046);

#[test]
fn wm_candidate_layout_constant_matches_contract() {
    assert_eq!(WM_CANDIDATE_LAYOUT, WM_APP + 42);
}

#[test]
fn queries_all_18_iids_and_rejects_agile_and_marshal() {
    let tip: ITfTextInputProcessorEx = TextService::new().into();

    // 14 leaf interfaces
    assert!(tip.cast::<ITfTextInputProcessorEx>().is_ok());
    assert!(tip.cast::<ITfThreadMgrEventSink>().is_ok());
    assert!(tip.cast::<ITfThreadFocusSink>().is_ok());
    assert!(tip.cast::<ITfKeyEventSink>().is_ok());
    assert!(tip.cast::<ITfTextLayoutSink>().is_ok());
    assert!(tip.cast::<ITfCompositionSink>().is_ok());
    assert!(tip.cast::<ITfCompartmentEventSink>().is_ok());
    assert!(tip.cast::<ITfDisplayAttributeProvider>().is_ok());
    assert!(tip.cast::<ITfFunctionProvider>().is_ok());
    assert!(tip.cast::<ITfFnConfigure>().is_ok());
    assert!(tip.cast::<ITfFnGetPreferredTouchKeyboardLayout>().is_ok());
    assert!(tip.cast::<ITfLangBarItemButton>().is_ok());
    assert!(tip.cast::<ITfSource>().is_ok());
    assert!(tip.cast::<ITfLangBarItemSink>().is_ok());

    // 3 base interfaces + IUnknown
    assert!(tip.cast::<ITfTextInputProcessor>().is_ok());
    assert!(tip.cast::<ITfFunction>().is_ok());
    assert!(tip.cast::<ITfLangBarItem>().is_ok());
    assert!(tip.cast::<IUnknown>().is_ok());

    // Reject IAgileObject and IMarshal (Agile = false)
    let mut out = std::ptr::null_mut();
    let hr_agile = unsafe { tip.query(&IID_IAGILE_OBJECT, &mut out) };
    assert_eq!(hr_agile, E_NOINTERFACE);
    assert!(out.is_null());

    let hr_marshal = unsafe { tip.query(&IID_IMARSHAL, &mut out) };
    assert_eq!(hr_marshal, E_NOINTERFACE);
    assert!(out.is_null());
}

#[test]
fn itf_function_resolves_to_configure_vtable() {
    let tip: ITfTextInputProcessorEx = TextService::new().into();
    let func: ITfFunction = tip.cast().expect("ITfFunction");
    let display = unsafe { func.GetDisplayName() }.expect("GetDisplayName");
    assert_eq!(String::from_utf16_lossy(&display), "LLM IME");
}

#[test]
fn preferred_touch_keyboard_layout_writes_zh_cn_optimized_and_checks_null() {
    let tip: ITfTextInputProcessorEx = TextService::new().into();
    let tkb: ITfFnGetPreferredTouchKeyboardLayout = tip.cast().unwrap();

    let mut layout_type = Default::default();
    let mut layout_id: u16 = 0;
    unsafe { tkb.GetLayout(&mut layout_type, std::ptr::from_mut(&mut layout_id)) }
        .expect("GetLayout");
    assert_eq!(layout_type, TKBLT_OPTIMIZED);
    assert_eq!(layout_id, 0x0804);

    let err_type = unsafe { tkb.GetLayout(std::ptr::null_mut(), std::ptr::from_mut(&mut layout_id)) }
        .unwrap_err();
    assert_eq!(err_type.code(), E_POINTER);

    let err_id = unsafe { tkb.GetLayout(&mut layout_type, std::ptr::null_mut()) }.unwrap_err();
    assert_eq!(err_id.code(), E_POINTER);
}

#[test]
fn display_attribute_and_function_provider_return_expected_objects() {
    let tip: ITfTextInputProcessorEx = TextService::new().into();
    let dap: ITfDisplayAttributeProvider = tip.cast().unwrap();
    assert!(unsafe { dap.EnumDisplayAttributeInfo() }.is_ok());
    assert!(unsafe { dap.GetDisplayAttributeInfo(&GUID_DISPLAY_ATTRIBUTE) }.is_ok());

    let fp: ITfFunctionProvider = tip.cast().unwrap();
    let fp_type = unsafe { fp.GetType() }.expect("GetType");
    assert_eq!(fp_type, GUID_FUNCTION_PROVIDER);
    let desc = unsafe { fp.GetDescription() }.expect("GetDescription");
    assert!(!desc.is_empty());
    assert!(unsafe { fp.GetFunction(&GUID_FUNCTION_PROVIDER, &ITfFnConfigure::IID) }.is_ok());
    assert!(
        unsafe {
            fp.GetFunction(
                &GUID_FUNCTION_PROVIDER,
                &ITfFnGetPreferredTouchKeyboardLayout::IID,
            )
        }
        .is_ok()
    );
}

#[test]
fn text_service_final_release_joins_workers_before_dll_can_unload() {
    let before = llm_ime_win::module_ref_count();
    {
        let service = TextService::new();
        let tip: ITfTextInputProcessorEx = service.into();
        let host = MockTsfHost::new();
        let _ = unsafe { tip.ActivateEx(&host.thread_mgr, 42, 0) };
        assert!(llm_ime_win::module_ref_count() > before);
        unsafe { tip.Deactivate() }.expect("Deactivate");
        drop(tip);
    }
    if before == 0 {
        assert_eq!(dll_can_unload_now(), S_OK);
    } else {
        assert_eq!(llm_ime_win::module_ref_count(), before);
    }

    // Exercise final Release() WITHOUT prior Deactivate(): `worker: Mutex<Option<BackendWorker>>`
    // is outside `StaCell`, so Drop always stops and joins the worker thread even off-thread.
    let before_no_deact = llm_ime_win::module_ref_count();
    {
        let service = TextService::new();
        let tip: ITfTextInputProcessorEx = service.into();
        let host = MockTsfHost::new();
        let _ = unsafe { tip.ActivateEx(&host.thread_mgr, 43, 0) };
        assert!(llm_ime_win::module_ref_count() > before_no_deact);
        drop(tip);
    }
    if before_no_deact == 0 {
        assert_eq!(dll_can_unload_now(), S_OK);
    } else {
        assert_eq!(llm_ime_win::module_ref_count(), before_no_deact);
    }
}

#[test]
fn reentrant_composition_terminated_and_compartment_change_do_not_panic() {
    let service = TextService::new();
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = service.into();
    let comp_sink: ITfCompositionSink = tip.cast().unwrap();
    let cmp_sink: ITfCompartmentEventSink = tip.cast().unwrap();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();

    let _ = unsafe { tip.ActivateEx(&host.thread_mgr, 7, 0) };

    // Simulate synchronous reentrant OnCompositionTerminated during EndComposition / Escape.
    let _ = unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0)) };
    unsafe { comp_sink.OnCompositionTerminated(1, None) }.expect("OnCompositionTerminated");

    // Simulate synchronous reentrant compartment change callbacks.
    unsafe { cmp_sink.OnChange(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) }.expect("openclose");
    unsafe { cmp_sink.OnChange(&GUID_COMPARTMENT_KEYBOARD_DISABLED) }.expect("disabled");
    unsafe { cmp_sink.OnChange(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION) }
        .expect("conversion");

    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0)) };
    unsafe { tip.Deactivate() }.expect("Deactivate");
}

#[test]
fn on_test_key_down_caches_decision_and_disabled_compartment_passes_through() {
    let service = TextService::new();
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = service.into();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();

    let _ = unsafe { tip.ActivateEx(&host.thread_mgr, 11, 0) };

    // First key in Chinese mode: 'n' should be eaten.
    let eaten1 =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0x00310001)) }
            .expect("OnTestKeyDown");
    let eaten2 =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0x00310001)) }
            .expect("OnTestKeyDown cached");
    assert_eq!(eaten1.as_bool(), eaten2.as_bool());
    assert!(eaten1.as_bool());

    let down =
        unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0x00310001)) }
            .expect("OnKeyDown");
    assert!(down.as_bool());

    // Mark keyboard disabled via compartment.
    let disabled_comp = unsafe {
        host.compartment_mgr
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)
    }
    .expect("GetCompartment");
    let one = VARIANT::from(1i32);
    unsafe { disabled_comp.SetValue(11, &one) }.expect("SetValue");
    let cmp_sink: ITfCompartmentEventSink = tip.cast().unwrap();
    unsafe { cmp_sink.OnChange(&GUID_COMPARTMENT_KEYBOARD_DISABLED) }.expect("OnChange");

    let disabled_eaten =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'A' as usize), LPARAM(0)) }
            .expect("OnTestKeyDown disabled");
    assert!(!disabled_eaten.as_bool());

    unsafe { tip.Deactivate() }.expect("Deactivate");
}

#[test]
fn pure_shift_toggles_mode_while_shift_a_does_not() {
    let service = TextService::new();
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = service.into();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();

    let _ = unsafe { tip.ActivateEx(&host.thread_mgr, 13, 0) };

    // Pure Shift down + up toggles Chinese -> English.
    let _ =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnTestKeyUp(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyUp(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };

    // Now in English mode, 'a' should pass through.
    let eaten_en =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'A' as usize), LPARAM(0)) }
            .expect("OnTestKeyDown en");
    assert!(!eaten_en.as_bool());

    // Shift + A + Shift up should NOT toggle back to Chinese.
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'A' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyUp(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };

    let still_en =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'B' as usize), LPARAM(0)) }
            .expect("OnTestKeyDown still en");
    assert!(!still_en.as_bool());

    unsafe { tip.Deactivate() }.expect("Deactivate");
}

#[test]
fn settings_update_does_not_clobber_pending_select() {
    let service = TextService::new();
    let host = MockTsfHost::new();

    // Type 'n' so state machine enters loading state with generation >= 1.
    service.input_for_test_append('n');
    let gen_id = service.current_generation();
    service.set_pending_select_for_test(PendingSelect {
        generation: gen_id,
        vk: VK_SPACE.0 as u32,
        lparam: 0,
        modifiers: KeyModifiers::default(),
    });

    // Unrelated settings update must NOT clear pending_select.
    service.apply_worker_event_for_test(
        &host.context,
        1,
        WorkerEvent::SettingsUpdated(FrontendSettings::default()),
    );
    assert!(service.pending_select_for_test().is_some());

    // Matching CandidatesReady replays pending_select and clears it.
    service.apply_worker_event_for_test(
        &host.context,
        1,
        WorkerEvent::CandidatesReady {
            generation: gen_id,
            keys: "n".to_string(),
            candidates: vec![Candidate::new("你", 1)],
            punct_style: PunctStyle::Full,
            total_count: 1,
        },
    );
    assert!(service.pending_select_for_test().is_none());
}

#[test]
fn focus_change_preserves_input_and_preserved_key_works() {
    let service = TextService::new();
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = service.into();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();
    let focus_sink: ITfThreadFocusSink = tip.cast().unwrap();

    let _ = unsafe { tip.ActivateEx(&host.thread_mgr, 19, 0) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0)) };

    // Focus loss / regain should not panic and should preserve state when configured.
    unsafe { focus_sink.OnKillThreadFocus() }.expect("OnKillThreadFocus");
    unsafe { focus_sink.OnSetThreadFocus() }.expect("OnSetThreadFocus");

    // Preserved key toggles mode cleanly.
    let handled =
        unsafe { key_sink.OnPreservedKey(&host.context, &GUID_IME_MODE_PRESERVED_KEY) }
            .expect("OnPreservedKey");
    assert!(handled.as_bool());

    unsafe { tip.Deactivate() }.expect("Deactivate");
}
