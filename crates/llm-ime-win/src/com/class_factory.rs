use std::ffi::c_void;

use crate::dll_state::{module_add_ref, module_ref_count, module_release, ModuleRefGuard};
use crate::tsf::guids::GUID_TEXT_SERVICE_CLSID;
use crate::tsf::text_service::TextService;
use crate::{com_try, com_try_hr};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::TextServices::ITfTextInputProcessorEx;
use windows_core::{implement, BOOL, Error, GUID, HRESULT, InRef, Interface, IUnknown, Result};

#[implement(IClassFactory, Agile = false)]
pub struct ClassFactory {
    _module_ref: ModuleRefGuard,
}

impl ClassFactory {
    pub fn new() -> Self {
        Self {
            _module_ref: ModuleRefGuard::new(),
        }
    }
}

impl Default for ClassFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl IClassFactory_Impl for ClassFactory_Impl {
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn CreateInstance(
        &self,
        punkouter: InRef<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        com_try!({
            if ppvobject.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            unsafe { *ppvobject = std::ptr::null_mut() };
            if riid.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            if !punkouter.is_null() {
                return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
            }

            let service: ITfTextInputProcessorEx = TextService::new().into();
            let hr = unsafe { service.query(riid, ppvobject) };
            hr.ok()
        })
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        com_try!({
            if flock.as_bool() {
                module_add_ref();
            } else {
                module_release();
            }
            Ok(())
        })
    }
}

/// # Safety
/// `object` must be either null or a valid writable pointer to a `*mut c_void`.
pub unsafe fn dll_get_class_object(
    clsid: &GUID,
    riid: &GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    com_try_hr!({
        if object.is_null() {
            return E_POINTER;
        }
        unsafe { *object = std::ptr::null_mut() };
        if *clsid != GUID_TEXT_SERVICE_CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = ClassFactory::new().into();
        unsafe { factory.query(riid, object) }
    })
}

pub fn dll_can_unload_now() -> HRESULT {
    com_try_hr!(if module_ref_count() == 0 {
        S_OK
    } else {
        S_FALSE
    })
}
