use std::ffi::{CString, c_void};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use llm_ime_fe_core::{sanitize_diagnostic_line, should_log_diagnostic};
use windows::Win32::Foundation::{
    CloseHandle, E_FAIL, FreeLibrary, HANDLE, INVALID_HANDLE_VALUE, S_OK,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
};
use windows::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::SystemInformation::{GetSystemTime, GetTickCount64};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::core::{HRESULT, HSTRING, w};

use crate::system::runtime_paths::{current_process_session_id, diagnostics_dir};

pub const MAX_DIAGNOSTIC_LOG_BYTES: usize = llm_ime_fe_core::MAX_DIAGNOSTIC_LOG_BYTES;
pub const DIAGNOSTIC_LOG_FILE_NAME: &str = "frontend-diagnostics.log";
pub const DIAGNOSTIC_PREVIOUS_LOG_FILE_NAME: &str = "frontend-diagnostics.1.log";

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const MINI_DUMP_NORMAL: u32 = 0;

struct CrashHandlerState {
    count: u32,
    ptr: usize,
}

static DIAGNOSTIC_MUTEX: Mutex<()> = Mutex::new(());
static CRASH_HANDLER_STATE: Mutex<CrashHandlerState> =
    Mutex::new(CrashHandlerState { count: 0, ptr: 0 });

#[repr(C)]
struct MinidumpExceptionInformation {
    thread_id: u32,
    exception_pointers: *mut EXCEPTION_POINTERS,
    client_pointers: i32,
}

type MiniDumpWriteDumpFn = unsafe extern "system" fn(
    h_process: HANDLE,
    process_id: u32,
    h_file: HANDLE,
    dump_type: u32,
    exception_param: *const MinidumpExceptionInformation,
    user_stream_param: *const c_void,
    callback_param: *const c_void,
) -> i32;

fn diagnostic_timestamp() -> String {
    let time = unsafe { GetSystemTime() };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond, time.wMilliseconds
    )
}

fn verbose_diagnostics_enabled() -> bool {
    std::env::var("LLM_IME_DIAG_VERBOSE").is_ok_and(|v| v == "1")
}

/// Writes a diagnostic log line to the session diagnostics directory, gated
/// through `llm_ime_fe_core::should_log_diagnostic` and rolled at 256 KiB.
pub fn write_diagnostic(line: &str) {
    let verbose = verbose_diagnostics_enabled();
    if !should_log_diagnostic(line, verbose) {
        return;
    }
    let dir = diagnostics_dir();
    write_diagnostic_to_dir(&dir, line, verbose);
}

/// Writes a diagnostic log line into `dir` with 256 KiB dual-file rolling.
pub fn write_diagnostic_to_dir(dir: &Path, line: &str, verbose: bool) {
    if !should_log_diagnostic(line, verbose) {
        return;
    }
    let sanitized = sanitize_diagnostic_line(line);
    let entry = format!("{} {}\n", diagnostic_timestamp(), sanitized);

    let _guard = DIAGNOSTIC_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let current = dir.join(DIAGNOSTIC_LOG_FILE_NAME);
    let previous = dir.join(DIAGNOSTIC_PREVIOUS_LOG_FILE_NAME);

    if let Ok(meta) = fs::metadata(&current) {
        let size = meta.len() as usize;
        if size > 0 && size.saturating_add(entry.len()) > MAX_DIAGNOSTIC_LOG_BYTES {
            let _ = fs::remove_file(&previous);
            if fs::rename(&current, &previous).is_err() {
                return;
            }
        }
    }

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&current) {
        let _ = file.write_all(entry.as_bytes());
    }
}

/// Dynamically loads `dbghelp.dll` from System32 and writes a minidump to `path`.
pub fn write_minidump_for_path(path: &Path) -> HRESULT {
    write_minidump_internal(std::ptr::null_mut(), path)
}

fn write_minidump_internal(exception: *mut EXCEPTION_POINTERS, path: &Path) -> HRESULT {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = fs::create_dir_all(parent);
    }

    let file = match unsafe {
        CreateFileW(
            &HSTRING::from(path.as_os_str()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    } {
        Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => h,
        Ok(_) => return E_FAIL,
        Err(e) => return e.code(),
    };

    let dbghelp = match unsafe { LoadLibraryExW(w!("dbghelp.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        Ok(m) if !m.is_invalid() => m,
        Ok(_) => {
            unsafe {
                let _ = CloseHandle(file);
            }
            return E_FAIL;
        }
        Err(e) => {
            unsafe {
                let _ = CloseHandle(file);
            }
            return e.code();
        }
    };

    let sym = CString::new("MiniDumpWriteDump").expect("static cstring");
    let proc = unsafe { GetProcAddress(dbghelp, windows::core::PCSTR(sym.as_ptr().cast())) };
    let hr = if let Some(proc_fn) = proc {
        let write_dump: MiniDumpWriteDumpFn = unsafe { std::mem::transmute(proc_fn) };
        let info = MinidumpExceptionInformation {
            thread_id: unsafe { GetCurrentThreadId() },
            exception_pointers: exception,
            client_pointers: 0,
        };
        let info_ptr = if exception.is_null() {
            std::ptr::null()
        } else {
            &info as *const _
        };
        let ok = unsafe {
            write_dump(
                GetCurrentProcess(),
                GetCurrentProcessId(),
                file,
                MINI_DUMP_NORMAL,
                info_ptr,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if ok != 0 {
            S_OK
        } else {
            unsafe { windows::Win32::Foundation::GetLastError().to_hresult() }
        }
    } else {
        E_FAIL
    };

    unsafe {
        let _ = FreeLibrary(dbghelp);
        let _ = CloseHandle(file);
    }
    hr
}

const SEH_SEVERITY_ERROR_MASK: u32 = 0xC000_0000;
const SEH_CPP_EXCEPTION_CODE: u32 = 0xE06D_7363;

unsafe extern "system" fn crash_filter(exception: *mut EXCEPTION_POINTERS) -> i32 {
    let _ = std::panic::catch_unwind(|| {
        if exception.is_null() {
            return;
        }
        let record = unsafe { (*exception).ExceptionRecord };
        if record.is_null() {
            return;
        }
        let code = unsafe { (*record).ExceptionCode.0 as u32 };
        // Ignore informational/warning SEH notifications (DbgPrint, RPC, thread naming)
        // and caught C++ `throw` (`0xE06D7363`) exceptions in the host process.
        if (code & SEH_SEVERITY_ERROR_MASK) != SEH_SEVERITY_ERROR_MASK
            || code == SEH_CPP_EXCEPTION_CODE
        {
            return;
        }

        let sid = current_process_session_id().unwrap_or(0);
        let pid = unsafe { GetCurrentProcessId() };
        let ticks = unsafe { GetTickCount64() };
        let file = diagnostics_dir().join(format!("llm-ime-s{sid}-p{pid}-{ticks}.dmp"));
        let _ = write_minidump_internal(exception, &file);
    });
    EXCEPTION_CONTINUE_SEARCH
}

/// Installs the vectored crash dump handler when `LLM_IME_CRASH_DUMP=1`,
/// returning `true` if a reference was acquired on `CRASH_HANDLER_STATE`.
pub(crate) fn install_crash_dump_handler_tracked() -> bool {
    if std::env::var("LLM_IME_CRASH_DUMP").ok().as_deref() != Some("1") {
        return false;
    }
    let mut state = CRASH_HANDLER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.count == 0 {
        let handle = unsafe { AddVectoredExceptionHandler(1, Some(crash_filter)) };
        if handle.is_null() {
            return false;
        }
        state.ptr = handle as usize;
        state.count = 1;
    } else {
        state.count = state.count.saturating_add(1);
    }
    true
}

/// Installs the vectored crash dump handler when `LLM_IME_CRASH_DUMP=1`.
pub fn install_crash_dump_handler_if_enabled() {
    let _ = install_crash_dump_handler_tracked();
}

/// Removes the vectored crash dump handler if installed.
pub fn remove_crash_dump_handler() {
    let mut state = CRASH_HANDLER_STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.count == 0 {
        return;
    }
    state.count -= 1;
    if state.count == 0 {
        let handle = std::mem::replace(&mut state.ptr, 0) as *mut c_void;
        if !handle.is_null() {
            unsafe {
                let _ = RemoveVectoredExceptionHandler(handle);
            }
        }
    }
}
