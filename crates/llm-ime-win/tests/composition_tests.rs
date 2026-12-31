#![cfg(windows)]

#[path = "common/mock_tsf.rs"]
mod mock_tsf;

use std::cell::Cell;
use std::rc::Rc;

use llm_ime_win::tsf::composition::{
    CompositionController, CompositionOpResult, CompositionWriteState,
};
use mock_tsf::{MockCompositionSink, MockTsfHost};
use windows::Win32::Foundation::{E_FAIL, S_FALSE, S_OK};
use windows::Win32::UI::TextServices::{
    ITfCompositionSink, TF_E_DISCONNECTED, TF_E_INVALIDVIEW, TF_E_NOLAYOUT, TF_E_NOLOCK,
    TF_E_NOOBJECT,
};

fn make_controller() -> (CompositionController, Rc<Cell<u32>>) {
    let unexpected = Rc::new(Cell::new(0u32));
    let sink_impl = MockCompositionSink::new();
    let controller = CompositionController::new(None);

    let controller_for_sink = controller.clone();
    let unexpected_for_sink = Rc::clone(&unexpected);
    sink_impl.set_handler(move |cookie, comp| {
        let expected = controller_for_sink.is_ending();
        let _ = controller_for_sink.on_composition_terminated(cookie, comp);
        if !expected {
            unexpected_for_sink.set(unexpected_for_sink.get() + 1);
        }
    });

    let sink: ITfCompositionSink = sink_impl.into();
    controller.set_sink(Some(sink));
    (controller, unexpected)
}

#[test]
fn start_update_commit_and_cancel_lifecycle() {
    let host = MockTsfHost::new();
    let (controller, unexpected) = make_controller();

    let hr = controller.start_or_update(&host.context, 1, "ni", 77);
    assert_eq!(hr, S_OK);
    assert!(controller.has_composition());
    assert!(controller.active_context().is_some());
    assert_eq!(host.document_text(), "ni");
    assert_eq!(host.doc().borrow().attribute, 77);
    assert_eq!(host.doc().borrow().selections, 1);
    assert_eq!(host.doc().borrow().collapses, 1);

    let hr = controller.start_or_update(&host.context, 1, "nihao", 77);
    assert_eq!(hr, S_OK);
    assert_eq!(host.document_text(), "nihao");
    assert_eq!(host.doc().borrow().selections, 2);
    assert_eq!(host.doc().borrow().collapses, 2);

    let mut result = CompositionOpResult::default();
    let hr = controller.commit(&host.context, 1, "你好", Some(&mut result));
    assert_eq!(hr, S_OK);
    assert_eq!(result.state, CompositionWriteState::Complete);
    assert_eq!(result.error_hr, S_OK);
    assert!(!controller.has_composition());
    assert_eq!(host.document_text(), "你好");
    assert_eq!(host.doc().borrow().attribute, 0);
    assert!(host.doc().borrow().attribute_clear_count >= 1);
    assert_eq!(host.doc().borrow().ended, 1);
    assert_eq!(unexpected.get(), 0);

    let hr = controller.start_or_update(&host.context, 1, "cancel", 77);
    assert_eq!(hr, S_OK);
    let hr = controller.cancel(1);
    assert_eq!(hr, S_OK);
    assert!(!controller.has_composition());
    assert_eq!(host.document_text(), "你好");
    assert_eq!(host.doc().borrow().attribute, 0);
    assert_eq!(host.doc().borrow().ended, 2);
    assert_eq!(unexpected.get(), 0);

    let mut direct_result = CompositionOpResult::default();
    let hr = controller.commit(&host.context, 1, "direct", Some(&mut direct_result));
    assert_eq!(hr, S_OK);
    assert_eq!(direct_result.state, CompositionWriteState::Complete);
    assert_eq!(host.document_text(), "你好direct");
}

#[test]
fn commit_partial_success_and_atomic_fault_states() {
    // 1. Happy path
    let host = MockTsfHost::new();
    let (controller, unexpected) = make_controller();
    assert_eq!(
        controller.start_or_update(&host.context, 1, "quanjiaobiaodian", 77),
        S_OK
    );

    let mut result = CompositionOpResult::default();
    let hr = controller.commit_partial(
        &host.context,
        1,
        "拳脚",
        "biaodianfuhao",
        77,
        Some(&mut result),
    );
    assert_eq!(hr, S_OK);
    assert_eq!(result.state, CompositionWriteState::Complete);
    assert!(controller.has_composition());
    assert_eq!(host.document_text(), "拳脚biaodianfuhao");
    assert_eq!(host.doc().borrow().attribute, 77);
    assert_eq!(host.doc().borrow().ended, 1);
    assert_eq!(unexpected.get(), 0);

    let hr = controller.commit(&host.context, 1, "标点符号", None);
    assert_eq!(hr, S_OK);
    assert_eq!(host.document_text(), "拳脚标点符号");
    assert_eq!(host.doc().borrow().ended, 2);
    assert_eq!(unexpected.get(), 0);

    // 2. Pre-write failure -> NotWritten and buffer unmodified
    let host2 = MockTsfHost::new();
    let (controller2, _) = make_controller();
    assert_eq!(
        controller2.start_or_update(&host2.context, 1, "nihao", 77),
        S_OK
    );
    host2.doc().borrow_mut().set_text_hr = E_FAIL;
    let mut pre_fail = CompositionOpResult::default();
    let hr = controller2.commit_partial(&host2.context, 1, "你", "hao", 77, Some(&mut pre_fail));
    assert_eq!(hr, E_FAIL);
    assert_eq!(pre_fail.state, CompositionWriteState::NotWritten);
    assert_eq!(host2.document_text(), "nihao");

    // 3. Post-write StartComposition failure -> S_FALSE and TextWritten
    let host3 = MockTsfHost::new();
    let (controller3, _) = make_controller();
    assert_eq!(
        controller3.start_or_update(&host3.context, 1, "nihao", 77),
        S_OK
    );
    host3.doc().borrow_mut().start_composition_hr = E_FAIL;
    let mut post_fail = CompositionOpResult::default();
    let hr = controller3.commit_partial(&host3.context, 1, "你", "hao", 77, Some(&mut post_fail));
    assert_eq!(hr, S_FALSE);
    assert_eq!(post_fail.state, CompositionWriteState::TextWritten);
    assert_eq!(post_fail.error_hr, E_FAIL);
    assert_eq!(host3.document_text(), "你");
}

#[test]
fn unexpected_host_termination_triggers_residual_cleanup_and_recovery() {
    let host = MockTsfHost::new();
    let (controller, unexpected) = make_controller();
    assert_eq!(
        controller.start_or_update(&host.context, 1, "external", 77),
        S_OK
    );
    let comp = host
        .doc()
        .borrow()
        .last_composition
        .clone()
        .expect("composition created");

    // Inject transient TF_E_NOOBJECT on first GetRange to verify retry logic.
    host.doc().borrow_mut().fail_next_get_range_once = Some(TF_E_NOOBJECT);
    let res = unsafe { comp.EndComposition(42) };
    assert!(res.is_ok());
    assert!(!controller.has_composition());
    assert_eq!(unexpected.get(), 1);
    assert_eq!(host.doc().borrow().attribute, 0);

    // Self-heal rebuild on the same context after unexpected termination.
    let hr = controller.start_or_update(&host.context, 1, "recovered", 88);
    assert_eq!(hr, S_OK);
    assert!(controller.has_composition());
    assert_eq!(host.document_text(), "recovered");
    assert_eq!(host.doc().borrow().attribute, 88);

    // Also verify TF_E_INVALIDVIEW retry path.
    let comp2 = host
        .doc()
        .borrow()
        .last_composition
        .clone()
        .expect("second composition created");
    host.doc().borrow_mut().fail_next_get_range_once = Some(TF_E_INVALIDVIEW);
    let _ = unsafe { comp2.EndComposition(42) };
    assert!(!controller.has_composition());
    assert_eq!(unexpected.get(), 2);
}

#[test]
fn context_replacement_resets_dead_old_context() {
    for dead_hr in [TF_E_DISCONNECTED, TF_E_NOLOCK, TF_E_NOLAYOUT] {
        let old_host = MockTsfHost::new();
        let current_host = MockTsfHost::new();
        let (controller, _) = make_controller();

        assert_eq!(
            controller.start_or_update(&old_host.context, 1, "n", 77),
            S_OK
        );
        old_host.doc().borrow_mut().edit_hr = dead_hr;

        let hr = controller.start_or_update(&current_host.context, 1, "ni", 77);
        assert_eq!(hr, S_OK);
        assert!(controller.has_composition());
        assert_eq!(current_host.document_text(), "ni");

        let mut res = CompositionOpResult::default();
        let hr = controller.commit(&current_host.context, 1, "你", Some(&mut res));
        assert_eq!(hr, S_OK);
        assert_eq!(res.state, CompositionWriteState::Complete);
        assert_eq!(current_host.document_text(), "你");
        assert!(!controller.has_composition());
    }
}
