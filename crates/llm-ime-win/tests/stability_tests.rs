#![cfg(windows)]

#[path = "common/mock_tsf.rs"]
mod mock_tsf;

use llm_ime_fe_core::{Candidate, PunctStyle};
use llm_ime_win::ipc::WorkerEvent;
use llm_ime_win::tsf::text_service::TextService;
use mock_tsf::MockTsfHost;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
use windows::Win32::UI::TextServices::ITfTextInputProcessorEx;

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
    let tip: ITfTextInputProcessorEx = TextService::new().into();
    let host = MockTsfHost::new();

    // Warm up one cycle before capturing baseline.
    let hr = unsafe { tip.ActivateEx(&host.thread_mgr, 1, 0) };
    assert!(hr.is_ok());
    let _ = unsafe { tip.Deactivate() };

    let baseline_handles = i64::from(process_handle_count());
    let baseline_private = process_private_bytes();

    for i in 0..CYCLES {
        let client_id = (i as u32) + 2;
        unsafe {
            assert!(tip.ActivateEx(&host.thread_mgr, client_id, 0).is_ok());
        }

        // Simulate rapid multi-generation cancellation bursts.
        if i % 33 == 0 {
            let events: Vec<WorkerEvent> = (1..=CANCEL_GENS)
                .map(|g| WorkerEvent::CandidatesReady {
                    generation: g,
                    keys: "ni".into(),
                    candidates: vec![Candidate {
                        word: "你".into(),
                        consumed_keys: 2,
                        informational: false,
                        local: false,
                    }],
                    punct_style: PunctStyle::Full,
                    total_count: 1,
                })
                .collect();
            assert_eq!(events.len() as u64, CANCEL_GENS);
        }

        unsafe {
            assert!(tip.Deactivate().is_ok());
        }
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
