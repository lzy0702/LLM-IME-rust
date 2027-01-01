#![cfg(unix)]

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

pub mod bridge;
pub mod key_map;
pub mod launcher;
pub mod uds_client;

pub use bridge::{
    ACT_COMMIT, ACT_HANDLED, ACT_MODE_CHANGED, ACT_NONE, ACT_UPDATE_CANDIDATES,
    ACT_UPDATE_PREEDIT, HIT_MISS, HIT_NEXT_PAGE, HIT_PREV_PAGE, LlmImeBridge,
    StateChangedCallback,
};
pub use key_map::{
    MAC_MOD_CAPS_LOCK, MAC_MOD_COMMAND, MAC_MOD_CONTROL, MAC_MOD_OPTION, MAC_MOD_SHIFT,
    ShiftTapTracker, build_key_modifiers, map_macos_keycode, should_passthrough_shortcut,
};
pub use launcher::{
    BackendLauncher, GGUF_MAGIC, LauncherConfig, LauncherState, MIN_GGUF_SIZE_BYTES,
    MISSING_MODEL_STATUS_TEXT, dir_contains_valid_gguf, has_usable_gguf, has_usable_gguf_no_env,
    is_valid_gguf_file, post_backend_restart_http,
};
pub use uds_client::{
    DesiredSession, MacCommandQueue, MacWorkerCommand, UdsClientHandle, UdsWorkerEvent,
    WireGenMapper, current_unix_epoch_ms, normalize_session_id,
};

#[repr(C)]
pub struct LlmImeCallbacks {
    pub user_data: *mut c_void,
    pub on_state_changed: StateChangedCallback,
}

pub struct LlmImeHandle {
    pub bridge: LlmImeBridge,
}

fn opt_cstr_to_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

fn string_to_c_ptr(value: String) -> *mut c_char {
    match CString::new(value) {
        Ok(c) => c.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

/// # Safety
/// `callbacks.user_data` and `callbacks.on_state_changed` must remain valid until
/// [`llm_ime_destroy`] returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_create(callbacks: LlmImeCallbacks) -> *mut LlmImeHandle {
    catch_unwind(AssertUnwindSafe(|| {
        let handle = Box::new(LlmImeHandle {
            bridge: LlmImeBridge::new(callbacks.user_data, callbacks.on_state_changed),
        });
        Box::into_raw(handle)
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// `handle` must be null or a pointer previously returned by [`llm_ime_create`]
/// that has not yet been destroyed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_destroy(handle: *mut LlmImeHandle) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return;
        }
        unsafe {
            drop(Box::from_raw(handle));
        }
    }));
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. `session_id_utf8`, if
/// non-null, must point to a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_activate_session(
    handle: *mut LlmImeHandle,
    session_id_utf8: *const c_char,
    current_modifier_flags: u64,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return;
        }
        let h = unsafe { &*handle };
        let sid = opt_cstr_to_str(session_id_utf8);
        h.bridge.activate_session(sid, current_modifier_flags);
    }));
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. `session_id_utf8`, if
/// non-null, must point to a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_deactivate_session(
    handle: *mut LlmImeHandle,
    session_id_utf8: *const c_char,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return;
        }
        let h = unsafe { &*handle };
        let sid = opt_cstr_to_str(session_id_utf8);
        h.bridge.deactivate_session(sid);
    }));
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_reset_session(handle: *mut LlmImeHandle) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return;
        }
        let h = unsafe { &*handle };
        h.bridge.reset_session();
    }));
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. `chars_utf8`, if
/// non-null, must point to a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_handle_key(
    handle: *mut LlmImeHandle,
    key_code: u16,
    modifier_flags: u64,
    mouse_buttons: u64,
    chars_utf8: *const c_char,
    is_flags_changed: bool,
) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ACT_NONE;
        }
        let h = unsafe { &*handle };
        let chars = opt_cstr_to_str(chars_utf8);
        h.bridge
            .handle_key(key_code, modifier_flags, mouse_buttons, chars, is_flags_changed)
    }))
    .unwrap_or(ACT_NONE)
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. Non-null return values
/// must be freed with [`llm_ime_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_take_commit_text(handle: *mut LlmImeHandle) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ptr::null_mut();
        }
        let h = unsafe { &*handle };
        match h.bridge.take_commit_text() {
            Some(text) => string_to_c_ptr(text),
            None => ptr::null_mut(),
        }
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. Non-null return values
/// must be freed with [`llm_ime_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_flush_composition(handle: *mut LlmImeHandle) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ptr::null_mut();
        }
        let h = unsafe { &*handle };
        match h.bridge.flush_composition() {
            Some(text) => string_to_c_ptr(text),
            None => ptr::null_mut(),
        }
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_commit_candidate(
    handle: *mut LlmImeHandle,
    page_item_index: usize,
) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ACT_NONE;
        }
        let h = unsafe { &*handle };
        h.bridge.commit_candidate(page_item_index)
    }))
    .unwrap_or(ACT_NONE)
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_turn_page(handle: *mut LlmImeHandle, delta: i32) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ACT_NONE;
        }
        let h = unsafe { &*handle };
        h.bridge.turn_page(delta)
    }))
    .unwrap_or(ACT_NONE)
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. Non-null return values
/// must be freed with [`llm_ime_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_get_state_json(handle: *mut LlmImeHandle) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ptr::null_mut();
        }
        let h = unsafe { &*handle };
        string_to_c_ptr(h.bridge.get_state_json())
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. If `item_text_widths` is
/// non-null, it must be valid for reads of `item_count` `f32` values. Non-null return
/// values must be freed with [`llm_ime_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_compute_layout_json(
    handle: *mut LlmImeHandle,
    vertical: bool,
    status_width: f32,
    page_indicator_width: f32,
    item_text_widths: *const f32,
    item_count: usize,
    max_width: f32,
) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ptr::null_mut();
        }
        let h = unsafe { &*handle };
        let widths = if item_text_widths.is_null() || item_count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(item_text_widths, item_count) }
        };
        let json = h.bridge.compute_layout_json(
            vertical,
            status_width,
            page_indicator_width,
            widths,
            max_width,
        );
        string_to_c_ptr(json)
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_hit_test(
    handle: *mut LlmImeHandle,
    x: f32,
    y: f32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return HIT_MISS;
        }
        let h = unsafe { &*handle };
        h.bridge.hit_test(x, y)
    }))
    .unwrap_or(HIT_MISS)
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_toggle_mode(handle: *mut LlmImeHandle) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ACT_NONE;
        }
        let h = unsafe { &*handle };
        h.bridge.toggle_mode()
    }))
    .unwrap_or(ACT_NONE)
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_toggle_punct(handle: *mut LlmImeHandle) -> u8 {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ACT_NONE;
        }
        let h = unsafe { &*handle };
        h.bridge.toggle_punct()
    }))
    .unwrap_or(ACT_NONE)
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_set_punct_style(handle: *mut LlmImeHandle, style: u8) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return;
        }
        let h = unsafe { &*handle };
        h.bridge.set_punct_style(style);
    }));
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_set_charset(handle: *mut LlmImeHandle, mode: u8) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return;
        }
        let h = unsafe { &*handle };
        h.bridge.set_charset(mode);
    }));
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_toggle_layout(handle: *mut LlmImeHandle) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return;
        }
        let h = unsafe { &*handle };
        h.bridge.toggle_layout();
    }));
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. Non-null return values
/// must be freed with [`llm_ime_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_get_admin_url(handle: *mut LlmImeHandle) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ptr::null_mut();
        }
        let h = unsafe { &*handle };
        match h.bridge.get_admin_url() {
            Some(url) => string_to_c_ptr(url),
            None => ptr::null_mut(),
        }
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`]. Non-null return values
/// must be freed with [`llm_ime_string_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_get_models_dir(handle: *mut LlmImeHandle) -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return ptr::null_mut();
        }
        let h = unsafe { &*handle };
        string_to_c_ptr(h.bridge.get_models_dir())
    }))
    .unwrap_or(ptr::null_mut())
}

/// # Safety
/// `handle` must be a valid pointer from [`llm_ime_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_restart_backend(handle: *mut LlmImeHandle) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle.is_null() {
            return;
        }
        let h = unsafe { &*handle };
        h.bridge.restart_backend();
    }));
}

/// # Safety
/// `ptr` must be null or a pointer previously returned by one of the `llm_ime_*`
/// functions in this library and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn llm_ime_string_free(ptr: *mut c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if ptr.is_null() {
            return;
        }
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }));
}
