#![allow(clippy::collapsible_if)]

use std::sync::Mutex;

use llm_ime_fe_core::CandidateWindowContent;
use windows::Win32::Foundation::{
    E_INVALIDARG, E_NOTIMPL, E_POINTER, E_UNEXPECTED, ERROR_MORE_DATA, LPARAM, WPARAM,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP};
use windows::Win32::UI::TextServices::{
    ITfCandidateListUIElementBehavior, ITfCandidateListUIElementBehavior_Impl,
    ITfCandidateListUIElement_Impl, ITfDocumentMgr, ITfIntegratableCandidateListUIElement,
    ITfIntegratableCandidateListUIElement_Impl, ITfUIElement_Impl, STYLE_ACTIVE_SELECTION,
    TF_CLUIE_COUNT, TF_CLUIE_CURRENTPAGE, TF_CLUIE_DOCUMENTMGR, TF_CLUIE_PAGEINDEX,
    TF_CLUIE_SELECTION, TF_CLUIE_STRING, TfIntegratableCandidateListSelectionStyle,
};
use windows_core::{implement, BOOL, BSTR, Error, GUID, Result};

use crate::com_try;
use crate::dll_state::ModuleRefGuard;
use crate::tsf::guids::GUID_CANDIDATE_UI_ELEMENT;

#[derive(Default)]
pub struct CandidateUiElementCallbacks {
    pub document_mgr: Option<Box<dyn Fn() -> Option<ITfDocumentMgr> + Send + Sync>>,
    pub set_page_start: Option<Box<dyn Fn(usize) + Send + Sync>>,
    pub highlight: Option<Box<dyn Fn(usize) + Send + Sync>>,
    pub select: Option<Box<dyn Fn(usize) + Send + Sync>>,
    pub abort: Option<Box<dyn Fn() + Send + Sync>>,
    pub finalize_raw: Option<Box<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
struct UiElementState {
    content: CandidateWindowContent,
    shown: bool,
    integration_style: GUID,
}

/// 4-IID TSF UILess candidate list element (`ITfUIElement`, `ITfCandidateListUIElement`,
/// `ITfCandidateListUIElementBehavior`, `ITfIntegratableCandidateListUIElement`).
///
/// Uses `Agile = false` for STA apartment safety.
#[implement(
    ITfCandidateListUIElementBehavior,
    ITfIntegratableCandidateListUIElement,
    Agile = false
)]
pub struct CandidateUiElement {
    state: Mutex<UiElementState>,
    callbacks: CandidateUiElementCallbacks,
    _module_ref: ModuleRefGuard,
}

impl CandidateUiElement {
    pub fn new(callbacks: CandidateUiElementCallbacks) -> Self {
        Self {
            state: Mutex::new(UiElementState::default()),
            callbacks,
            _module_ref: ModuleRefGuard::new(),
        }
    }

    pub fn set_content(&self, content: CandidateWindowContent) {
        if let Ok(mut guard) = self.state.lock() {
            guard.content = content;
        }
    }
}

impl ITfUIElement_Impl for CandidateUiElement_Impl {
    fn GetDescription(&self) -> Result<BSTR> {
        Ok(BSTR::from("LLM IME candidate list"))
    }

    fn GetGUID(&self) -> Result<GUID> {
        Ok(GUID_CANDIDATE_UI_ELEMENT)
    }

    fn Show(&self, bshow: BOOL) -> Result<()> {
        if let Ok(mut guard) = self.state.lock() {
            guard.shown = bshow.as_bool();
        }
        Ok(())
    }

    fn IsShown(&self) -> Result<BOOL> {
        let shown = self.state.lock().map(|g| g.shown).unwrap_or(false);
        Ok(shown.into())
    }
}

impl ITfCandidateListUIElement_Impl for CandidateUiElement_Impl {
    fn GetUpdatedFlags(&self) -> Result<u32> {
        Ok(TF_CLUIE_DOCUMENTMGR
            | TF_CLUIE_COUNT
            | TF_CLUIE_SELECTION
            | TF_CLUIE_STRING
            | TF_CLUIE_PAGEINDEX
            | TF_CLUIE_CURRENTPAGE)
    }

    fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
        com_try!({
            let Some(cb) = self.callbacks.document_mgr.as_ref() else {
                return Err(Error::from_hresult(E_NOTIMPL));
            };
            cb().ok_or_else(|| Error::from_hresult(E_UNEXPECTED))
        })
    }

    fn GetCount(&self) -> Result<u32> {
        let count = self
            .state
            .lock()
            .map(|g| g.content.total_count as u32)
            .unwrap_or(0);
        Ok(count)
    }

    fn GetSelection(&self) -> Result<u32> {
        let idx = self
            .state
            .lock()
            .map(|g| g.content.selected_index as u32)
            .unwrap_or(0);
        Ok(idx)
    }

    fn GetString(&self, uindex: u32) -> Result<BSTR> {
        com_try!({
            let target = uindex as usize;
            let guard = self
                .state
                .lock()
                .map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
            for item in &guard.content.items {
                if item.candidate_index == target {
                    return Ok(BSTR::from(item.word.as_str()));
                }
            }
            Err(Error::from_hresult(E_INVALIDARG))
        })
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetPageIndex(&self, pindex: *mut u32, usize_len: u32, pupagecnt: *mut u32) -> Result<()> {
        com_try!({
            if pupagecnt.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            let (pages, page_size) = {
                let guard = self
                    .state
                    .lock()
                    .map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                (guard.content.page_count as u32, guard.content.page_size as u32)
            };
            // Always guard null / zero-length BEFORE `slice::from_raw_parts_mut`.
            if pindex.is_null() || usize_len == 0 {
                unsafe {
                    *pupagecnt = pages;
                }
                return Ok(());
            }
            if usize_len < pages {
                unsafe {
                    *pupagecnt = pages;
                }
                return Err(Error::from_hresult(ERROR_MORE_DATA.to_hresult()));
            }
            let slice = unsafe { std::slice::from_raw_parts_mut(pindex, pages as usize) };
            for (page, slot) in slice.iter_mut().enumerate() {
                *slot = (page as u32).saturating_mul(page_size);
            }
            unsafe {
                *pupagecnt = pages;
            }
            Ok(())
        })
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn SetPageIndex(&self, pindex: *const u32, upagecnt: u32) -> Result<()> {
        com_try!({
            if pindex.is_null() || upagecnt == 0 {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            let current_start = {
                let guard = self
                    .state
                    .lock()
                    .map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                guard.content.page_index.saturating_mul(guard.content.page_size) as u32
            };
            let slice = unsafe { std::slice::from_raw_parts(pindex, upagecnt as usize) };
            if !slice.contains(&current_start) {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            let Some(cb) = self.callbacks.set_page_start.as_ref() else {
                return Err(Error::from_hresult(E_INVALIDARG));
            };
            cb(current_start as usize);
            Ok(())
        })
    }

    fn GetCurrentPage(&self) -> Result<u32> {
        let page = self
            .state
            .lock()
            .map(|g| g.content.page_index as u32)
            .unwrap_or(0);
        Ok(page)
    }
}

impl ITfCandidateListUIElementBehavior_Impl for CandidateUiElement_Impl {
    fn SetSelection(&self, nindex: u32) -> Result<()> {
        com_try!({
            let idx = nindex as usize;
            {
                let mut guard = self
                    .state
                    .lock()
                    .map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                if idx >= guard.content.total_count {
                    return Err(Error::from_hresult(E_INVALIDARG));
                }
                guard.content.selected_index = idx;
            }
            if let Some(cb) = self.callbacks.highlight.as_ref() {
                cb(idx);
            }
            Ok(())
        })
    }

    fn Finalize(&self) -> Result<()> {
        com_try!({
            let selected = {
                let guard = self
                    .state
                    .lock()
                    .map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                if guard.content.total_count == 0 {
                    return Err(Error::from_hresult(E_UNEXPECTED));
                }
                guard.content.selected_index
            };
            if let Some(cb) = self.callbacks.select.as_ref() {
                cb(selected);
            }
            Ok(())
        })
    }

    fn Abort(&self) -> Result<()> {
        com_try!({
            if let Some(cb) = self.callbacks.abort.as_ref() {
                cb();
            }
            Ok(())
        })
    }
}

impl ITfIntegratableCandidateListUIElement_Impl for CandidateUiElement_Impl {
    fn SetIntegrationStyle(&self, guidintegrationstyle: &GUID) -> Result<()> {
        if let Ok(mut guard) = self.state.lock() {
            guard.integration_style = *guidintegrationstyle;
        }
        Ok(())
    }

    fn GetSelectionStyle(&self) -> Result<TfIntegratableCandidateListSelectionStyle> {
        Ok(STYLE_ACTIVE_SELECTION)
    }

    fn OnKeyDown(&self, wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        com_try!({
            let key = wparam.0 as u16;
            let (selected, total, page_index, page_size, page_count, digit_target) = {
                let guard = self
                    .state
                    .lock()
                    .map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                let digit = if (b'1' as u16..=b'9' as u16).contains(&key) {
                    let offset = (key - b'1' as u16) as usize;
                    guard.content.items.get(offset).map(|i| i.candidate_index)
                } else {
                    None
                };
                (
                    guard.content.selected_index,
                    guard.content.total_count,
                    guard.content.page_index,
                    guard.content.page_size,
                    guard.content.page_count,
                    digit,
                )
            };

            if key == VK_UP.0 && selected > 0 {
                self.SetSelection((selected - 1) as u32)?;
                return Ok(true.into());
            }
            if key == VK_DOWN.0 && selected + 1 < total {
                self.SetSelection((selected + 1) as u32)?;
                return Ok(true.into());
            }
            if key == VK_LEFT.0 || key == VK_RIGHT.0 {
                if let Some(cb) = self.callbacks.set_page_start.as_ref() {
                    if key == VK_LEFT.0 && page_index > 0 {
                        cb((page_index - 1) * page_size);
                    } else if key == VK_RIGHT.0 && page_index + 1 < page_count {
                        cb((page_index + 1) * page_size);
                    }
                    return Ok(true.into());
                }
            }
            if (b'1' as u16..=b'9' as u16).contains(&key) {
                if let (Some(idx), Some(cb)) = (digit_target, self.callbacks.select.as_ref()) {
                    cb(idx);
                }
                return Ok(true.into());
            }
            if key == VK_RETURN.0 {
                self.Finalize()?;
                return Ok(true.into());
            }
            if key == VK_ESCAPE.0 {
                self.Abort()?;
                return Ok(true.into());
            }
            Ok(false.into())
        })
    }

    fn ShowCandidateNumbers(&self) -> Result<BOOL> {
        Ok(true.into())
    }

    fn FinalizeExactCompositionString(&self) -> Result<()> {
        com_try!({
            if let Some(cb) = self.callbacks.finalize_raw.as_ref() {
                cb();
            }
            Ok(())
        })
    }
}
