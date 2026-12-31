use crate::com_try_hr;
use crate::dll_state::dll_instance;
use crate::tsf::guids::{
    format_guid_braced, tsf_categories, GUID_PROFILE, GUID_TEXT_SERVICE_CLSID, LANGID_ZH_CN,
    PROFILE_DISPLAY_NAME_RESOURCE_ID, PROFILE_ICON_INDEX, TEXT_SERVICE_DESCRIPTION,
};
use llm_ime_proto::utf8_to_wide_strict;
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
    E_INVALIDARG, S_OK,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegOpenKeyExW,
    RegSetValueExW, HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles, ITfCategoryMgr,
    ITfInputProcessorProfileMgr, ITfInputProcessorProfiles, ITfInputProcessorProfilesEx,
};
use windows_core::{HRESULT, Interface, PCWSTR};

struct ComApartment {
    initialized: bool,
    hr: HRESULT,
}

impl ComApartment {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        // RPC_E_CHANGED_MODE (0x80010106) means the thread is already initialized in another mode.
        const RPC_E_CHANGED_MODE: HRESULT = HRESULT(0x80010106_u32 as i32);
        if hr == RPC_E_CHANGED_MODE {
            return Self {
                initialized: false,
                hr: S_OK,
            };
        }
        Self {
            initialized: hr.is_ok(),
            hr,
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

fn to_wide_z(s: &str) -> Vec<u16> {
    let mut wide = utf8_to_wide_strict(s);
    wide.push(0);
    wide
}

fn hresult_from_win32(code: u32) -> HRESULT {
    if code == 0 {
        S_OK
    } else {
        HRESULT(((code & 0x0000_FFFF) | (7 << 16) | 0x8000_0000) as i32)
    }
}

fn set_registry_string(key: HKEY, name: Option<&str>, value: &str) -> HRESULT {
    let name_wide = name.map(to_wide_z);
    let name_pcwstr = name_wide
        .as_ref()
        .map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    let value_wide = to_wide_z(value);
    let byte_len = value_wide.len() * std::mem::size_of::<u16>();
    let bytes = unsafe { std::slice::from_raw_parts(value_wide.as_ptr().cast::<u8>(), byte_len) };
    let status = unsafe { RegSetValueExW(key, name_pcwstr, None, REG_SZ, Some(bytes)) };
    hresult_from_win32(status.0)
}

pub fn com_clsid_path() -> String {
    format!("CLSID\\{}", format_guid_braced(&GUID_TEXT_SERVICE_CLSID))
}

fn get_module_path() -> Result<Vec<u16>, HRESULT> {
    let mut buf = vec![0u16; 32768];
    let len = unsafe { GetModuleFileNameW(Some(dll_instance()), &mut buf) };
    if len == 0 {
        let err = unsafe { windows::Win32::Foundation::GetLastError() };
        return Err(hresult_from_win32(err.0));
    }
    if (len as usize) >= buf.len() {
        return Err(hresult_from_win32(ERROR_INSUFFICIENT_BUFFER.0));
    }
    buf.truncate(len as usize);
    Ok(buf)
}

fn get_module_path_utf8() -> Result<String, HRESULT> {
    let wide = get_module_path()?;
    llm_ime_proto::wide_to_utf8_strict(&wide).map_err(|_| HRESULT(0x8007_0459_u32 as i32))
}

pub fn write_com_registration(classes_root: HKEY, clsid_path: &str, module_path: &str) -> HRESULT {
    if classes_root.is_invalid() || clsid_path.is_empty() || module_path.is_empty() {
        return E_INVALIDARG;
    }

    let clsid_wide = to_wide_z(clsid_path);
    let mut clsid_key = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            classes_root,
            PCWSTR(clsid_wide.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut clsid_key,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return hresult_from_win32(status.0);
    }

    let mut hr = set_registry_string(clsid_key, None, "LLM IME Text Service");
    let mut server_key = HKEY::default();
    if hr.is_ok() {
        let server_path = format!("{clsid_path}\\InprocServer32");
        let server_wide = to_wide_z(&server_path);
        let st = unsafe {
            RegCreateKeyExW(
                classes_root,
                PCWSTR(server_wide.as_ptr()),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut server_key,
                None,
            )
        };
        hr = hresult_from_win32(st.0);
    }
    if hr.is_ok() {
        hr = set_registry_string(server_key, None, module_path);
    }
    if hr.is_ok() {
        hr = set_registry_string(server_key, Some("ThreadingModel"), "Apartment");
    }

    if !server_key.is_invalid() {
        let _ = unsafe { RegCloseKey(server_key) };
    }
    let _ = unsafe { RegCloseKey(clsid_key) };
    hr
}

pub fn remove_com_registration(classes_root: HKEY, clsid_path: &str) -> HRESULT {
    if classes_root.is_invalid() || clsid_path.is_empty() {
        return E_INVALIDARG;
    }
    let clsid_wide = to_wide_z(clsid_path);
    let status = unsafe { RegDeleteTreeW(classes_root, PCWSTR(clsid_wide.as_ptr())) };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return S_OK;
    }
    hresult_from_win32(status.0)
}

fn remove_legacy_tsf_root_enable() -> HRESULT {
    let clsid = format_guid_braced(&GUID_TEXT_SERVICE_CLSID);
    let path = to_wide_z(&format!("SOFTWARE\\Microsoft\\CTF\\TIP\\{clsid}"));
    let value = to_wide_z("Enable");
    let status = unsafe {
        RegDeleteKeyValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path.as_ptr()),
            PCWSTR(value.as_ptr()),
        )
    };
    if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
        return S_OK;
    }
    hresult_from_win32(status.0)
}

fn register_com_server() -> HRESULT {
    let module_path = match get_module_path_utf8() {
        Ok(p) => p,
        Err(hr) => return hr,
    };
    let clsid_path = com_clsid_path();
    let hr = write_com_registration(HKEY_CLASSES_ROOT, &clsid_path, &module_path);
    if hr.is_ok() {
        return hr;
    }

    // Unelevated regsvr32 fallback: HKCU\Software\Classes wins the merged HKCR view for this user.
    let user_classes_path = format!("Software\\Classes\\{clsid_path}");
    let fallback = write_com_registration(HKEY_CURRENT_USER, &user_classes_path, &module_path);
    if fallback.is_ok() {
        S_OK
    } else {
        hr
    }
}

fn unregister_com_server() -> HRESULT {
    let clsid_path = com_clsid_path();
    let user_path = format!("Software\\Classes\\{clsid_path}");
    let user_path_wide = to_wide_z(&user_path);

    let mut user_key = HKEY::default();
    let user_existed = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(user_path_wide.as_ptr()),
            None,
            KEY_READ,
            &mut user_key,
        )
    } == ERROR_SUCCESS;
    if !user_key.is_invalid() {
        let _ = unsafe { RegCloseKey(user_key) };
    }

    let user_hr = remove_com_registration(HKEY_CURRENT_USER, &user_path);
    let classes_hr = remove_com_registration(HKEY_CLASSES_ROOT, &clsid_path);
    if user_existed && user_hr.is_ok() {
        return S_OK;
    }
    if classes_hr.is_err() {
        return classes_hr;
    }
    user_hr
}

fn register_tsf() -> HRESULT {
    let category_mgr: ITfCategoryMgr = match unsafe {
        CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)
    } {
        Ok(m) => m,
        Err(e) => return e.code(),
    };

    for category in tsf_categories() {
        if let Err(e) = unsafe {
            category_mgr.RegisterCategory(
                &GUID_TEXT_SERVICE_CLSID,
                &category,
                &GUID_TEXT_SERVICE_CLSID,
            )
        } {
            return e.code();
        }
    }

    let module_path = match get_module_path() {
        Ok(p) => p,
        Err(hr) => return hr,
    };
    let desc = utf8_to_wide_strict(TEXT_SERVICE_DESCRIPTION);

    let profile_mgr: ITfInputProcessorProfileMgr = match unsafe {
        CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
    } {
        Ok(m) => m,
        Err(e) => return e.code(),
    };

    if let Err(e) = unsafe {
        profile_mgr.RegisterProfile(
            &GUID_TEXT_SERVICE_CLSID,
            LANGID_ZH_CN,
            &GUID_PROFILE,
            &desc,
            &module_path,
            PROFILE_ICON_INDEX,
            HKL::default(),
            0,
            false,
            0,
        )
    } {
        return e.code();
    }

    if let Ok(legacy_profiles) = profile_mgr.cast::<ITfInputProcessorProfiles>() {
        let _ = unsafe {
            legacy_profiles.AddLanguageProfile(
                &GUID_TEXT_SERVICE_CLSID,
                LANGID_ZH_CN,
                &GUID_PROFILE,
                &desc,
                &module_path,
                PROFILE_ICON_INDEX,
            )
        };
    }

    if let Ok(profiles_ex) = profile_mgr.cast::<ITfInputProcessorProfilesEx>() {
        let _ = unsafe {
            profiles_ex.SetLanguageProfileDisplayName(
                &GUID_TEXT_SERVICE_CLSID,
                LANGID_ZH_CN,
                &GUID_PROFILE,
                &module_path,
                PROFILE_DISPLAY_NAME_RESOURCE_ID,
            )
        };
    }

    let _ = remove_legacy_tsf_root_enable();
    S_OK
}

fn unregister_tsf() -> HRESULT {
    let mut result = S_OK;

    match unsafe {
        CoCreateInstance::<_, ITfInputProcessorProfileMgr>(
            &CLSID_TF_InputProcessorProfiles,
            None,
            CLSCTX_INPROC_SERVER,
        )
    } {
        Ok(profile_mgr) => {
            if let Err(e) = unsafe {
                profile_mgr.UnregisterProfile(
                    &GUID_TEXT_SERVICE_CLSID,
                    LANGID_ZH_CN,
                    &GUID_PROFILE,
                    0,
                )
            } {
                result = e.code();
            }
            if let Ok(legacy_profiles) = profile_mgr.cast::<ITfInputProcessorProfiles>()
                && let Err(e) = unsafe { legacy_profiles.Unregister(&GUID_TEXT_SERVICE_CLSID) }
                && result.is_ok()
            {
                result = e.code();
            }
        }
        Err(e) => {
            result = e.code();
        }
    }

    let cleanup_hr = remove_legacy_tsf_root_enable();
    if cleanup_hr.is_err() && result.is_ok() {
        result = cleanup_hr;
    }

    let category_mgr: ITfCategoryMgr = match unsafe {
        CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)
    } {
        Ok(m) => m,
        Err(e) => {
            if result.is_ok() {
                result = e.code();
            }
            return result;
        }
    };

    for category in tsf_categories() {
        if let Err(e) = unsafe {
            category_mgr.UnregisterCategory(
                &GUID_TEXT_SERVICE_CLSID,
                &category,
                &GUID_TEXT_SERVICE_CLSID,
            )
        } && result.is_ok()
        {
            result = e.code();
        }
    }

    result
}

pub fn dll_register_server() -> HRESULT {
    com_try_hr!({
        let apartment = ComApartment::new();
        if apartment.hr.is_err() {
            return apartment.hr;
        }

        let mut hr = register_com_server();
        if hr.is_ok() {
            hr = register_tsf();
        }
        if hr.is_err() {
            let _ = unregister_tsf();
            let _ = unregister_com_server();
        }
        hr
    })
}

pub fn dll_unregister_server() -> HRESULT {
    com_try_hr!({
        let apartment = ComApartment::new();
        if apartment.hr.is_err() {
            return apartment.hr;
        }
        let tsf_hr = unregister_tsf();
        let com_hr = unregister_com_server();
        if tsf_hr.is_err() {
            tsf_hr
        } else {
            com_hr
        }
    })
}
