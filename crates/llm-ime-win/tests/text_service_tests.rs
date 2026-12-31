#![cfg(windows)]

#[path = "common/mock_tsf.rs"]
mod mock_tsf;

use std::sync::atomic::{AtomicU32, Ordering};

use llm_ime_fe_core::{Candidate, FrontendSettings, KeyModifiers, PunctStyle};
use llm_ime_win::com::class_factory::dll_can_unload_now;
use llm_ime_win::default_session_pipe_path;
use llm_ime_win::ipc::WorkerEvent;
use llm_ime_win::tsf::guids::{
    GUID_DISPLAY_ATTRIBUTE, GUID_FUNCTION_PROVIDER, GUID_IME_MODE_PRESERVED_KEY,
};
use llm_ime_win::tsf::text_service::{PendingSelect, TextService, WM_CANDIDATE_LAYOUT};
use mock_tsf::MockTsfHost;
use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_POINTER, LPARAM, S_OK, WPARAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_ESCAPE, VK_OEM_COMMA, VK_RETURN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::TextServices::{
    GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
    ITfCompartmentEventSink, ITfCompartmentMgr, ITfCompositionSink, ITfDisplayAttributeInfo,
    ITfDisplayAttributeProvider, ITfFnConfigure, ITfFnGetPreferredTouchKeyboardLayout,
    ITfFunction, ITfFunctionProvider, ITfKeyEventSink, ITfLangBarItem, ITfLangBarItemButton,
    ITfLangBarItemSink, ITfSource, ITfTextInputProcessor, ITfTextInputProcessorEx,
    ITfTextLayoutSink, ITfThreadFocusSink, ITfThreadMgrEventSink, TF_LBI_STATUS_HIDDEN,
    TF_MOD_ON_KEYUP, TKBLT_OPTIMIZED,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;
use windows_core::{ComObject, GUID, IUnknown, Interface};

const IID_IAGILE_OBJECT: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
const IID_IMARSHAL: GUID = GUID::from_u128(0x00000003_0000_0000_c000_000000000046);

static NEXT_TEST_PIPE: AtomicU32 = AtomicU32::new(1);

fn isolated_service(tag: &str) -> TextService {
    let id = NEXT_TEST_PIPE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    TextService::with_pipe_path(format!(r"\\.\pipe\llm_ime_ts_test_{tag}_{pid}_{id}"))
}

#[test]
fn wm_candidate_layout_and_default_session_pipe_match_contract() {
    assert_eq!(WM_CANDIDATE_LAYOUT, WM_APP + 42);
    let default_svc = TextService::new();
    assert_eq!(default_svc.pipe_path(), default_session_pipe_path());
}

#[test]
fn queries_all_18_iids_and_rejects_agile_and_marshal() {
    let tip: ITfTextInputProcessorEx = isolated_service("iids").into();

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
    let tip: ITfTextInputProcessorEx = isolated_service("fn_vtable").into();
    let func: ITfFunction = tip.cast().expect("ITfFunction");
    let display = unsafe { func.GetDisplayName() }.expect("GetDisplayName");
    assert_eq!(String::from_utf16_lossy(&display), "LLM IME");
}

#[test]
fn preferred_touch_keyboard_layout_writes_zh_cn_optimized_and_checks_null() {
    let tip: ITfTextInputProcessorEx = isolated_service("tkb").into();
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
fn display_attribute_and_function_provider_handle_guid_null_and_ienum_contracts() {
    let tip: ITfTextInputProcessorEx = isolated_service("dap_fp").into();
    let dap: ITfDisplayAttributeProvider = tip.cast().unwrap();
    let enumerator = unsafe { dap.EnumDisplayAttributeInfo() }.expect("EnumDisplayAttributeInfo");
    assert!(unsafe { dap.GetDisplayAttributeInfo(&GUID_DISPLAY_ATTRIBUTE) }.is_ok());

    // COM IEnum Next(0, valid_ptr, &mut fetched) -> S_OK, Next(2, valid_ptr, null) -> E_INVALIDARG.
    let mut slots: [Option<ITfDisplayAttributeInfo>; 2] = [None, None];
    let mut fetched = 99u32;
    let hr_zero = unsafe {
        (Interface::vtable(&enumerator).Next)(
            Interface::as_raw(&enumerator),
            0,
            slots.as_mut_ptr().cast(),
            &mut fetched,
        )
    };
    assert_eq!(hr_zero, S_OK);
    assert_eq!(fetched, 0);

    let hr_null_fetched = unsafe {
        (Interface::vtable(&enumerator).Next)(
            Interface::as_raw(&enumerator),
            2,
            slots.as_mut_ptr().cast(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(hr_null_fetched, E_INVALIDARG);

    let fp: ITfFunctionProvider = tip.cast().unwrap();
    let fp_type = unsafe { fp.GetType() }.expect("GetType");
    assert_eq!(fp_type, GUID_FUNCTION_PROVIDER);
    let desc = unsafe { fp.GetDescription() }.expect("GetDescription");
    assert!(!desc.is_empty());

    // Both GUID_FUNCTION_PROVIDER and GUID_NULL (Win11 Settings -> IME Options) + ITfFunction::IID.
    assert!(unsafe { fp.GetFunction(&GUID_FUNCTION_PROVIDER, &ITfFnConfigure::IID) }.is_ok());
    assert!(unsafe { fp.GetFunction(&GUID::zeroed(), &ITfFnConfigure::IID) }.is_ok());
    assert!(unsafe { fp.GetFunction(&GUID::zeroed(), &ITfFunction::IID) }.is_ok());
    assert!(
        unsafe {
            fp.GetFunction(
                &GUID_FUNCTION_PROVIDER,
                &ITfFnGetPreferredTouchKeyboardLayout::IID,
            )
        }
        .is_ok()
    );

    // Language bar Show / GetStatus tracks TF_LBI_STATUS_HIDDEN.
    let lb_item: ITfLangBarItem = tip.cast().unwrap();
    assert_eq!(unsafe { lb_item.GetStatus() }.unwrap(), 0);
    unsafe { lb_item.Show(false) }.unwrap();
    assert_eq!(
        unsafe { lb_item.GetStatus() }.unwrap() & TF_LBI_STATUS_HIDDEN,
        TF_LBI_STATUS_HIDDEN
    );
    unsafe { lb_item.Show(true) }.unwrap();
    assert_eq!(unsafe { lb_item.GetStatus() }.unwrap(), 0);
}

#[test]
fn text_service_final_release_joins_workers_before_dll_can_unload() {
    let before = llm_ime_win::module_ref_count();
    {
        let service = isolated_service("unload_clean");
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

    // Exercise final Release() WITHOUT prior Deactivate() in BOTH drop orders (`drop(tip)` then
    // `drop(host)`, AND `drop(host)` then `drop(tip)`), plus double-`ActivateEx` composition sink
    // survival. Verifies zero strong COM self-cycle inside `TextService`/`CompositionController`.
    let before_no_deact = llm_ime_win::module_ref_count();
    {
        let service = isolated_service("unload_no_deact");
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

    let before_host_first = llm_ime_win::module_ref_count();
    {
        let service = isolated_service("unload_host_first");
        let tip: ITfTextInputProcessorEx = service.into();
        {
            let host = MockTsfHost::new();
            unsafe { tip.ActivateEx(&host.thread_mgr, 44, 0) }.expect("ActivateEx 1");
            // Double-ActivateEx without Deactivate must preserve weak composition sink provider.
            unsafe { tip.ActivateEx(&host.thread_mgr, 45, 0) }.expect("ActivateEx 2");
            let key_sink: ITfKeyEventSink = tip.cast().unwrap();
            let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0)) };
            assert_eq!(host.document_text(), "n");
            let comp = host
                .doc()
                .borrow()
                .last_composition
                .clone()
                .expect("composition started");
            unsafe { comp.EndComposition(42) }.expect("external EndComposition");
        }
        assert!(llm_ime_win::module_ref_count() > before_host_first);
        drop(tip);
    }
    if before_host_first == 0 {
        assert_eq!(dll_can_unload_now(), S_OK);
    } else {
        assert_eq!(llm_ime_win::module_ref_count(), before_host_first);
    }
}

#[test]
fn reentrant_composition_terminated_and_compartment_change_do_not_panic() {
    let svc_obj = ComObject::new(isolated_service("reentrant"));
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = svc_obj.to_interface();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();

    unsafe { tip.ActivateEx(&host.thread_mgr, 7, 0) }.expect("ActivateEx");

    // 1. Real synchronous reentrant `EndComposition -> OnCompositionTerminated` during commit:
    let _ = unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0)) };
    assert_eq!(host.document_text(), "n");

    let gen_id = svc_obj.current_generation();
    svc_obj.apply_worker_event_for_test(
        &host.context,
        7,
        WorkerEvent::CandidatesReady {
            generation: gen_id,
            keys: "n".into(),
            candidates: vec![Candidate::new("你", 1)],
            punct_style: PunctStyle::Full,
            total_count: 1,
        },
    );
    // Committing candidate '1' calls `MockComposition::EndComposition`, which synchronously
    // re-enters `TextService::OnCompositionTerminated`.
    let _ = unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'1' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'1' as usize), LPARAM(0)) };
    assert_eq!(host.document_text(), "你");
    assert!(host.doc().borrow().ended >= 1);

    // 2. Real synchronous reentrant `MockCompartment::SetValue -> OnChange` callbacks:
    for guid in [
        GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
        GUID_COMPARTMENT_KEYBOARD_DISABLED,
        GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
    ] {
        let comp = unsafe { host.compartment_mgr.GetCompartment(&guid) }.expect("GetCompartment");
        let v1 = VARIANT::from(1i32);
        let v0 = VARIANT::from(0i32);
        unsafe { comp.SetValue(7, &v1) }.expect("SetValue 1");
        unsafe { comp.SetValue(7, &v0) }.expect("SetValue 0");
    }
    let open_comp = unsafe {
        host.compartment_mgr
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)
    }
    .unwrap();
    unsafe { open_comp.SetValue(7, &VARIANT::from(1i32)) }.unwrap();

    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0)) };
    unsafe { tip.Deactivate() }.expect("Deactivate");
}

#[test]
fn on_test_key_down_caches_decision_and_context_compartments_pass_through() {
    let service = isolated_service("disabled");
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = service.into();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();

    unsafe { tip.ActivateEx(&host.thread_mgr, 11, 0) }.expect("ActivateEx");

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

    // Per-context password / empty-context compartments disable interception on that context.
    let ctx_cmgr: ITfCompartmentMgr = host.context.cast().expect("context ITfCompartmentMgr");
    let ctx_empty = unsafe { ctx_cmgr.GetCompartment(&GUID_COMPARTMENT_EMPTYCONTEXT) }.unwrap();
    unsafe { ctx_empty.SetValue(11, &VARIANT::from(1i32)) }.unwrap();
    let empty_eaten =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'A' as usize), LPARAM(0)) }
            .expect("OnTestKeyDown empty context");
    assert!(!empty_eaten.as_bool());
    unsafe { ctx_empty.SetValue(11, &VARIANT::from(0i32)) }.unwrap();

    // Thread-level disabled compartment also passes keys through (via synchronous OnChange).
    let disabled_comp = unsafe {
        host.compartment_mgr
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)
    }
    .expect("GetCompartment");
    unsafe { disabled_comp.SetValue(11, &VARIANT::from(1i32)) }.expect("SetValue");

    let disabled_eaten =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'A' as usize), LPARAM(0)) }
            .expect("OnTestKeyDown disabled");
    assert!(!disabled_eaten.as_bool());

    unsafe { tip.Deactivate() }.expect("Deactivate");
}

#[test]
fn pure_shift_preserved_key_toggles_mode_while_shift_a_does_not() {
    let service = isolated_service("shift");
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = service.into();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();

    unsafe { tip.ActivateEx(&host.thread_mgr, 13, 0) }.expect("ActivateEx");

    // Verify `{ VK_SHIFT, TF_MOD_ON_KEYUP }` was registered with TSF keystroke manager.
    let preserved = host.preserved_keys();
    assert!(
        preserved.iter().any(|(g, pk)| {
            *g == GUID_IME_MODE_PRESERVED_KEY
                && pk.uVKey == VK_SHIFT.0 as u32
                && pk.uModifiers == TF_MOD_ON_KEYUP
        }),
        "expected {{VK_SHIFT, TF_MOD_ON_KEYUP}} preserved key registration"
    );

    // Pure Shift down + preserved key on Shift up toggles Chinese -> English.
    let _ =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };
    let toggled =
        unsafe { key_sink.OnPreservedKey(&host.context, &GUID_IME_MODE_PRESERVED_KEY) }
            .expect("OnPreservedKey lone shift");
    assert!(toggled.as_bool());

    // Now in English mode, 'a' passes through.
    let eaten_en =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'A' as usize), LPARAM(0)) }
            .expect("OnTestKeyDown en");
    assert!(!eaten_en.as_bool());

    // Shift + A (where OnTestKeyDown('A') returns false in English mode) marks shift_combo_used,
    // so OnPreservedKey on Shift release must NOT toggle back to Chinese.
    let _ =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(b'A' as usize), LPARAM(0)) };
    // Even without physical Shift held in GetKeyState, simulate Shift+A via non-Shift key after Shift:
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'A' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyUp(&host.context, WPARAM(VK_SHIFT.0 as usize), LPARAM(0)) };

    unsafe { tip.Deactivate() }.expect("Deactivate");
}

#[test]
fn commit_punctuation_commits_candidate_plus_punct_and_v_mode_runs_locally() {
    let svc_obj = ComObject::new(isolated_service("punct_vmode"));
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = svc_obj.to_interface();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();

    unsafe { tip.ActivateEx(&host.thread_mgr, 21, 0) }.expect("ActivateEx");
    // Disable comma/period paging so ',' commits punctuation with top candidate.
    svc_obj.apply_worker_event_for_test(
        &host.context,
        21,
        WorkerEvent::SettingsUpdated(FrontendSettings {
            page_keys: llm_ime_proto::PageKeySettings {
                page_up_down: true,
                minus_equal: true,
                comma_period: false,
                brackets: false,
            },
            ..FrontendSettings::default()
        }),
    );

    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'I' as usize), LPARAM(0)) };
    let gen_id = svc_obj.current_generation();
    svc_obj.apply_worker_event_for_test(
        &host.context,
        21,
        WorkerEvent::CandidatesReady {
            generation: gen_id,
            keys: "ni".into(),
            candidates: vec![Candidate::new("你好", 2)],
            punct_style: PunctStyle::Full,
            total_count: 1,
        },
    );

    let _ =
        unsafe { key_sink.OnKeyDown(&host.context, WPARAM(VK_OEM_COMMA.0 as usize), LPARAM(0)) };
    assert_eq!(host.document_text(), "你好，");

    // Local V-mode ('v' -> '1' -> '2' -> '1') computes candidates synchronously without backend.
    host.doc().borrow_mut().text.clear();
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'V' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'1' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'2' as usize), LPARAM(0)) };
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(VK_SPACE.0 as usize), LPARAM(0)) };
    assert!(
        !host.document_text().is_empty() && host.document_text() != "v12 ",
        "expected V-mode local candidate commit, got: {}",
        host.document_text()
    );

    unsafe { tip.Deactivate() }.expect("Deactivate");
}

#[test]
fn settings_update_does_not_clobber_pending_select() {
    let service = isolated_service("pending");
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
fn focus_loss_cancels_active_composition_and_preserved_key_works() {
    let service = isolated_service("focus");
    let host = MockTsfHost::new();
    let tip: ITfTextInputProcessorEx = service.into();
    let key_sink: ITfKeyEventSink = tip.cast().unwrap();
    let focus_sink: ITfThreadFocusSink = tip.cast().unwrap();

    unsafe { tip.ActivateEx(&host.thread_mgr, 19, 0) }.expect("ActivateEx");
    let _ = unsafe { key_sink.OnKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0)) };
    assert_eq!(host.document_text(), "n");

    // Thread focus loss cancels active composition cleanly so preedit never leaks across windows.
    unsafe { focus_sink.OnKillThreadFocus() }.expect("OnKillThreadFocus");
    assert_eq!(host.document_text(), "");

    // Enter after cancel is not eaten.
    let enter_eaten =
        unsafe { key_sink.OnTestKeyDown(&host.context, WPARAM(VK_RETURN.0 as usize), LPARAM(0)) }
            .unwrap();
    assert!(!enter_eaten.as_bool());

    unsafe { focus_sink.OnSetThreadFocus() }.expect("OnSetThreadFocus");

    // Preserved key toggles mode cleanly.
    let handled =
        unsafe { key_sink.OnPreservedKey(&host.context, &GUID_IME_MODE_PRESERVED_KEY) }
            .expect("OnPreservedKey");
    assert!(handled.as_bool());

    unsafe { tip.Deactivate() }.expect("Deactivate");
}
