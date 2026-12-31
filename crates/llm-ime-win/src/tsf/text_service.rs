use crate::dll_state::ModuleRefGuard;
use windows::Win32::Foundation::E_NOTIMPL;
use windows::Win32::UI::TextServices::{
    ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl, ITfTextInputProcessor_Impl,
    ITfThreadMgr,
};
use windows_core::{implement, Error, InRef, Result};

/// Minimal Stage 1A `TextService` stub so `ClassFactory::CreateInstance` compiles
/// and links cleanly. Full 14-interface implementation lands in Task 10.
#[implement(ITfTextInputProcessorEx, Agile = false)]
pub struct TextService {
    _module_ref: ModuleRefGuard,
}

impl TextService {
    pub fn new() -> Self {
        Self {
            _module_ref: ModuleRefGuard::new(),
        }
    }
}

impl Default for TextService {
    fn default() -> Self {
        Self::new()
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, _ptim: InRef<'_, ITfThreadMgr>, _tid: u32) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }

    fn Deactivate(&self) -> Result<()> {
        Ok(())
    }
}

impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(&self, _ptim: InRef<'_, ITfThreadMgr>, _tid: u32, _dwflags: u32) -> Result<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}
