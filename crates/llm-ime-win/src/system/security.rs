use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, EXPLICIT_ACCESS_W,
    GetNamedSecurityInfoW, NO_MULTIPLE_TRUSTEE, SDDL_REVISION_1, SE_FILE_OBJECT, SET_ACCESS,
    SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP,
    TRUSTEE_W,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PSECURITY_DESCRIPTOR, PSID,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};
use windows::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows::core::{HSTRING, Result, w};

/// Grants `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) inherited Read + Execute
/// (`(OI)(CI)(RX)`) access on `frontend_dir` ONLY so AppContainer hosts
/// (Notepad, Edge, Settings, UWP) can load `LlmIme.dll` from a `CurrentUser`
/// install under `%LOCALAPPDATA%`.
///
/// Never call this on the user data directory (`%LOCALAPPDATA%\llm-ime`).
pub fn grant_appcontainer_frontend_rx_acl(frontend_dir: &Path) -> Result<()> {
    let dir_wide = HSTRING::from(frontend_dir.as_os_str());

    // Resolve S-1-15-2-1 (ALL APPLICATION PACKAGES) SID via SDDL parser.
    let mut sid_sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:(A;OICI;GRGX;;;AC)"),
            SDDL_REVISION_1,
            &mut sid_sd,
            None,
        )?;
    }
    let _sid_sd_guard = LocalFreeGuard(sid_sd.0);

    // Fetch existing DACL on frontend_dir.
    let mut existing_dacl: *mut ACL = std::ptr::null_mut();
    let mut existing_sd = PSECURITY_DESCRIPTOR::default();
    let get_status = unsafe {
        GetNamedSecurityInfoW(
            &dir_wide,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut existing_dacl),
            None,
            &mut existing_sd,
        )
    };
    if get_status != ERROR_SUCCESS {
        return Err(windows::core::Error::from(get_status.to_hresult()));
    }
    let _existing_sd_guard = LocalFreeGuard(existing_sd.0);

    // Extract the S-1-15-2-1 SID from the parsed temporary SDDL DACL.
    let mut temp_present = false.into();
    let mut temp_dacl: *mut ACL = std::ptr::null_mut();
    let mut temp_defaulted = false.into();
    unsafe {
        GetSecurityDescriptorDacl(
            sid_sd,
            &mut temp_present,
            &mut temp_dacl,
            &mut temp_defaulted,
        )?;
    }
    let app_pkg_sid = extract_first_ace_sid(temp_dacl)
        .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;

    let access = EXPLICIT_ACCESS_W {
        grfAccessPermissions: (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).0,
        grfAccessMode: SET_ACCESS,
        grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: windows::core::PWSTR(app_pkg_sid.0.cast()),
        },
    };

    let mut new_dacl: *mut ACL = std::ptr::null_mut();
    let acl_status = unsafe {
        SetEntriesInAclW(
            Some(&[access]),
            if existing_dacl.is_null() {
                None
            } else {
                Some(existing_dacl)
            },
            &mut new_dacl,
        )
    };
    if acl_status != ERROR_SUCCESS {
        return Err(windows::core::Error::from(acl_status.to_hresult()));
    }
    let _new_dacl_guard = LocalFreeGuard(new_dacl.cast());

    let set_status = unsafe {
        SetNamedSecurityInfoW(
            &dir_wide,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(new_dacl),
            None,
        )
    };
    if set_status != ERROR_SUCCESS {
        return Err(windows::core::Error::from(set_status.to_hresult()));
    }

    Ok(())
}

struct LocalFreeGuard(*mut c_void);

impl Drop for LocalFreeGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0)));
            }
        }
    }
}

/// Returns the SID pointer from the first ACCESS_ALLOWED_ACE in `dacl`.
fn extract_first_ace_sid(dacl: *mut ACL) -> Option<PSID> {
    if dacl.is_null() {
        return None;
    }
    unsafe {
        let mut ace_ptr: *mut c_void = std::ptr::null_mut();
        if windows::Win32::Security::GetAce(dacl, 0, &mut ace_ptr).is_err() || ace_ptr.is_null() {
            return None;
        }
        // ACCESS_ALLOWED_ACE layout: ACE_HEADER (4 bytes) + ACCESS_MASK (4 bytes) + SidStart (offset 8)
        let sid_start = ace_ptr.cast::<u8>().add(8).cast::<c_void>();
        Some(PSID(sid_start))
    }
}

/// Test-only compatibility seam for legacy pipe SDDL backup/grant/restore.
///
/// Strictly gated by `#[cfg(test)]` and never exported in production builds.
#[cfg(test)]
pub mod legacy_test_sddl {
    use super::*;
    use windows::Win32::Foundation::{E_INVALIDARG, HANDLE, S_OK};
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SE_KERNEL_OBJECT,
        SetSecurityInfo,
    };
    use windows::Win32::Security::{
        GetSecurityDescriptorSacl, LABEL_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION,
        SACL_SECURITY_INFORMATION,
    };
    use windows::core::{HRESULT, PWSTR};

    pub const LOW_PRIVILEGE_PIPE_SDDL: &str = "D:(A;;GA;;;WD)S:(ML;;NW;;;LW)";

    fn query_pipe_sddl(pipe: HANDLE, information: OBJECT_SECURITY_INFORMATION) -> String {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let status = unsafe {
            GetSecurityInfo(
                pipe,
                SE_KERNEL_OBJECT,
                information,
                None,
                None,
                None,
                None,
                Some(&mut sd),
            )
        };
        if status != ERROR_SUCCESS {
            return String::new();
        }
        let _sd_guard = LocalFreeGuard(sd.0);

        let mut text = PWSTR::null();
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                information,
                &mut text,
                None,
            )
        };
        if ok.is_err() || text.is_null() {
            return String::new();
        }
        let _text_guard = LocalFreeGuard(text.0.cast());
        unsafe { text.to_string().unwrap_or_default() }
    }

    pub fn get_pipe_security_sddl(pipe: HANDLE) -> String {
        if pipe.is_invalid() {
            return String::new();
        }
        let info =
            DACL_SECURITY_INFORMATION | SACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
        let result = query_pipe_sddl(pipe, info);
        if !result.is_empty() {
            result
        } else {
            query_pipe_sddl(pipe, DACL_SECURITY_INFORMATION)
        }
    }

    pub fn set_pipe_security_sddl(pipe: HANDLE, sddl: &str) -> HRESULT {
        if pipe.is_invalid() || sddl.is_empty() {
            return E_INVALIDARG;
        }
        let mut sd = PSECURITY_DESCRIPTOR::default();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .is_err()
        {
            return unsafe { windows::Win32::Foundation::GetLastError().to_hresult() };
        }
        let _sd_guard = LocalFreeGuard(sd.0);

        let mut dacl_present = false.into();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut dacl_defaulted = false.into();
        let _ = unsafe {
            GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted)
        };

        let mut sacl_present = false.into();
        let mut sacl: *mut ACL = std::ptr::null_mut();
        let mut sacl_defaulted = false.into();
        let _ = unsafe {
            GetSecurityDescriptorSacl(sd, &mut sacl_present, &mut sacl, &mut sacl_defaulted)
        };

        let mut information = DACL_SECURITY_INFORMATION;
        if sddl.contains("S:(") {
            information |= SACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
        }

        let status = unsafe {
            SetSecurityInfo(
                pipe,
                SE_KERNEL_OBJECT,
                information,
                None,
                None,
                if dacl.is_null() { None } else { Some(dacl) },
                if sacl.is_null() { None } else { Some(sacl) },
            )
        };
        if status == ERROR_SUCCESS {
            S_OK
        } else {
            status.to_hresult()
        }
    }

    pub fn grant_low_privilege_pipe_access(pipe: HANDLE) -> HRESULT {
        set_pipe_security_sddl(pipe, LOW_PRIVILEGE_PIPE_SDDL)
    }

    #[test]
    fn legacy_test_sddl_round_trips_on_temp_pipe() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        use windows::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
        };

        let pipe_name = format!(r"\\.\pipe\llm_ime_acl_test_{}", std::process::id());
        let pipe = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(&pipe_name),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        assert!(!pipe.is_invalid(), "CreateNamedPipeW failed");

        let backup = get_pipe_security_sddl(pipe);
        assert!(!backup.is_empty());
        assert_eq!(grant_low_privilege_pipe_access(pipe), S_OK);
        let updated = get_pipe_security_sddl(pipe);
        assert!(updated.contains("WD") || updated.contains("ML"));
        assert_eq!(set_pipe_security_sddl(pipe, &backup), S_OK);

        unsafe {
            let _ = CloseHandle(pipe);
        }
    }
}
