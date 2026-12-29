use crate::engine::models::PrivilegeInfo;

pub fn has_no_admin_flag() -> bool {
    std::env::args().any(|a| a.eq_ignore_ascii_case("--no-admin"))
}

pub fn has_minimized_flag() -> bool {
    std::env::args().any(|a| a.eq_ignore_ascii_case("--minimized"))
}

#[cfg(windows)]
pub fn is_process_elevated() -> bool {
    use std::mem::{size_of, zeroed};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation: TOKEN_ELEVATION = zeroed();
        let mut ret_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        let _ = CloseHandle(token);
        ok.is_ok() && elevation.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_process_elevated() -> bool {
    false
}

pub fn detect_privilege_info() -> PrivilegeInfo {
    let no_admin = has_no_admin_flag();
    let elevated = !no_admin && is_process_elevated();
    let mode_label = if no_admin {
        "Non-Admin Fallback (--no-admin)".to_string()
    } else if elevated {
        "Administrator (Full Hardware Diagnostics)".to_string()
    } else {
        "Standard User (Fallback Mode)".to_string()
    };

    PrivilegeInfo {
        is_elevated: elevated,
        no_admin_flag: no_admin,
        mode_label,
    }
}
