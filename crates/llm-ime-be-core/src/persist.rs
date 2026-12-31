use std::io;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Default consecutive failed writes before the background writer pauses until the next learned word.
pub const MAX_PERSIST_FAILURES: i32 = 8;

/// Callback invoked inside `persist_write_mu` after serialization and before the atomic disk write.
pub type PersistWriteHook = Arc<dyn Fn() + Send + Sync>;

/// Optional custom writer overriding `UserLexicon::write_atomic` (e.g., to inject disk failures in tests).
pub type PersistWriterFn = Arc<dyn Fn(&Path, &str) -> io::Result<()> + Send + Sync>;

#[derive(Debug, Clone)]
pub struct PersistConfig {
    pub max_failures: i32,
    pub backoff_base: Option<Duration>,
    pub idle_poll: Duration,
}

impl Default for PersistConfig {
    fn default() -> Self {
        Self {
            max_failures: MAX_PERSIST_FAILURES,
            backoff_base: None,
            idle_poll: Duration::from_secs(5),
        }
    }
}

/// Computes exponential backoff `1, 2, 4, ..., 60` seconds (or scaled from `base`, capped at 60s).
pub fn persist_backoff(failures: i32, base: Option<Duration>) -> Duration {
    let shift = (failures.saturating_sub(1)).clamp(0, 6) as u32;
    let cap = Duration::from_secs(60);
    if let Some(b) = base.filter(|d| !d.is_zero()) {
        let ms = (b.as_millis() as u64).saturating_mul(1u64 << shift);
        return Duration::from_millis(ms.min(60_000));
    }
    let secs = (1u64 << shift).min(60);
    cap.min(Duration::from_secs(secs))
}

#[derive(Default)]
pub(crate) struct PersistState {
    pub(crate) dirty: bool,
    pub(crate) busy: bool,
    pub(crate) stop: bool,
    pub(crate) failures: i32,
    pub(crate) config: PersistConfig,
    pub(crate) write_hook: Option<PersistWriteHook>,
    pub(crate) writer_fn: Option<PersistWriterFn>,
}

/// Coordinates the background user-words writer.
///
/// Lock ordering invariant (strictly unidirectional):
/// `persist_write_mu -> core_mu`.
/// `persist_mu` (inside `state`) is NEVER held while acquiring `persist_write_mu` or `core_mu`.
pub(crate) struct PersistWorker {
    pub(crate) write_mu: Arc<Mutex<()>>,
    pub(crate) state: Arc<(Mutex<PersistState>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl PersistWorker {
    pub(crate) fn new() -> Self {
        Self {
            write_mu: Arc::new(Mutex::new(())),
            state: Arc::new((Mutex::new(PersistState::default()), Condvar::new())),
            thread: Mutex::new(None),
        }
    }

    pub(crate) fn start<F>(&self, write_fn: F)
    where
        F: Fn() -> bool + Send + 'static,
    {
        let mut guard = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_some() {
            return;
        }
        let state = Arc::clone(&self.state);
        let handle = thread::Builder::new()
            .name("user-words-persist".to_string())
            .spawn(move || {
                persist_loop(state, write_fn);
            });
        if let Ok(h) = handle {
            *guard = Some(h);
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(crate) fn mark_dirty(&self) {
        let (mu, cv) = &*self.state;
        {
            let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
            st.dirty = true;
            // New learned word re-arms a writer that previously gave up.
            if st.failures >= st.config.max_failures {
                st.failures = 0;
            }
        }
        cv.notify_one();
    }

    pub(crate) fn set_config(&self, config: PersistConfig) {
        let (mu, cv) = &*self.state;
        {
            let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
            st.config = config;
        }
        cv.notify_all();
    }

    pub(crate) fn set_write_hook(&self, hook: Option<PersistWriteHook>) {
        let (mu, _) = &*self.state;
        let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
        st.write_hook = hook;
    }

    pub(crate) fn set_writer_fn(&self, writer: Option<PersistWriterFn>) {
        let (mu, _) = &*self.state;
        let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
        st.writer_fn = writer;
    }

    pub(crate) fn failures(&self) -> i32 {
        let (mu, _) = &*self.state;
        mu.lock().unwrap_or_else(|e| e.into_inner()).failures
    }

    pub(crate) fn is_dirty(&self) -> bool {
        let (mu, _) = &*self.state;
        mu.lock().unwrap_or_else(|e| e.into_inner()).dirty
    }

    /// Waits up to `timeout` for any in-flight write to finish, then performs a serialized write.
    /// Returns `false` if the wait times out or if the writer has given up after max failures.
    pub(crate) fn flush_bounded(&self, timeout: Duration, do_write: impl FnOnce() -> bool) -> bool {
        if self.is_running() {
            let (mu, cv) = &*self.state;
            let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
            cv.notify_all();
            let (guard, wait_res) = cv
                .wait_timeout_while(st, timeout, |s| {
                    (s.dirty || s.busy) && s.failures < s.config.max_failures && !s.stop
                })
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if wait_res.timed_out() || st.failures >= st.config.max_failures {
                return false;
            }
        }
        do_write()
    }

    /// Stops and joins the background thread, then performs at most one final flush if dirty
    /// and the writer had not already given up.
    pub(crate) fn shutdown_and_final_flush(&self, do_write: impl FnOnce() -> bool) {
        let (mu, cv) = &*self.state;
        {
            let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
            st.stop = true;
        }
        cv.notify_all();

        let handle = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let _ = h.join();
        }

        let (dirty, gave_up) = {
            let st = mu.lock().unwrap_or_else(|e| e.into_inner());
            (st.dirty, st.failures >= st.config.max_failures)
        };
        if dirty && !gave_up {
            let _ = do_write();
        }
    }
}

fn persist_loop<F>(state: Arc<(Mutex<PersistState>, Condvar)>, write_fn: F)
where
    F: Fn() -> bool,
{
    let (mu, cv) = &*state;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    while !st.stop {
        if !st.dirty {
            let poll = st.config.idle_poll;
            let (guard, _) = cv
                .wait_timeout_while(st, poll, |s| !s.stop && !s.dirty)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            continue;
        }
        if st.failures >= st.config.max_failures {
            let poll = st.config.idle_poll;
            let (guard, _) = cv
                .wait_timeout_while(st, poll, |s| !s.stop && s.failures >= s.config.max_failures)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            continue;
        }
        if st.failures > 0 {
            let delay = persist_backoff(st.failures, st.config.backoff_base);
            let (guard, _) = cv
                .wait_timeout_while(st, delay, |s| !s.stop)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if st.stop {
                return;
            }
        }
        st.dirty = false;
        st.busy = true;
        drop(st);

        let ok = write_fn();

        st = mu.lock().unwrap_or_else(|e| e.into_inner());
        st.busy = false;
        if ok {
            st.failures = 0;
        } else {
            st.dirty = true;
            st.failures = st.failures.saturating_add(1);
        }
        cv.notify_all();
    }
}
