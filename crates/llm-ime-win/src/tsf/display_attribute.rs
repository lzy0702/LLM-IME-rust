use std::sync::atomic::{AtomicU32, Ordering};

use crate::com_try;
use crate::dll_state::ModuleRefGuard;
use crate::tsf::guids::GUID_DISPLAY_ATTRIBUTE;
use windows::Win32::Foundation::{
    E_INVALIDARG, E_NOTIMPL, E_POINTER, S_FALSE,
};
use windows::Win32::UI::TextServices::{
    IEnumTfDisplayAttributeInfo, IEnumTfDisplayAttributeInfo_Impl, ITfDisplayAttributeInfo,
    ITfDisplayAttributeInfo_Impl, TF_ATTR_INPUT, TF_CT_NONE, TF_DISPLAYATTRIBUTE,
    TF_DA_COLOR, TF_LS_SOLID,
};
use windows_core::{implement, BSTR, Error, GUID, Result};

#[implement(ITfDisplayAttributeInfo, Agile = false)]
pub struct DisplayAttributeInfo {
    _module_ref: ModuleRefGuard,
}

impl DisplayAttributeInfo {
    pub fn new() -> Self {
        Self {
            _module_ref: ModuleRefGuard::new(),
        }
    }
}

impl Default for DisplayAttributeInfo {
    fn default() -> Self {
        Self::new()
    }
}

impl ITfDisplayAttributeInfo_Impl for DisplayAttributeInfo_Impl {
    fn GetGUID(&self) -> Result<GUID> {
        com_try!(Ok(GUID_DISPLAY_ATTRIBUTE))
    }

    fn GetDescription(&self) -> Result<BSTR> {
        com_try!({
            let wide = llm_ime_proto::utf8_to_wide_strict("LLM IME inline preedit");
            Ok(BSTR::from_wide(&wide))
        })
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetAttributeInfo(&self, pda: *mut TF_DISPLAYATTRIBUTE) -> Result<()> {
        com_try!({
            if pda.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            let none_color = TF_DA_COLOR {
                r#type: TF_CT_NONE,
                Anonymous: Default::default(),
            };
            unsafe {
                *pda = TF_DISPLAYATTRIBUTE {
                    crText: none_color,
                    crBk: none_color,
                    lsStyle: TF_LS_SOLID,
                    fBoldLine: false.into(),
                    crLine: none_color,
                    bAttr: TF_ATTR_INPUT,
                };
            }
            Ok(())
        })
    }

    fn SetAttributeInfo(&self, _pda: *const TF_DISPLAYATTRIBUTE) -> Result<()> {
        com_try!(Err(Error::from_hresult(E_NOTIMPL)))
    }

    fn Reset(&self) -> Result<()> {
        com_try!(Ok(()))
    }
}

#[implement(IEnumTfDisplayAttributeInfo, Agile = false)]
pub struct DisplayAttributeEnum {
    index: AtomicU32,
    _module_ref: ModuleRefGuard,
}

impl DisplayAttributeEnum {
    pub fn new() -> Self {
        Self {
            index: AtomicU32::new(0),
            _module_ref: ModuleRefGuard::new(),
        }
    }

    fn with_index(index: u32) -> Self {
        Self {
            index: AtomicU32::new(index),
            _module_ref: ModuleRefGuard::new(),
        }
    }
}

impl Default for DisplayAttributeEnum {
    fn default() -> Self {
        Self::new()
    }
}

impl IEnumTfDisplayAttributeInfo_Impl for DisplayAttributeEnum_Impl {
    fn Clone(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        com_try!({
            let idx = self.index.load(Ordering::Acquire);
            Ok(DisplayAttributeEnum::with_index(idx).into())
        })
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn Next(
        &self,
        ulcount: u32,
        rginfo: *mut Option<ITfDisplayAttributeInfo>,
        pcfetched: *mut u32,
    ) -> Result<()> {
        com_try!({
            if rginfo.is_null() {
                if !pcfetched.is_null() {
                    unsafe { *pcfetched = 0 };
                }
                return Err(Error::from_hresult(E_POINTER));
            }
            if pcfetched.is_null() && ulcount > 1 {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            if ulcount == 0 {
                if !pcfetched.is_null() {
                    unsafe { *pcfetched = 0 };
                }
                return Ok(());
            }

            let mut produced = 0u32;
            if self.index.load(Ordering::Acquire) == 0
                && self
                    .index
                    .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                let item: ITfDisplayAttributeInfo = DisplayAttributeInfo::new().into();
                unsafe {
                    rginfo.write(Some(item));
                }
                produced = 1;
            }

            if !pcfetched.is_null() {
                unsafe { *pcfetched = produced };
            }
            if produced == ulcount {
                Ok(())
            } else {
                Err(Error::from_hresult(S_FALSE))
            }
        })
    }

    fn Reset(&self) -> Result<()> {
        com_try!({
            self.index.store(0, Ordering::Release);
            Ok(())
        })
    }

    fn Skip(&self, ulcount: u32) -> Result<()> {
        com_try!({
            if ulcount == 0 {
                return Ok(());
            }
            if self.index.swap(1, Ordering::AcqRel) != 0 {
                return Err(Error::from_hresult(S_FALSE));
            }
            if ulcount == 1 {
                Ok(())
            } else {
                Err(Error::from_hresult(S_FALSE))
            }
        })
    }
}

pub fn create_display_attribute_info(guid: &GUID) -> Result<ITfDisplayAttributeInfo> {
    if *guid != GUID_DISPLAY_ATTRIBUTE {
        return Err(Error::from_hresult(E_INVALIDARG));
    }
    Ok(DisplayAttributeInfo::new().into())
}

pub fn create_display_attribute_enum() -> IEnumTfDisplayAttributeInfo {
    DisplayAttributeEnum::new().into()
}
