use std::mem::ManuallyDrop;

use windows::Win32::Foundation::RPC_E_WRONG_THREAD;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows_core::{Error, Result};

/// A thread-affine container for STA COM state.
///
/// Captures the constructing thread ID and rejects access from any other thread
/// with `RPC_E_WRONG_THREAD`. This lets `#[implement(..., Agile = false)]` COM
/// types satisfy `windows 0.101`'s `Send + Sync` bounds without exposing STA
/// data to cross-thread access or cross-thread destruction.
pub struct StaCell<T> {
    owner_tid: u32,
    value: ManuallyDrop<T>,
}

// SAFETY: `get()` strictly enforces `GetCurrentThreadId() == self.owner_tid`
// before returning `&T`, and `Drop` only runs `T`'s destructor on `owner_tid`,
// so a `!Send` value is never accessed or dropped on a non-owner thread.
unsafe impl<T> Send for StaCell<T> {}
// SAFETY: `get()` strictly enforces `GetCurrentThreadId() == self.owner_tid`
// before returning `&T`, so `&T` is never observed from multiple threads.
unsafe impl<T> Sync for StaCell<T> {}

impl<T> StaCell<T> {
    pub fn new(value: T) -> Self {
        Self {
            owner_tid: unsafe { GetCurrentThreadId() },
            value: ManuallyDrop::new(value),
        }
    }

    pub fn owner_thread_id(&self) -> u32 {
        self.owner_tid
    }

    pub fn get(&self) -> Result<&T> {
        let current = unsafe { GetCurrentThreadId() };
        if current != self.owner_tid {
            return Err(Error::from_hresult(RPC_E_WRONG_THREAD));
        }
        Ok(&self.value)
    }
}

impl<T> Drop for StaCell<T> {
    fn drop(&mut self) {
        let current = unsafe { GetCurrentThreadId() };
        if current == self.owner_tid {
            // SAFETY: We are on the owning thread and `drop` executes at most once.
            unsafe {
                ManuallyDrop::drop(&mut self.value);
            }
        }
    }
}
