#![cfg(windows)]
#![allow(non_snake_case)]

use core::ffi::c_void;

use llm_ime_win::com::class_factory::{dll_can_unload_now, dll_get_class_object};
use llm_ime_win::com::registration::{dll_register_server, dll_unregister_server};
use llm_ime_win::dll_state::set_dll_instance;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
use windows_core::{GUID, HRESULT};

/// Internal `DllMain` implementation called via architecture-specific
/// `global_asm!` forwarding thunks below.
unsafe extern "system" fn dll_main_impl(
    instance: HMODULE,
    reason: u32,
    _reserved: *mut c_void,
) -> i32 {
    let _ = std::panic::catch_unwind(|| match reason {
        DLL_PROCESS_ATTACH => {
            set_dll_instance(instance);
            let _ = unsafe { DisableThreadLibraryCalls(instance) };
        }
        DLL_PROCESS_DETACH => {
            set_dll_instance(HMODULE::default());
        }
        _ => {}
    });
    1
}

// Expose `DllMain` to MSVC CRT `_DllMainCRTStartup` via `global_asm!` rather
// than `#[unsafe(no_mangle)]`: since Rust 1.100 (PR #158294), `rustc` writes
// `/EXPORT:` directives into `symbols.o`'s `.drectve` for every `no_mangle`
// symbol in a `cdylib`, which would leak `DllMain` into the PE export table
// alongside `LlmIme.def`'s 4 `PRIVATE` COM exports.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl DllMain",
    ".def DllMain; .scl 2; .type 32; .endef",
    "DllMain:",
    "jmp {target}",
    target = sym dll_main_impl,
);

#[cfg(target_arch = "x86")]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl _DllMain@12",
    ".def _DllMain@12; .scl 2; .type 32; .endef",
    "_DllMain@12:",
    "jmp {target}",
    target = sym dll_main_impl,
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".text",
    ".p2align 2",
    ".globl DllMain",
    ".def DllMain; .scl 2; .type 32; .endef",
    "DllMain:",
    "b {target}",
    target = sym dll_main_impl,
);

/// # Safety
/// Called by COM according to the `DllCanUnloadNow` contract.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    dll_can_unload_now()
}

/// # Safety
/// `clsid` and `riid` must be null or valid pointers to `GUID`.
/// `object` must be null or a valid writable pointer to `*mut c_void`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    riid: *const GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    llm_ime_win::com_try_hr!({
        if object.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        unsafe { *object = core::ptr::null_mut() };
        if clsid.is_null() || riid.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        unsafe { dll_get_class_object(&*clsid, &*riid, object) }
    })
}

/// # Safety
/// Called by `regsvr32`/installers according to the `DllRegisterServer` contract.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllRegisterServer() -> HRESULT {
    dll_register_server()
}

/// # Safety
/// Called by `regsvr32`/installers according to the `DllUnregisterServer` contract.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    dll_unregister_server()
}
