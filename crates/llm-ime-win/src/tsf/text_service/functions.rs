use llm_ime_fe_core::{
    BackendUiState, CandidateLayoutMode, MenuCommand, build_language_bar_menu,
    build_language_bar_text, build_language_bar_tooltip,
};
use llm_ime_proto::{CharsetMode, FrontendSettingsPatch, PunctStyle};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_POINTER, HWND, POINT, RECT};
use windows::Win32::System::Ole::CONNECT_E_ADVISELIMIT;
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::TextServices::{
    GUID_LBI_INPUTMODE, IEnumTfDisplayAttributeInfo, ITfDisplayAttributeInfo,
    ITfDisplayAttributeProvider_Impl, ITfFnConfigure, ITfFnConfigure_Impl,
    ITfFnGetPreferredTouchKeyboardLayout, ITfFnGetPreferredTouchKeyboardLayout_Impl, ITfFunction,
    ITfFunctionProvider_Impl, ITfFunction_Impl, ITfLangBarItemButton_Impl, ITfLangBarItemSink,
    ITfLangBarItemSink_Impl, ITfLangBarItem_Impl, ITfMenu, ITfSource_Impl, TF_LANGBARITEMINFO,
    TF_LBI_CLK_LEFT, TF_LBI_CLK_RIGHT, TF_LBI_STATUS_HIDDEN, TF_LBI_STYLE_BTN_BUTTON,
    TF_LBI_STYLE_BTN_MENU, TKBLT_OPTIMIZED, TKBLayoutType, TfLBIClick,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetForegroundWindow, HICON, HMENU, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, TPM_HORPOSANIMATION, TPM_NONOTIFY, TPM_RETURNCMD, TrackPopupMenuEx,
};
use windows_core::{
    BOOL, BSTR, Error, GUID, HSTRING, IUnknown, IUnknownImpl, Interface, PCWSTR, Result,
};

use crate::com_try;
use crate::system::backend_launcher::{launch_backend_process, open_admin_page};
use crate::tsf::display_attribute::{create_display_attribute_enum, create_display_attribute_info};
use crate::tsf::guids::{
    GUID_FUNCTION_PROVIDER, GUID_PROFILE, GUID_TEXT_SERVICE_CLSID, LANGID_ZH_CN,
    TEXT_SERVICE_DESCRIPTION,
};
use crate::tsf::text_service::{TF_INVALID_COOKIE, TextService_Impl};
use crate::ui::language_bar::{
    LANGBAR_SOURCE_COOKIE, create_mode_hicon, menu_command_from_id, populate_language_bar_menu,
};

struct PopupMenuGuard(HMENU);

impl Drop for PopupMenuGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }
}

impl TextService_Impl {
    fn apply_menu_punct(&self, style: PunctStyle) -> Result<()> {
        self.input.get()?.borrow_mut().set_punct_style(style);
        {
            let mut ui = self.ui.get()?.borrow_mut();
            ui.langbar_state.punct_style = style;
            ui.settings.punct_style = style;
        }
        {
            let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = guard.as_ref() {
                w.patch_settings(FrontendSettingsPatch {
                    punct_style: Some(style),
                    ..Default::default()
                });
            }
        }
        self.notify_langbar_sink();
        Ok(())
    }

    fn apply_menu_charset(&self, charset: CharsetMode) -> Result<()> {
        {
            let mut ui = self.ui.get()?.borrow_mut();
            ui.langbar_state.charset = charset;
            ui.settings.charset = charset;
        }
        {
            let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = guard.as_ref() {
                w.patch_settings(FrontendSettingsPatch {
                    charset: Some(charset),
                    ..Default::default()
                });
            }
        }
        self.notify_langbar_sink();
        Ok(())
    }

    fn show_popup_menu(&self, pt: POINT) -> Result<()> {
        let (state, settings, layout_mode) = {
            let ui = self.ui.get()?.borrow();
            let mode = if ui.langbar_state.vertical {
                CandidateLayoutMode::Vertical
            } else {
                CandidateLayoutMode::Horizontal
            };
            (ui.langbar_state, ui.settings.clone(), mode)
        };

        let entries = build_language_bar_menu(&state, &settings, layout_mode);
        let hmenu = unsafe { CreatePopupMenu() }?;
        let menu_guard = PopupMenuGuard(hmenu);

        for entry in entries {
            if entry.separator {
                unsafe { AppendMenuW(menu_guard.0, MF_SEPARATOR, 0, PCWSTR::null()) }?;
                continue;
            }
            let Some(cmd) = entry.command else {
                continue;
            };
            let mut flags = MF_STRING;
            if entry.checked {
                flags |= MF_CHECKED;
            }
            let wide = HSTRING::from(entry.text);
            unsafe { AppendMenuW(menu_guard.0, flags, cmd.id() as usize, &wide) }?;
        }

        let mut owner = unsafe { GetFocus() };
        if owner.is_invalid() {
            owner = unsafe { GetForegroundWindow() };
        }
        if owner.is_invalid() {
            owner = self
                .tsf
                .get()
                .ok()
                .and_then(|c| c.borrow().msg_hwnd)
                .unwrap_or_default();
        }
        if owner.is_invalid() {
            return Ok(());
        }

        let flags = (TPM_NONOTIFY | TPM_RETURNCMD | TPM_HORPOSANIMATION).0;
        let selected = unsafe { TrackPopupMenuEx(menu_guard.0, flags, pt.x, pt.y, owner, None) };
        drop(menu_guard);

        if selected.0 != 0 {
            self.OnMenuSelect(selected.0 as u32)?;
        }
        Ok(())
    }
}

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
        com_try!(Ok(GUID_FUNCTION_PROVIDER))
    }

    fn GetDescription(&self) -> Result<BSTR> {
        com_try!({
            let wide = llm_ime_proto::utf8_to_wide_strict(TEXT_SERVICE_DESCRIPTION);
            Ok(BSTR::from_wide(&wide))
        })
    }

    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn GetFunction(&self, rguid: *const GUID, riid: *const GUID) -> Result<IUnknown> {
        com_try!({
            if rguid.is_null() || riid.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            let group = unsafe { *rguid };
            // Accept both GUID_FUNCTION_PROVIDER and GUID_NULL (used by Win11 Settings -> IME Options).
            if group != GUID_FUNCTION_PROVIDER && group != GUID::zeroed() {
                return Err(Error::from_hresult(E_NOINTERFACE));
            }
            let target = unsafe { *riid };
            if target == ITfFnConfigure::IID || target == ITfFunction::IID {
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
        com_try!({
            let wide = llm_ime_proto::utf8_to_wide_strict(TEXT_SERVICE_DESCRIPTION);
            Ok(BSTR::from_wide(&wide))
        })
    }
}

impl ITfFnConfigure_Impl for TextService_Impl {
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    fn Show(&self, _hwndparent: HWND, langid: u16, rguidprofile: *const GUID) -> Result<()> {
        com_try!({
            if rguidprofile.is_null() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            if langid != LANGID_ZH_CN || unsafe { *rguidprofile } != GUID_PROFILE {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            let hr = open_admin_page();
            if hr.is_err() {
                Err(Error::from_hresult(hr))
            } else {
                Ok(())
            }
        })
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
                ulSort: 1,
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
        com_try!(Ok(self.langbar_status.get()?.get()))
    }

    fn Show(&self, fshow: BOOL) -> Result<()> {
        com_try!({
            let cell = self.langbar_status.get()?;
            let mut status = cell.get();
            if fshow.as_bool() {
                status &= !TF_LBI_STATUS_HIDDEN;
            } else {
                status |= TF_LBI_STATUS_HIDDEN;
            }
            cell.set(status);
            self.notify_langbar_sink();
            Ok(())
        })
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
    fn OnClick(&self, click: TfLBIClick, pt: &POINT, _prcarea: *const RECT) -> Result<()> {
        com_try!({
            if click == TF_LBI_CLK_LEFT {
                self.toggle_ascii_mode();
            } else if click == TF_LBI_CLK_RIGHT {
                self.show_popup_menu(*pt)?;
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
                    self.apply_menu_punct(PunctStyle::Full)?;
                }
                MenuCommand::PunctHalf => {
                    self.apply_menu_punct(PunctStyle::Half)?;
                }
                MenuCommand::PunctAuto => {
                    self.apply_menu_punct(PunctStyle::Auto)?;
                }
                MenuCommand::CharsetOff => {
                    self.apply_menu_charset(CharsetMode::Off)?;
                }
                MenuCommand::CharsetSimplified => {
                    self.apply_menu_charset(CharsetMode::Simplified)?;
                }
                MenuCommand::CharsetTraditional => {
                    self.apply_menu_charset(CharsetMode::Traditional)?;
                }
                MenuCommand::ToggleLayout => {
                    let mode = {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.vertical = !ui.langbar_state.vertical;
                        if ui.langbar_state.vertical {
                            CandidateLayoutMode::Vertical
                        } else {
                            CandidateLayoutMode::Horizontal
                        }
                    };
                    if let Ok(cw) = self.candidate_window.get() {
                        cw.set_layout_mode(mode);
                    }
                    self.update_candidate_ui(false);
                    self.notify_langbar_sink();
                }
                MenuCommand::StartBackend => {
                    {
                        let mut ui = self.ui.get()?.borrow_mut();
                        ui.langbar_state.backend = BackendUiState::Starting;
                    }
                    let _ = launch_backend_process();
                    {
                        let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(w) = guard.as_ref() {
                            w.warmup();
                        }
                    }
                    self.notify_langbar_sink();
                }
                MenuCommand::OpenSettings => {
                    let hr = open_admin_page();
                    if hr.is_err() {
                        return Err(Error::from_hresult(hr));
                    }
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
                // Drop `RefMut` borrow BEFORE releasing the COM `ITfLangBarItemSink` reference.
                let old_sink = { self.tsf.get()?.borrow_mut().langbar_item_sink.take() };
                drop(old_sink);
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
