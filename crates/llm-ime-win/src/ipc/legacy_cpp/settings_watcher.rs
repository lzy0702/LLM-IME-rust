use std::ffi::c_void;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{ERROR_IO_PENDING, WAIT_OBJECT_0, WIN32_ERROR};
use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_INFORMATION,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::WaitForMultipleObjects;
use windows::core::HSTRING;

use crate::ipc::overlapped::{OwnedEvent, OwnedHandle};

const WATCH_BUF_LEN: usize = 8192;
const TARGET_FILENAME: &str = "settings.json";

/// Watches a directory for changes to `settings.json` using
/// `ReadDirectoryChangesW` with case-insensitive exact filename matching
/// (`CompareStringOrdinal(..., true)`), ignoring high-frequency `user-words.json`.
pub struct SettingsWatcher {
    shutdown: Arc<AtomicBool>,
    shutdown_event: Arc<OwnedEvent>,
    handle: Option<JoinHandle<()>>,
}

impl SettingsWatcher {
    pub fn start(dir_path: impl Into<String>, on_change: impl Fn() + Send + 'static) -> Self {
        let dir_path = dir_path.into();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_event =
            Arc::new(OwnedEvent::create_manual_reset().expect("create watcher shutdown event"));

        let s_flag = Arc::clone(&shutdown);
        let s_evt = Arc::clone(&shutdown_event);
        let handle = thread::Builder::new()
            .name("llm-ime-settings-watch".into())
            .spawn(move || watch_loop(dir_path, s_flag, s_evt, on_change))
            .expect("spawn SettingsWatcher thread");

        Self {
            shutdown,
            shutdown_event,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = self.shutdown_event.set();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SettingsWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn watch_loop(
    dir_path: String,
    shutdown: Arc<AtomicBool>,
    shutdown_event: Arc<OwnedEvent>,
    on_change: impl Fn(),
) {
    let dir_w = HSTRING::from(dir_path);
    let Ok(dir_handle) = (unsafe {
        CreateFileW(
            &dir_w,
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    }) else {
        return;
    };
    let dir = OwnedHandle::new(dir_handle);
    let Ok(io_event) = OwnedEvent::create_manual_reset() else {
        return;
    };

    let mut ov = Box::pin(OVERLAPPED::default());
    let mut buf: Pin<Box<[u32]>> =
        Pin::from(vec![0u32; WATCH_BUF_LEN / std::mem::size_of::<u32>()].into_boxed_slice());
    let target_w = HSTRING::from(TARGET_FILENAME);

    while !shutdown.load(Ordering::Acquire) {
        let _ = io_event.reset();
        ov.Anonymous.Anonymous.Offset = 0;
        ov.Anonymous.Anonymous.OffsetHigh = 0;
        ov.hEvent = io_event.raw();

        let ov_ptr: *mut OVERLAPPED = &mut *ov;
        let byte_len = std::mem::size_of_val(&*buf) as u32;
        let res = unsafe {
            ReadDirectoryChangesW(
                dir.raw(),
                buf.as_mut_ptr() as *mut c_void,
                byte_len,
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
                None,
                Some(ov_ptr),
                None,
            )
        };

        let bytes = match res {
            Ok(()) => {
                let mut transferred = 0u32;
                if unsafe { GetOverlappedResult(dir.raw(), ov_ptr, &mut transferred, false) }
                    .is_err()
                {
                    break;
                }
                transferred as usize
            }
            Err(e) if WIN32_ERROR::from_error(&e) == Some(ERROR_IO_PENDING) => {
                let handles = [io_event.raw(), shutdown_event.raw()];
                let wait = unsafe { WaitForMultipleObjects(&handles, false, u32::MAX) };
                if wait == WAIT_OBJECT_0 {
                    let mut transferred = 0u32;
                    if unsafe { GetOverlappedResult(dir.raw(), ov_ptr, &mut transferred, true) }
                        .is_err()
                    {
                        break;
                    }
                    transferred as usize
                } else {
                    unsafe {
                        let _ = CancelIoEx(dir.raw(), Some(ov_ptr));
                        let mut transferred = 0u32;
                        let _ = GetOverlappedResult(dir.raw(), ov_ptr, &mut transferred, true);
                    }
                    break;
                }
            }
            Err(_) => break,
        };

        let byte_slice = unsafe {
            std::slice::from_raw_parts(buf.as_ptr() as *const u8, bytes.min(byte_len as usize))
        };
        if matches_settings_json(byte_slice, &target_w) {
            on_change();
        }
    }
}

fn matches_settings_json(buf: &[u8], target: &[u16]) -> bool {
    let filename_offset = std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
    let align = std::mem::align_of::<FILE_NOTIFY_INFORMATION>();
    let mut offset = 0usize;
    while offset.saturating_add(filename_offset) <= buf.len() {
        let entry_ptr = unsafe { buf.as_ptr().add(offset) as *const FILE_NOTIFY_INFORMATION };
        let (next_entry_offset, file_name_length) = if (entry_ptr as usize).is_multiple_of(align)
            && offset.saturating_add(std::mem::size_of::<FILE_NOTIFY_INFORMATION>()) <= buf.len()
        {
            let info = unsafe { std::ptr::read_unaligned(entry_ptr) };
            (info.NextEntryOffset, info.FileNameLength)
        } else {
            let next_off =
                u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap_or([0; 4]));
            let name_len =
                u32::from_ne_bytes(buf[offset + 8..offset + 12].try_into().unwrap_or([0; 4]));
            (next_off, name_len)
        };

        let name_len_units = (file_name_length as usize) / 2;
        let name_byte_start = offset.saturating_add(filename_offset);
        let name_byte_end = name_byte_start.saturating_add(name_len_units.saturating_mul(2));
        if name_byte_end <= buf.len() {
            let name_units: Vec<u16> = buf[name_byte_start..name_byte_end]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_ne_bytes(*c))
                .collect();
            if unsafe { CompareStringOrdinal(&name_units, target, true) } == CSTR_EQUAL {
                return true;
            }
        }
        if next_entry_offset == 0 {
            break;
        }
        let next = offset.saturating_add(next_entry_offset as usize);
        if next <= offset {
            break;
        }
        offset = next;
    }
    false
}
