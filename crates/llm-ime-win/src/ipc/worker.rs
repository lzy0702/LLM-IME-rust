use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use llm_ime_fe_core::Candidate;
use llm_ime_proto::{FrontendSettings, FrontendSettingsPatch, PunctStyle};
use windows::Win32::Foundation::{HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::ipc::WM_BACKEND_RESULT;
use crate::ipc::native_lim2::{CommandQueue, WorkerCommand};
use crate::ipc::overlapped::OwnedEvent;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerEvent {
    CandidatesReady {
        generation: u64,
        keys: String,
        candidates: Vec<Candidate>,
        punct_style: PunctStyle,
        total_count: usize,
    },
    Offline {
        generation: u64,
        keys: String,
    },
    SettingsUpdated(FrontendSettings),
    SessionReady,
    Committed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerMetrics {
    pub requests_sent: u64,
    pub responses_received: u64,
    pub push_events_received: u64,
    pub cancelled: u64,
    pub read_cancel_io_ex_count: u64,
    pub reconnects: u64,
    pub errors: u64,
}

struct EventChannel {
    events: VecDeque<WorkerEvent>,
    seq: u64,
}

struct SharedState {
    queue: Mutex<CommandQueue>,
    queue_event: OwnedEvent,
    latest_candidate_gen: AtomicU64,
    shutdown: AtomicBool,
    shutdown_event: OwnedEvent,
    metrics: Mutex<WorkerMetrics>,
    out: Mutex<EventChannel>,
    out_cv: Condvar,
}

/// Background full-duplex IPC worker owning a single OS thread.
///
/// Always declare `worker: BackendWorker` *before* `_module_ref: ModuleRefGuard`
/// in host structs so `Drop` joins the worker thread (and any nested
/// `SettingsWatcher` thread) completely before the DLL module reference count
/// can reach zero.
pub struct BackendWorker {
    shared: Arc<SharedState>,
    handle: Option<JoinHandle<()>>,
}

impl BackendWorker {
    pub fn start(pipe_path: impl Into<String>, notify_hwnd: Option<HWND>) -> Self {
        let pipe_path = pipe_path.into();
        let hwnd_raw = notify_hwnd.map(|h| h.0 as isize);

        let queue_event = OwnedEvent::create_manual_reset().expect("create worker queue event");
        let shutdown_event =
            OwnedEvent::create_manual_reset().expect("create worker shutdown event");

        let shared = Arc::new(SharedState {
            queue: Mutex::new(CommandQueue::default()),
            queue_event,
            latest_candidate_gen: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            shutdown_event,
            metrics: Mutex::new(WorkerMetrics::default()),
            out: Mutex::new(EventChannel {
                events: VecDeque::new(),
                seq: 0,
            }),
            out_cv: Condvar::new(),
        });

        let thread_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("llm-ime-ipc".into())
            .spawn(move || worker_loop(pipe_path, hwnd_raw, thread_shared))
            .expect("spawn BackendWorker thread");

        Self {
            shared,
            handle: Some(handle),
        }
    }

    pub fn request_candidates(&self, generation: u64, keys: impl Into<String>, limit: u16) {
        self.shared
            .latest_candidate_gen
            .fetch_max(generation, Ordering::AcqRel);
        self.enqueue(WorkerCommand::Candidates {
            generation,
            keys: keys.into(),
            limit,
        });
    }

    pub fn commit(&self, text: impl Into<String>, is_new: bool, update: bool, learn: bool) {
        self.enqueue(WorkerCommand::Commit {
            text: text.into(),
            is_new,
            update,
            learn,
        });
    }

    pub fn reset(&self) {
        self.enqueue(WorkerCommand::Reset);
    }

    pub fn request_settings(&self) {
        self.enqueue(WorkerCommand::GetSettings);
    }

    pub fn patch_settings(&self, patch: FrontendSettingsPatch) {
        self.enqueue(WorkerCommand::PatchSettings(patch));
    }

    pub fn warmup(&self) {
        self.enqueue(WorkerCommand::Warmup);
    }

    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        let mut out = self.shared.out.lock().unwrap_or_else(|e| e.into_inner());
        out.events.drain(..).collect()
    }

    pub fn snapshot_seq(&self) -> u64 {
        self.shared.out.lock().unwrap_or_else(|e| e.into_inner()).seq
    }

    /// Blocks until `event_seq` advances past `seen_seq` or `timeout` elapses.
    pub fn wait_since(&self, seen_seq: u64, timeout: Duration) -> u64 {
        let guard = self.shared.out.lock().unwrap_or_else(|e| e.into_inner());
        if guard.seq != seen_seq {
            return guard.seq;
        }
        let (guard, _) = self
            .shared
            .out_cv
            .wait_timeout_while(guard, timeout, |ch| ch.seq == seen_seq)
            .unwrap_or_else(|e| e.into_inner());
        guard.seq
    }

    pub fn metrics(&self) -> WorkerMetrics {
        *self.shared.metrics.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Signals shutdown and synchronously joins the worker thread. Idempotent.
    pub fn stop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        let _ = self.shared.shutdown_event.set();
        self.shared.out_cv.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    fn enqueue(&self, cmd: WorkerCommand) {
        let skipped = {
            let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.push(cmd)
        };
        if skipped > 0 {
            let mut m = self.shared.metrics.lock().unwrap_or_else(|e| e.into_inner());
            m.cancelled += skipped;
        }
        let _ = self.shared.queue_event.set();
    }
}

impl Drop for BackendWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

fn push_event(shared: &SharedState, hwnd_raw: Option<isize>, ev: WorkerEvent) {
    {
        let mut out = shared.out.lock().unwrap_or_else(|e| e.into_inner());
        out.events.push_back(ev);
        out.seq = out.seq.wrapping_add(1);
    }
    shared.out_cv.notify_all();
    if let Some(raw) = hwnd_raw {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut c_void)),
                WM_BACKEND_RESULT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

#[cfg(not(feature = "legacy-cpp-backend"))]
fn worker_loop(pipe_path: String, hwnd_raw: Option<isize>, shared: Arc<SharedState>) {
    use crate::ipc::native_lim2::{Lim2SessionContext, run_lim2_connection};

    let mut backoff_ms = 50u32;

    while !shared.shutdown.load(Ordering::Acquire) {
        let mut emit = |ev: WorkerEvent| push_event(&shared, hwnd_raw, ev);
        let mut ctx = Lim2SessionContext {
            pipe_path: &pipe_path,
            queue: &shared.queue,
            queue_event: &shared.queue_event,
            shutdown: &shared.shutdown,
            shutdown_event: &shared.shutdown_event,
            metrics: &shared.metrics,
            emit_event: &mut emit,
        };

        let res = run_lim2_connection(&mut ctx);
        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }

        if res.is_ok() {
            backoff_ms = 50;
            continue;
        }

        {
            let mut m = shared.metrics.lock().unwrap_or_else(|e| e.into_inner());
            m.reconnects += 1;
        }

        // Only trigger cold-start backend launch for the default session pipe so
        // isolated test pipes never spawn a production backend process.
        if pipe_path.eq_ignore_ascii_case(&crate::system::runtime_paths::default_session_pipe_path())
        {
            let _ = crate::system::backend_launcher::launch_backend_process();
        }

        // Surface offline for any queued candidate request while disconnected.
        loop {
            let cmd = {
                let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.pop_next()
            };
            match cmd {
                Some(WorkerCommand::Candidates {
                    generation, keys, ..
                }) => {
                    push_event(&shared, hwnd_raw, WorkerEvent::Offline { generation, keys });
                }
                Some(_) => continue,
                None => break,
            }
        }

        let wait = unsafe { WaitForSingleObject(shared.shutdown_event.raw(), backoff_ms) };
        if wait == WAIT_OBJECT_0 {
            break;
        }
        backoff_ms = (backoff_ms * 2).min(1000);
    }
}

#[cfg(feature = "legacy-cpp-backend")]
fn worker_loop(pipe_path: String, hwnd_raw: Option<isize>, shared: Arc<SharedState>) {
    use windows::Win32::System::Threading::WaitForMultipleObjects;

    use crate::ipc::legacy_cpp::{
        LegacyCancelToken, LegacyPipeClient, LegacyPipeError, SettingsWatcher,
        fetch_settings_http, patch_settings_http, resolve_legacy_http_host_port,
    };
    use crate::ipc::native_lim2::wire_to_candidates;
    use crate::system::runtime_paths::{default_session_pipe_path, session_data_dir};

    struct WatcherJoinGuard(Option<SettingsWatcher>);
    impl Drop for WatcherJoinGuard {
        fn drop(&mut self) {
            if let Some(mut w) = self.0.take() {
                w.stop();
            }
        }
    }

    let is_default_pipe = pipe_path.eq_ignore_ascii_case(&default_session_pipe_path());
    // Declared inside `worker_loop` so `BackendWorker::stop()` / `Drop` joins BOTH
    // `SettingsWatcher` and `worker_loop` before `TextService._module_ref` can drop.
    let mut watcher_guard = WatcherJoinGuard(None);

    let mut client = LegacyPipeClient::new(&pipe_path, 1500);
    let mut session_established = false;
    let mut last_punct_style = PunctStyle::Full;
    let mut backoff_ms = 50u32;

    if is_default_pipe {
        let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        let _ = q.push(WorkerCommand::GetSettings);
    }

    let bump_metric = |f: &dyn Fn(&mut WorkerMetrics)| {
        let mut m = shared.metrics.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut m);
    };

    while !shared.shutdown.load(Ordering::Acquire) {
        if is_default_pipe && watcher_guard.0.is_none() {
            let dir = session_data_dir();
            if dir.is_dir() {
                let watch_shared = Arc::clone(&shared);
                watcher_guard.0 = Some(SettingsWatcher::start(
                    dir.to_string_lossy().into_owned(),
                    move || {
                        {
                            let mut q =
                                watch_shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                            let _ = q.push(WorkerCommand::GetSettings);
                        }
                        let _ = watch_shared.queue_event.set();
                    },
                ));
            }
        }

        if !session_established {
            let was_binary = client.is_binary_mode();
            bump_metric(&|m| m.requests_sent += 1);
            let mut session_res = client.create_session();
            if session_res.is_err() && was_binary && !client.is_binary_mode() {
                bump_metric(&|m| m.requests_sent += 1);
                session_res = client.create_session();
            }

            match session_res {
                Ok(()) => {
                    bump_metric(&|m| m.responses_received += 1);
                    session_established = true;
                    backoff_ms = 50;
                    push_event(&shared, hwnd_raw, WorkerEvent::SessionReady);
                    if is_default_pipe {
                        let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = q.push(WorkerCommand::GetSettings);
                    }
                }
                Err(_) => {
                    bump_metric(&|m| {
                        m.reconnects += 1;
                        m.errors += 1;
                    });
                    if is_default_pipe {
                        let _ = crate::system::backend_launcher::launch_backend_process();
                    }

                    // Drain queued requests while offline (still serving HTTP settings if reachable).
                    loop {
                        let cmd = {
                            let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                            q.pop_next()
                        };
                        match cmd {
                            Some(WorkerCommand::Candidates {
                                generation, keys, ..
                            }) => {
                                push_event(
                                    &shared,
                                    hwnd_raw,
                                    WorkerEvent::Offline { generation, keys },
                                );
                            }
                            Some(WorkerCommand::GetSettings) => {
                                let (host, port) = resolve_legacy_http_host_port();
                                bump_metric(&|m| m.requests_sent += 1);
                                if let Ok(settings) = fetch_settings_http(&host, port) {
                                    last_punct_style = settings.punct_style;
                                    bump_metric(&|m| m.responses_received += 1);
                                    push_event(
                                        &shared,
                                        hwnd_raw,
                                        WorkerEvent::SettingsUpdated(settings),
                                    );
                                } else {
                                    bump_metric(&|m| m.errors += 1);
                                }
                            }
                            Some(WorkerCommand::PatchSettings(patch)) => {
                                let (host, port) = resolve_legacy_http_host_port();
                                bump_metric(&|m| m.requests_sent += 1);
                                if let Ok(settings) = patch_settings_http(&host, port, &patch) {
                                    last_punct_style = settings.punct_style;
                                    bump_metric(&|m| m.responses_received += 1);
                                    push_event(
                                        &shared,
                                        hwnd_raw,
                                        WorkerEvent::SettingsUpdated(settings),
                                    );
                                } else {
                                    bump_metric(&|m| m.errors += 1);
                                }
                            }
                            Some(_) => continue,
                            None => break,
                        }
                    }

                    let wait =
                        unsafe { WaitForSingleObject(shared.shutdown_event.raw(), backoff_ms) };
                    if wait == WAIT_OBJECT_0 {
                        break;
                    }
                    backoff_ms = (backoff_ms * 2).min(1000);
                    continue;
                }
            }
        }

        let cmd = {
            let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.pop_next()
        };
        let Some(cmd) = cmd else {
            let handles = [shared.queue_event.raw(), shared.shutdown_event.raw()];
            let wait = unsafe { WaitForMultipleObjects(&handles, false, 1000) };
            if wait == WAIT_OBJECT_0 {
                let _ = shared.queue_event.reset();
            } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                break;
            }
            continue;
        };

        match cmd {
            WorkerCommand::Candidates {
                generation,
                keys,
                limit,
            } => {
                if shared.shutdown.load(Ordering::Acquire) {
                    break;
                }
                let _ = shared.queue_event.reset();
                if generation < shared.latest_candidate_gen.load(Ordering::Acquire) {
                    bump_metric(&|m| m.cancelled += 1);
                    continue;
                }

                let is_cancelled = || {
                    shared.shutdown.load(Ordering::Acquire)
                        || shared.latest_candidate_gen.load(Ordering::Acquire) > generation
                };
                let cancel = LegacyCancelToken {
                    wake_event: shared.queue_event.raw(),
                    shutdown_event: shared.shutdown_event.raw(),
                    is_cancelled: &is_cancelled,
                };
                let page_size = usize::from(limit).max(512);
                let was_binary = client.is_binary_mode();
                bump_metric(&|m| m.requests_sent += 1);
                let mut res =
                    client.query_candidates_with_cancel(&keys, page_size, Some(&cancel));
                if res.is_err() && was_binary && !client.is_binary_mode() {
                    bump_metric(&|m| m.requests_sent += 1);
                    res = client.query_candidates_with_cancel(&keys, page_size, Some(&cancel));
                }

                match res {
                    Ok(resp) => {
                        bump_metric(&|m| m.responses_received += 1);
                        if let Some(ps) = resp.punct_style {
                            last_punct_style = ps;
                        }
                        let base_len = resp.candidates.len();
                        let candidates = wire_to_candidates(&keys, resp.candidates);
                        let total_count = resp
                            .total_count
                            .saturating_add(candidates.len().saturating_sub(base_len));
                        push_event(
                            &shared,
                            hwnd_raw,
                            WorkerEvent::CandidatesReady {
                                generation,
                                keys,
                                candidates,
                                punct_style: last_punct_style,
                                total_count,
                            },
                        );
                    }
                    Err(LegacyPipeError::Cancelled) => {
                        bump_metric(&|m| m.cancelled += 1);
                    }
                    Err(LegacyPipeError::Transient(_)) => {
                        session_established = false;
                        bump_metric(&|m| m.errors += 1);
                        push_event(&shared, hwnd_raw, WorkerEvent::Offline { generation, keys });
                    }
                    Err(_) => {
                        bump_metric(&|m| m.errors += 1);
                        push_event(&shared, hwnd_raw, WorkerEvent::Offline { generation, keys });
                    }
                }
            }
            WorkerCommand::Commit {
                text,
                is_new,
                update,
                learn,
            } => {
                // Transactional commit: NEVER auto-retry within the same call.
                bump_metric(&|m| m.requests_sent += 1);
                match client.commit(&text, is_new, update, learn) {
                    Ok(()) => {
                        bump_metric(&|m| m.responses_received += 1);
                        push_event(&shared, hwnd_raw, WorkerEvent::Committed);
                    }
                    Err(LegacyPipeError::Transient(_)) => {
                        session_established = false;
                        bump_metric(&|m| m.errors += 1);
                    }
                    Err(_) => {
                        bump_metric(&|m| m.errors += 1);
                    }
                }
            }
            WorkerCommand::Reset => {
                let was_binary = client.is_binary_mode();
                bump_metric(&|m| m.requests_sent += 1);
                let mut res = client.reset();
                if res.is_err() && was_binary && !client.is_binary_mode() {
                    bump_metric(&|m| m.requests_sent += 1);
                    res = client.reset();
                }
                match res {
                    Ok(()) => bump_metric(&|m| m.responses_received += 1),
                    Err(LegacyPipeError::Transient(_)) => {
                        session_established = false;
                        bump_metric(&|m| m.errors += 1);
                    }
                    Err(_) => bump_metric(&|m| m.errors += 1),
                }
            }
            WorkerCommand::Warmup => {
                if is_default_pipe {
                    let _ = crate::system::backend_launcher::launch_backend_process();
                }
                let was_binary = client.is_binary_mode();
                bump_metric(&|m| m.requests_sent += 1);
                let mut res = client.warmup();
                if res.is_err() && was_binary && !client.is_binary_mode() {
                    bump_metric(&|m| m.requests_sent += 1);
                    res = client.warmup();
                }
                match res {
                    Ok(()) => {
                        session_established = true;
                        bump_metric(&|m| m.responses_received += 1);
                        push_event(&shared, hwnd_raw, WorkerEvent::SessionReady);
                    }
                    Err(LegacyPipeError::Transient(_)) => {
                        session_established = false;
                        bump_metric(&|m| m.errors += 1);
                    }
                    Err(_) => bump_metric(&|m| m.errors += 1),
                }
            }
            WorkerCommand::GetSettings => {
                let (host, port) = resolve_legacy_http_host_port();
                bump_metric(&|m| m.requests_sent += 1);
                match fetch_settings_http(&host, port) {
                    Ok(settings) => {
                        last_punct_style = settings.punct_style;
                        bump_metric(&|m| m.responses_received += 1);
                        push_event(&shared, hwnd_raw, WorkerEvent::SettingsUpdated(settings));
                    }
                    Err(_) => bump_metric(&|m| m.errors += 1),
                }
            }
            WorkerCommand::PatchSettings(patch) => {
                let (host, port) = resolve_legacy_http_host_port();
                bump_metric(&|m| m.requests_sent += 1);
                match patch_settings_http(&host, port, &patch) {
                    Ok(settings) => {
                        last_punct_style = settings.punct_style;
                        bump_metric(&|m| m.responses_received += 1);
                        push_event(&shared, hwnd_raw, WorkerEvent::SettingsUpdated(settings));
                    }
                    Err(_) => bump_metric(&|m| m.errors += 1),
                }
            }
        }
    }
}
