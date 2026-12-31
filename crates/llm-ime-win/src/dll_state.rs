use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicPtr, Ordering};

use windows::Win32::Foundation::HMODULE;

static G_MODULE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static G_MODULE_REFS: AtomicI32 = AtomicI32::new(0);

pub fn set_dll_instance(module: HMODULE) {
    G_MODULE.store(module.0, Ordering::Release);
}

pub fn dll_instance() -> HMODULE {
    HMODULE(G_MODULE.load(Ordering::Acquire))
}

pub fn module_ref_count() -> i32 {
    G_MODULE_REFS.load(Ordering::Acquire)
}

pub(crate) fn module_add_ref() {
    G_MODULE_REFS.fetch_add(1, Ordering::AcqRel);
}

pub(crate) fn module_release() {
    G_MODULE_REFS.fetch_sub(1, Ordering::AcqRel);
}

#[derive(Debug)]
pub struct ModuleRefGuard(());

impl ModuleRefGuard {
    pub fn new() -> Self {
        module_add_ref();
        Self(())
    }
}

impl Default for ModuleRefGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for ModuleRefGuard {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl Drop for ModuleRefGuard {
    fn drop(&mut self) {
        module_release();
    }
}
