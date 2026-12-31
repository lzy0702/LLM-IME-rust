/// Guards a COM method or DLL entrypoint returning `windows_core::Result<T>`
/// against Rust panics unwinding across the ABI boundary.
#[macro_export]
macro_rules! com_try {
    ($body:expr) => {{
        match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| $body)) {
            ::std::result::Result::Ok(res) => res,
            ::std::result::Result::Err(_) => {
                ::std::result::Result::Err(::windows_core::Error::from_hresult(
                    ::windows::Win32::Foundation::E_FAIL,
                ))
            }
        }
    }};
}

/// Guards a COM/DLL function returning raw `HRESULT` against Rust panics
/// unwinding across the ABI boundary.
#[macro_export]
macro_rules! com_try_hr {
    ($body:expr) => {{
        match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| $body)) {
            ::std::result::Result::Ok(hr) => hr,
            ::std::result::Result::Err(_) => ::windows::Win32::Foundation::E_FAIL,
        }
    }};
}

/// Guards a Win32 window procedure (`WndProc`) returning `LRESULT` against Rust
/// panics unwinding across the ABI boundary.
#[macro_export]
macro_rules! wndproc_try {
    ($fallback:expr, $body:expr) => {{
        match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| $body)) {
            ::std::result::Result::Ok(res) => res,
            ::std::result::Result::Err(_) => $fallback,
        }
    }};
}
