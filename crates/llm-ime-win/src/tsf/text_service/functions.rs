use llm_ime_fe_core::{
    build_language_bar_text, build_language_bar_tooltip, CandidateLayoutMode, MenuCommand,
};
use llm_ime_proto::{CharsetMode, PunctStyle};
use windows::Win32::Foundation::{
    E_INVALIDARG, E_NOINTERFACE, E_POINTER, HWND, POINT, RECT,
};
use windows::Win32::System::Ole::CONNECT_E_ADVISELIMIT;
use windows::Win32::UI::TextServices::{
    GUID_LBI_INPUTMODE, IEnumTfDisplayAttributeInfo, ITfDisplayAttributeInfo,
    ITfDisplayAttributeProvider_Impl, ITfFnConfigure, ITfFnConfigure_Impl,
    ITfFnGetPreferredTouchKeyboardLayout, ITfFnGetPreferredTouchKeyboardLayout_Impl,
    ITfFunctionProvider_Impl, ITfFunction_Impl, ITfLangBarItemButton_Impl, ITfLangBarItemSink,
    ITfLangBarItemSink_Impl, ITfLangBarItem_Impl, ITfMenu, ITfSource_Impl, TF_LANGBARITEMINFO,
    TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_BTN_MENU, TfLBIClick, TKBLayoutType, TKBLT_OPTIMIZED,
};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows_core::{BOOL, BSTR, Error, GUID, IUnknown, IUnknownImpl, Interface, Result};

use crate::com_try;
use crate::tsf::display_attribute::{create_display_attribute_enum, create_display_attribute_info};
use crate::tsf::guids::{
    GUID_FUNCTION_PROVIDER, GUID_TEXT_SERVICE_CLSID, LANGID_ZH_CN, TEXT_SERVICE_DESCRIPTION,
};
use crate::tsf::text_service::{TextService_Impl, TF_INVALID_COOKIE};
use crate::ui::language_bar::{
    create_mode_hicon, menu_command_from_id, populate_language_bar_menu, LANGBAR_SOURCE_COOKIE,
};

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
                guidItem: GUID_LBI_INPUTMODE,
                dwStyle: TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_BTN_MENU,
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
    fn OnClick(&self, click: TfLBIClick, _pt: &POINT, _prcarea: *const RECT) -> Result<()> {
        com_try!({
            if click == windows::Win32::UI::TextServices::TF_LBI_CLK_LEFT {
                self.toggle_ascii_mode();
            }
            Ok(())
        })
    }

    fn InitMenu(&self, pmenu: windows_core::InRef<'_, ITfMenu>) -> Result<()> {
        com_try!({
            let Some(menu) = pmenu.as_ref() else {
                return Err(Error::from_hresult(E_INVALIDARG));
            };
            let (state, settings, layout_mode) = {
                let ui = self.ui.get()?.borrow();
                let mode = if ui.langbar_state.vertical {
                    CandidateLayoutMode::Vertical
                } else {
                    CandidateLayoutMode::Horizontal
                };
                (ui.langbar_state, ui.settings.clone(), mode)
            };
            populate_language_bar_menu(menu, &state, &settings, layout_mode)
        })
    }

    fn OnMenuSelect(&self, wid: u32) -> Result<()> {
        com_try!({
            let Some(cmd) = menu_command_from_id(wid) else {
                return Ok(());
            };
            match cmd {
                MenuCommand::ToggleMode => {
                    self.toggle_ascii_mode();
                }
                MenuCommand::PunctFull => {
                    {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.punct_style = PunctStyle::Full;
                        ui.settings.punct_style = PunctStyle::Full;
                    }
                    self.notify_langbar_sink();
                }
                MenuCommand::PunctHalf => {
                    {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.punct_style = PunctStyle::Half;
                        ui.settings.punct_style = PunctStyle::Half;
                    }
                    self.notify_langbar_sink();
                }
                MenuCommand::PunctAuto => {
                    {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.punct_style = PunctStyle::Auto;
                        ui.settings.punct_style = PunctStyle::Auto;
                    }
                    self.notify_langbar_sink();
                }
                MenuCommand::CharsetOff => {
                    {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.charset = CharsetMode::Off;
                        ui.settings.charset = CharsetMode::Off;
                    }
                    self.notify_langbar_sink();
                }
                MenuCommand::CharsetSimplified => {
                    {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.charset = CharsetMode::Simplified;
                        ui.settings.charset = CharsetMode::Simplified;
                    }
                    self.notify_langbar_sink();
                }
                MenuCommand::CharsetTraditional => {
                    {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.charset = CharsetMode::Traditional;
                        ui.settings.charset = CharsetMode::Traditional;
                    }
                    self.notify_langbar_sink();
                }
                MenuCommand::ToggleLayout => {
                    {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.vertical = !ui.langbar_state.vertical;
                    }
                    self.notify_langbar_sink();
                }
                MenuCommand::StartBackend | MenuCommand::OpenSettings => {
                    // Handled by Task 13 backend launcher / admin page integration.
                }
            }
            Ok(())
        })
    }

    fn GetIcon(&self) -> Result<HICON> {
        com_try!({
            let ascii_mode = self.ui.get()?.borrow().langbar_state.ascii_mode;
            create_mode_hicon(ascii_mode, 96)
        })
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
            if self.langbar_sink_cookie.get()?.get() != TF_INVALID_COOKIE {
                return Err(Error::from_hresult(CONNECT_E_ADVISELIMIT));
            }
            let sink: ITfLangBarItemSink = unk.cast()?;
            self.tsf.get()?.borrow_mut().langbar_item_sink = Some(sink);
            self.langbar_sink_cookie.get()?.set(LANGBAR_SOURCE_COOKIE);
            Ok(LANGBAR_SOURCE_COOKIE)
        })
    }

    fn UnadviseSink(&self, dwcookie: u32) -> Result<()> {
        com_try!({
            let cur = self.langbar_sink_cookie.get()?.get();
            if cur == dwcookie && dwcookie == LANGBAR_SOURCE_COOKIE {
                self.langbar_sink_cookie.get()?.set(TF_INVALID_COOKIE);
                self.tsf.get()?.borrow_mut().langbar_item_sink = None;
                Ok(())
            } else {
                Err(Error::from_hresult(E_INVALIDARG))
            }
        })
    }
}

impl ITfLangBarItemSink_Impl for TextService_Impl {
    fn OnUpdate(&self, _dwflags: u32) -> Result<()> {
        Ok(())
    }
}
