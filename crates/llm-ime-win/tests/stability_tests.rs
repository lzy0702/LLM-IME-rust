#![cfg(windows)]

#[path = "common/mock_tsf.rs"]
mod mock_tsf;

use llm_ime_fe_core::{Candidate, PunctStyle};
use llm_ime_win::ipc::WorkerEvent;
use llm_ime_win::tsf::text_service::TextService;
use mock_tsf::MockTsfHost;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
use windows::Win32::UI::TextServices::{ITfKeyEventSink, ITfTextInputProcessorEx};
use windows_core::{ComObject, Interface};

const CYCLES: usize = 1000;
const CANCEL_GENS: u64 = 30;
const MAX_HANDLE_DELTA: i64 = 16;
const MAX_PRIVATE_WS_DELTA: usize = 8 * 1024 * 1024;

fn process_handle_count() -> u32 {
    let mut count = 0u32;
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    assert!(ok.is_ok(), "GetProcessHandleCount failed");
    count
}

fn process_private_bytes() -> usize {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
    let cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    pmc.cb = cb;
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            cb,
        )
    };
    assert!(ok.is_ok(), "GetProcessMemoryInfo failed");
    pmc.PrivateUsage
}

#[test]
fn stability_1000_activation_cycles_and_30_gen_cancel_stress() {
    let pipe = format!(r"\\.\pipe\llm_ime_stability_test_{}", std::process::id());
    let svc_obj = ComObject::new(TextService::with_pipe_path(pipe));
    let tip: ITfTextInputProcessorEx = svc_obj.to_interface();
    let key_sink: ITfKeyEventSink = tip.cast().expect("ITfKeyEventSink");
    let host = MockTsfHost::new();

    let run_one_cycle = |client_id: u32, burst_stale_gens: bool| {
        host.doc().borrow_mut().text.clear();
        unsafe {
            assert!(tip.ActivateEx(&host.thread_mgr, client_id, 0).is_ok());
            assert!(
                key_sink
                    .OnTestKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0))
                    .unwrap()
                    .as_bool()
            );
            assert!(
                key_sink
                    .OnKeyDown(&host.context, WPARAM(b'N' as usize), LPARAM(0))
                    .unwrap()
                    .as_bool()
            );
            assert!(
                key_sink
                    .OnTestKeyDown(&host.context, WPARAM(b'I' as usize), LPARAM(0))
                    .unwrap()
                    .as_bool()
            );
            assert!(
                key_sink
                    .OnKeyDown(&host.context, WPARAM(b'I' as usize), LPARAM(0))
                    .unwrap()
                    .as_bool()
            );
        }

        let active_gen = svc_obj.current_generation();
        if burst_stale_gens {
            // Deliver 30 superseded generations through `TextService` to stress generation filtering.
            for offset in 1..=CANCEL_GENS {
                let stale_gen = active_gen.wrapping_add(1000 + offset);
                svc_obj.apply_worker_event_for_test(
                    &host.context,
                    client_id,
                    WorkerEvent::CandidatesReady {
                        generation: stale_gen,
                        keys: "ni".into(),
                        candidates: vec![Candidate::new("旧", 2)],
                        punct_style: PunctStyle::Full,
                        total_count: 1,
                    },
                );
            }
        }

        svc_obj.apply_worker_event_for_test(
            &host.context,
            client_id,
            WorkerEvent::CandidatesReady {
                generation: active_gen,
                keys: "ni".into(),
                candidates: vec![Candidate::new("你", 2)],
                punct_style: PunctStyle::Full,
                total_count: 1,
            },
        );

        unsafe {
            assert!(
                key_sink
                    .OnTestKeyDown(&host.context, WPARAM(b'1' as usize), LPARAM(0))
                    .unwrap()
                    .as_bool()
            );
            assert!(
                key_sink
                    .OnKeyDown(&host.context, WPARAM(b'1' as usize), LPARAM(0))
                    .unwrap()
                    .as_bool()
            );
            assert_eq!(host.document_text(), "你");
            assert!(tip.Deactivate().is_ok());
        }
    };

    // Warm up one full cycle (including D2D/window/worker allocations) before capturing baseline.
    run_one_cycle(1, true);

    let baseline_handles = i64::from(process_handle_count());
    let baseline_private = process_private_bytes();

    for i in 0..CYCLES {
        let client_id = (i as u32) + 2;
        run_one_cycle(client_id, i % 33 == 0);
    }

    let final_handles = i64::from(process_handle_count());
    let final_private = process_private_bytes();

    let handle_delta = final_handles - baseline_handles;
    let private_delta = final_private.saturating_sub(baseline_private);

    assert!(
        handle_delta <= MAX_HANDLE_DELTA,
        "handle delta {handle_delta} exceeded limit {MAX_HANDLE_DELTA}"
    );
    assert!(
        private_delta < MAX_PRIVATE_WS_DELTA,
        "private memory delta {private_delta} bytes exceeded limit {MAX_PRIVATE_WS_DELTA}"
    );
}
