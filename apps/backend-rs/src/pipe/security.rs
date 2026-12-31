/// Effective privilege classification of a connected `LIM2` named-pipe client.
///
/// Control-plane operations (`PatchSettings`, `ResetSession`) require
/// [`ClientTrust::MediumOrHigher`]. Data-plane typing operations (`Hello`,
/// `GetSettings`, `Ping`, `QueryCandidates`, `CancelGeneration`, `Commit`) are
/// permitted for both trust levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientTrust {
    MediumOrHigher,
    LowOrAppContainer,
}

#[cfg(windows)]
mod win32 {
    use std::io;
    use std::mem::size_of;
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, FALSE, HANDLE, INVALID_HANDLE_VALUE, TRUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, IsValidSid,
        RevertToSelf, TokenIntegrityLevel, TokenIsAppContainer, TokenUser,
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE};
    use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
    };

    use super::ClientTrust;

    const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;

    /// Owned wrapper around a Win32 security descriptor allocated via `LocalAlloc`.
    pub struct OwnedSecurityDescriptor {
        raw: PSECURITY_DESCRIPTOR,
    }

    // The security descriptor buffer is immutable after creation and freed once via LocalFree.
    unsafe impl Send for OwnedSecurityDescriptor {}
    unsafe impl Sync for OwnedSecurityDescriptor {}

    impl OwnedSecurityDescriptor {
        pub fn as_ptr(&self) -> PSECURITY_DESCRIPTOR {
            self.raw
        }

        pub fn as_security_attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.raw,
                bInheritHandle: FALSE,
            }
        }
    }

    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                unsafe {
                    LocalFree(self.raw);
                }
                self.raw = ptr::null_mut();
            }
        }
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct RevertGuard;

    impl Drop for RevertGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RevertToSelf();
            }
        }
    }

    fn current_process_user_sid_string() -> io::Result<String> {
        let mut token_raw: HANDLE = ptr::null_mut();
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token_raw) };
        if opened == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle(token_raw);

        let mut needed: u32 = 0;
        unsafe {
            let _ = GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }

        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buf.as_mut_ptr().cast(),
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        let user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
        if user.User.Sid.is_null() || unsafe { IsValidSid(user.User.Sid) } == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid TokenUser SID",
            ));
        }

        let mut str_sid: *mut u16 = ptr::null_mut();
        let converted = unsafe { ConvertSidToStringSidW(user.User.Sid, &mut str_sid) };
        if converted == 0 || str_sid.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut len = 0usize;
        unsafe {
            while *str_sid.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(str_sid, len);
            let s = String::from_utf16_lossy(slice);
            LocalFree(str_sid.cast());
            Ok(s)
        }
    }

    /// Builds the `LIM2` named-pipe SDDL string:
    /// - Protected DACL with EXACTLY 3 ACEs:
    ///   1. Current process `TokenUser`: `GA`
    ///   2. Local System (`S-1-5-18` / `SY`): `GA`
    ///   3. All Application Packages (`S-1-15-2-1`): `FILE_GENERIC_READ | FILE_GENERIC_WRITE`
    /// - Zero `WD` (Everyone) ACE.
    /// - SACL `S:(ML;;NW;;;LW)` allowing Low-IL and AppContainer clients to connect.
    pub fn build_lim2_pipe_sddl() -> io::Result<String> {
        let user_sid = current_process_user_sid_string()?;
        let appcontainer_mask = FILE_GENERIC_READ | FILE_GENERIC_WRITE;
        Ok(format!(
            "D:P(A;;GA;;;{user_sid})(A;;GA;;;SY)(A;;0x{appcontainer_mask:x};;;S-1-15-2-1)S:(ML;;NW;;;LW)"
        ))
    }

    /// Converts [`build_lim2_pipe_sddl`] into an owned Win32 security descriptor.
    pub fn build_lim2_pipe_security_descriptor() -> io::Result<OwnedSecurityDescriptor> {
        let sddl = build_lim2_pipe_sddl()?;
        let mut wide: Vec<u16> = sddl.encode_utf16().collect();
        wide.push(0);

        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedSecurityDescriptor { raw: sd })
    }

    /// Determines a connected named-pipe client's trust level via impersonation.
    ///
    /// Always reverts impersonation via an RAII guard. Any Win32 error falls back
    /// conservatively to [`ClientTrust::LowOrAppContainer`].
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn determine_client_trust(pipe_handle: HANDLE) -> ClientTrust {
        if pipe_handle.is_null() || pipe_handle == INVALID_HANDLE_VALUE {
            return ClientTrust::LowOrAppContainer;
        }
        if unsafe { ImpersonateNamedPipeClient(pipe_handle) } == 0 {
            return ClientTrust::LowOrAppContainer;
        }
        let _revert = RevertGuard;

        let mut token_raw: HANDLE = ptr::null_mut();
        let opened = unsafe {
            OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &mut token_raw)
        };
        if opened == 0 {
            return ClientTrust::LowOrAppContainer;
        }
        let token = OwnedHandle(token_raw);

        // AppContainer tokens are always restricted regardless of reported IL.
        let mut is_app_container: u32 = 0;
        let mut needed: u32 = 0;
        let ac_ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenIsAppContainer,
                (&mut is_app_container as *mut u32).cast(),
                size_of::<u32>() as u32,
                &mut needed,
            )
        };
        if ac_ok == 0 || is_app_container != 0 {
            return ClientTrust::LowOrAppContainer;
        }

        // Query mandatory integrity label RID.
        let mut label_needed: u32 = 0;
        unsafe {
            let _ = GetTokenInformation(
                token.0,
                TokenIntegrityLevel,
                ptr::null_mut(),
                0,
                &mut label_needed,
            );
        }
        if label_needed == 0 {
            return ClientTrust::LowOrAppContainer;
        }
        let mut label_buf = vec![0u64; (label_needed as usize).div_ceil(8)];
        let il_ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenIntegrityLevel,
                label_buf.as_mut_ptr().cast(),
                label_needed,
                &mut label_needed,
            )
        };
        if il_ok == 0 {
            return ClientTrust::LowOrAppContainer;
        }

        let tml = unsafe { &*(label_buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()) };
        let sid = tml.Label.Sid;
        if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
            return ClientTrust::LowOrAppContainer;
        }
        let count_ptr = unsafe { GetSidSubAuthorityCount(sid) };
        if count_ptr.is_null() {
            return ClientTrust::LowOrAppContainer;
        }
        let count = unsafe { *count_ptr };
        if count == 0 {
            return ClientTrust::LowOrAppContainer;
        }
        let rid_ptr = unsafe { GetSidSubAuthority(sid, (count - 1) as u32) };
        if rid_ptr.is_null() {
            return ClientTrust::LowOrAppContainer;
        }
        let rid = unsafe { *rid_ptr };
        if rid >= SECURITY_MANDATORY_MEDIUM_RID {
            ClientTrust::MediumOrHigher
        } else {
            ClientTrust::LowOrAppContainer
        }
    }
}

#[cfg(windows)]
pub use win32::{
    build_lim2_pipe_sddl, build_lim2_pipe_security_descriptor, determine_client_trust,
    OwnedSecurityDescriptor,
};
