use std::pin::Pin;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NOT_FOUND, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use windows_core::{Error, Result};

/// RAII wrapper around a Win32 `HANDLE` that closes it on `Drop`.
pub struct OwnedHandle(HANDLE);

unsafe impl Send for OwnedHandle {}

impl OwnedHandle {
    pub fn new(handle: HANDLE) -> Self {
        Self(handle)
    }

    pub fn is_valid(&self) -> bool {
        !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if self.is_valid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = INVALID_HANDLE_VALUE;
        }
    }
}

/// RAII wrapper around a manual-reset Win32 event `HANDLE`.
pub struct OwnedEvent(HANDLE);

unsafe impl Send for OwnedEvent {}
unsafe impl Sync for OwnedEvent {}

impl OwnedEvent {
    pub fn create_manual_reset() -> Result<Self> {
        let h = unsafe { CreateEventW(None, true, false, None)? };
        Ok(Self(h))
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }

    pub fn set(&self) -> Result<()> {
        unsafe { SetEvent(self.0) }
    }

    pub fn reset(&self) -> Result<()> {
        unsafe { ResetEvent(self.0) }
    }
}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

fn cancel_and_drain_raw(pipe: HANDLE, ov: &OVERLAPPED) -> usize {
    unsafe {
        let _ = CancelIoEx(pipe, Some(ov));
        let mut transferred = 0u32;
        if GetOverlappedResult(pipe, ov, &mut transferred, true).is_ok() {
            transferred as usize
        } else {
            0
        }
    }
}

/// Dedicated heap-pinned overlapped read operation for a duplex named pipe.
///
/// Invariant: owns its own `Pin<Box<[u8]>>`, heap-pinned `OVERLAPPED`, and
/// manual-reset event handle. Never shares `hEvent` with writes. On `Drop`,
/// unconditionally cancels and synchronously drains any pending kernel I/O
/// before freeing the pinned buffer or `OVERLAPPED`.
pub struct OverlappedReadOp {
    pipe: HANDLE,
    event: OwnedEvent,
    ov: Pin<Box<OVERLAPPED>>,
    buf: Pin<Box<[u8]>>,
    pending: bool,
    cancel_io_ex_count: u64,
}

unsafe impl Send for OverlappedReadOp {}

impl OverlappedReadOp {
    pub fn new(pipe: HANDLE, capacity: usize) -> Result<Self> {
        let event = OwnedEvent::create_manual_reset()?;
        let mut ov = Box::pin(OVERLAPPED::default());
        ov.hEvent = event.raw();
        let buf = Pin::from(vec![0u8; capacity.max(1)].into_boxed_slice());
        Ok(Self {
            pipe,
            event,
            ov,
            buf,
            pending: false,
            cancel_io_ex_count: 0,
        })
    }

    pub fn event(&self) -> HANDLE {
        self.event.raw()
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn buffer(&self) -> &[u8] {
        &self.buf
    }

    pub fn cancel_io_ex_count(&self) -> u64 {
        self.cancel_io_ex_count
    }

    /// Starts an overlapped `ReadFile` into `buf[offset..offset + len]`.
    ///
    /// Returns:
    /// - `Ok(Some(n))` on immediate synchronous completion (`n == 0` signals EOF).
    /// - `Ok(None)` when `ERROR_IO_PENDING` (caller should wait on `self.event()`).
    /// - `Err(e)` on hard pipe error.
    pub fn start_read(&mut self, offset: usize, len: usize) -> Result<Option<usize>> {
        debug_assert!(!self.pending, "start_read called while previous read is pending");
        let end = offset.saturating_add(len).min(self.buf.len());
        let slice = &mut self.buf[offset..end];
        if slice.is_empty() {
            return Ok(Some(0));
        }

        self.event.reset()?;
        self.ov.Anonymous.Anonymous.Offset = 0;
        self.ov.Anonymous.Anonymous.OffsetHigh = 0;
        self.ov.hEvent = self.event.raw();

        let ov_ptr: *mut OVERLAPPED = &mut *self.ov;
        let res = unsafe { ReadFile(self.pipe, Some(slice), None, Some(ov_ptr)) };
        match res {
            Ok(()) => {
                let mut transferred = 0u32;
                unsafe { GetOverlappedResult(self.pipe, ov_ptr, &mut transferred, false)? };
                self.pending = false;
                Ok(Some(transferred as usize))
            }
            Err(e) if WIN32_ERROR::from_error(&e) == Some(ERROR_IO_PENDING) => {
                self.pending = true;
                Ok(None)
            }
            Err(e) => {
                self.pending = false;
                Err(e)
            }
        }
    }

    /// Polls or waits for a pending overlapped read to complete.
    ///
    /// Returns `Ok(None)` if no read is pending or if `!wait` and `ERROR_IO_INCOMPLETE`.
    pub fn complete_if_ready(&mut self, wait: bool) -> Result<Option<usize>> {
        if !self.pending {
            return Ok(None);
        }
        let mut transferred = 0u32;
        let ov_ptr: *const OVERLAPPED = &*self.ov;
        match unsafe { GetOverlappedResult(self.pipe, ov_ptr, &mut transferred, wait) } {
            Ok(()) => {
                self.pending = false;
                Ok(Some(transferred as usize))
            }
            Err(e) if !wait && WIN32_ERROR::from_error(&e) == Some(ERROR_IO_INCOMPLETE) => Ok(None),
            Err(e) => {
                self.pending = false;
                Err(e)
            }
        }
    }

    /// Cancels and synchronously drains an active read.
    ///
    /// Must ONLY be called during connection teardown / `Drop`, never during
    /// keystroke supersession (which would corrupt `PIPE_TYPE_BYTE` framing).
    pub fn cancel_and_drain(&mut self) -> usize {
        if !self.pending {
            return 0;
        }
        self.cancel_io_ex_count = self.cancel_io_ex_count.saturating_add(1);
        let transferred = cancel_and_drain_raw(self.pipe, &self.ov);
        self.pending = false;
        transferred
    }
}

impl Drop for OverlappedReadOp {
    fn drop(&mut self) {
        if self.pending {
            let _ = self.cancel_and_drain();
        }
    }
}

/// Dedicated heap-pinned overlapped write operation for a duplex named pipe.
///
/// Separate `Pin<Box<[u8]>>`, `OVERLAPPED`, and manual-reset event from reads.
/// Always drains any pending kernel write before releasing memory on `Drop`.
pub struct OverlappedWriteOp {
    pipe: HANDLE,
    event: OwnedEvent,
    ov: Pin<Box<OVERLAPPED>>,
    buf: Pin<Box<[u8]>>,
    pending: bool,
}

unsafe impl Send for OverlappedWriteOp {}

impl OverlappedWriteOp {
    pub fn new(pipe: HANDLE, capacity: usize) -> Result<Self> {
        let event = OwnedEvent::create_manual_reset()?;
        let mut ov = Box::pin(OVERLAPPED::default());
        ov.hEvent = event.raw();
        let buf = Pin::from(vec![0u8; capacity.max(1)].into_boxed_slice());
        Ok(Self {
            pipe,
            event,
            ov,
            buf,
            pending: false,
        })
    }

    pub fn event(&self) -> HANDLE {
        self.event.raw()
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    /// Writes the full byte slice using overlapped I/O, draining cleanly if
    /// `shutdown_event` fires or `timeout_ms` elapses.
    pub fn write_all_blocking(
        &mut self,
        data: &[u8],
        shutdown_event: Option<HANDLE>,
        timeout_ms: u32,
    ) -> Result<()> {
        debug_assert!(!self.pending, "write_all_blocking called while previous write is pending");
        let mut offset = 0usize;
        while offset < data.len() {
            let chunk_len = (data.len() - offset).min(self.buf.len());
            self.buf[..chunk_len].copy_from_slice(&data[offset..offset + chunk_len]);

            self.event.reset()?;
            self.ov.Anonymous.Anonymous.Offset = 0;
            self.ov.Anonymous.Anonymous.OffsetHigh = 0;
            self.ov.hEvent = self.event.raw();

            let ov_ptr: *mut OVERLAPPED = &mut *self.ov;
            let res = unsafe {
                WriteFile(self.pipe, Some(&self.buf[..chunk_len]), None, Some(ov_ptr))
            };

            let written = match res {
                Ok(()) => {
                    let mut transferred = 0u32;
                    unsafe { GetOverlappedResult(self.pipe, ov_ptr, &mut transferred, false)? };
                    transferred as usize
                }
                Err(e) if WIN32_ERROR::from_error(&e) == Some(ERROR_IO_PENDING) => {
                    self.pending = true;
                    let wait_res = if let Some(shutdown) = shutdown_event {
                        let handles = [self.event.raw(), shutdown];
                        unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) }
                    } else {
                        unsafe { WaitForSingleObject(self.event.raw(), timeout_ms) }
                    };

                    if wait_res == WAIT_OBJECT_0 {
                        let mut transferred = 0u32;
                        let r = unsafe {
                            GetOverlappedResult(self.pipe, ov_ptr, &mut transferred, true)
                        };
                        self.pending = false;
                        r?;
                        transferred as usize
                    } else {
                        let _ = self.cancel_and_drain();
                        let code = if wait_res == WAIT_TIMEOUT {
                            windows::Win32::Foundation::ERROR_TIMEOUT
                        } else {
                            ERROR_NOT_FOUND
                        };
                        return Err(Error::from(code));
                    }
                }
                Err(e) => {
                    self.pending = false;
                    return Err(e);
                }
            };

            if written == 0 {
                return Err(Error::from(ERROR_NOT_FOUND));
            }
            offset += written;
        }
        Ok(())
    }

    pub fn cancel_and_drain(&mut self) -> usize {
        if !self.pending {
            return 0;
        }
        let transferred = cancel_and_drain_raw(self.pipe, &self.ov);
        self.pending = false;
        transferred
    }
}

impl Drop for OverlappedWriteOp {
    fn drop(&mut self) {
        if self.pending {
            let _ = self.cancel_and_drain();
        }
    }
}

/// Convenience helper for `WaitForSingleObject` timeout default.
pub const WAIT_INFINITE: u32 = INFINITE;
