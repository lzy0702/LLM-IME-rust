use llm_ime_fe_core::{build_language_bar_text, build_language_bar_tooltip};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_POINTER, HWND, POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows::Win32::UI::TextServices::{
    IEnumTfDisplayAttributeInfo, ITfDisplayAttributeInfo, ITfDisplayAttributeProvider_Impl,
    ITfFnConfigure, ITfFnConfigure_Impl, ITfFnGetPreferredTouchKeyboardLayout,
    ITfFnGetPreferredTouchKeyboardLayout_Impl, ITfFunctionProvider_Impl, ITfFunction_Impl,
    ITfLangBarItemButton_Impl, ITfLangBarItemSink, ITfLangBarItemSink_Impl, ITfLangBarItem_Impl,
    ITfMenu, ITfSource_Impl, TF_LANGBARITEMINFO, TF_LBI_STYLE_BTN_BUTTON, TfLBIClick,
    TKBLayoutType, TKBLT_OPTIMIZED,
};
use windows_core::{BOOL, BSTR, Error, GUID, IUnknown, IUnknownImpl, Interface, Result};

use crate::com_try;
use crate::tsf::display_attribute::{create_display_attribute_enum, create_display_attribute_info};
use crate::tsf::guids::{
    GUID_FUNCTION_PROVIDER, GUID_TEXT_SERVICE_CLSID, LANGID_ZH_CN, TEXT_SERVICE_DESCRIPTION,
};
use crate::tsf::text_service::{TextService_Impl, TF_INVALID_COOKIE};

impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        com_try!(Ok(create_display_attribute_enum()))
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetDisplayAttributeInfo(&self, guid: *const GUID) -> Result<ITfDisplayAttributeInfo> {
        com_try!({
            if guid.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            create_display_attribute_info(unsafe { &*guid })
        })
    }
}

impl ITfFunctionProvider_Impl for TextService_Impl {
    fn GetType(&self) -> Result<GUID> {
        Ok(GUID_FUNCTION_PROVIDER)
    }

    fn GetDescription(&self) -> Result<BSTR> {
        let wide = llm_ime_proto::utf8_to_wide_strict(TEXT_SERVICE_DESCRIPTION);
        Ok(BSTR::from_wide(&wide))
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetFunction(&self, rguid: *const GUID, riid: *const GUID) -> Result<IUnknown> {
        com_try!({
            if rguid.is_null() || riid.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            let group = unsafe { *rguid };
            if group != GUID_FUNCTION_PROVIDER {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            let target = unsafe { *riid };
            if target == ITfFnConfigure::IID {
                let obj: ITfFnConfigure = self.to_interface();
                Ok(obj.cast()?)
            } else if target == ITfFnGetPreferredTouchKeyboardLayout::IID {
                let obj: ITfFnGetPreferredTouchKeyboardLayout = self.to_interface();
                Ok(obj.cast()?)
            } else {
                Err(Error::from_hresult(E_NOINTERFACE))
            }
        })
    }
}

// Shared base interface for both `ITfFnConfigure` and `ITfFnGetPreferredTouchKeyboardLayout`.
// Because `ITfFnConfigure` is listed first in `#[implement(...)]`, QI(IID_ITfFunction)
// resolves to `ITfFnConfigure`'s vtable.
impl ITfFunction_Impl for TextService_Impl {
    fn GetDisplayName(&self) -> Result<BSTR> {
        let wide = llm_ime_proto::utf8_to_wide_strict(TEXT_SERVICE_DESCRIPTION);
        Ok(BSTR::from_wide(&wide))
    }
}

impl ITfFnConfigure_Impl for TextService_Impl {
    fn Show(&self, _hwndparent: HWND, _langid: u16, _rguidprofile: *const GUID) -> Result<()> {
        Ok(())
    }
}

impl ITfFnGetPreferredTouchKeyboardLayout_Impl for TextService_Impl {
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetLayout(
        &self,
        ptkblayouttype: *mut TKBLayoutType,
        pwpreferredlayoutid: *const u16,
    ) -> Result<()> {
        com_try!({
            if ptkblayouttype.is_null() || pwpreferredlayoutid.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            unsafe {
                *ptkblayouttype = TKBLT_OPTIMIZED;
                *pwpreferredlayoutid.cast_mut() = LANGID_ZH_CN;
            }
            Ok(())
        })
    }
}

impl ITfLangBarItem_Impl for TextService_Impl {
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetInfo(&self, pinfo: *mut TF_LANGBARITEMINFO) -> Result<()> {
        com_try!({
            if pinfo.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            let mut info = TF_LANGBARITEMINFO {
                clsidService: GUID_TEXT_SERVICE_CLSID,
                guidItem: GUID_FUNCTION_PROVIDER,
                dwStyle: TF_LBI_STYLE_BTN_BUTTON,
                ulSort: 0,
                szDescription: [0; 32],
            };
            let wide: Vec<u16> = TEXT_SERVICE_DESCRIPTION.encode_utf16().collect();
            let n = wide.len().min(info.szDescription.len() - 1);
            info.szDescription[..n].copy_from_slice(&wide[..n]);
            unsafe { *pinfo = info };
            Ok(())
        })
    }

    fn GetStatus(&self) -> Result<u32> {
        Ok(0)
    }

    fn Show(&self, _fshow: BOOL) -> Result<()> {
        Ok(())
    }

    fn GetTooltipString(&self) -> Result<BSTR> {
        com_try!({
            let state = self.ui.get()?.borrow().langbar_state;
            let text = build_language_bar_tooltip(&state);
            let wide = llm_ime_proto::utf8_to_wide_strict(&text);
            Ok(BSTR::from_wide(&wide))
        })
    }
}

impl ITfLangBarItemButton_Impl for TextService_Impl {
    fn OnClick(&self, _click: TfLBIClick, _pt: &POINT, _prcarea: *const RECT) -> Result<()> {
        com_try!({
            self.toggle_ascii_mode();
            Ok(())
        })
    }

    fn InitMenu(&self, _pmenu: windows_core::InRef<'_, ITfMenu>) -> Result<()> {
        Ok(())
    }

    fn OnMenuSelect(&self, _wid: u32) -> Result<()> {
        Ok(())
    }

    fn GetIcon(&self) -> Result<HICON> {
        Ok(HICON::default())
    }

    fn GetText(&self) -> Result<BSTR> {
        com_try!({
            let state = self.ui.get()?.borrow().langbar_state;
            let text = build_language_bar_text(&state);
            let wide = llm_ime_proto::utf8_to_wide_strict(text);
            Ok(BSTR::from_wide(&wide))
        })
    }
}

impl ITfSource_Impl for TextService_Impl {
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn AdviseSink(
        &self,
        riid: *const GUID,
        punk: windows_core::InRef<'_, IUnknown>,
    ) -> Result<u32> {
        com_try!({
            if riid.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            if unsafe { *riid } != ITfLangBarItemSink::IID {
                return Err(Error::from_hresult(E_NOINTERFACE));
            }
            let Some(unk) = punk.as_ref() else {
                return Err(Error::from_hresult(E_INVALIDARG));
            };
            let sink: ITfLangBarItemSink = unk.cast()?;
            self.tsf.get()?.borrow_mut().langbar_item_sink = Some(sink);
            let cookie = 1u32;
            self.langbar_sink_cookie.get()?.set(cookie);
            Ok(cookie)
        })
    }

    fn UnadviseSink(&self, dwcookie: u32) -> Result<()> {
        com_try!({
            let cur = self.langbar_sink_cookie.get()?.get();
            if cur == dwcookie && cur != TF_INVALID_COOKIE {
                self.langbar_sink_cookie.get()?.set(TF_INVALID_COOKIE);
                self.tsf.get()?.borrow_mut().langbar_item_sink = None;
            }
            Ok(())
        })
    }
}

impl ITfLangBarItemSink_Impl for TextService_Impl {
    fn OnUpdate(&self, _dwflags: u32) -> Result<()> {
        Ok(())
    }
}
