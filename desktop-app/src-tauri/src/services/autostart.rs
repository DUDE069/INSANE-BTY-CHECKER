use crate::engine::models::PrivilegeInfo;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TASK_NAME: &str = "BatteryHealthChecker_AutoStart";
const REG_VALUE_NAME: &str = "BatteryHealthChecker";

#[derive(Debug, Clone, serde::Serialize)]
pub struct AutoStartResult {
    pub enabled: bool,
    pub mechanism: String,
    pub message: String,
}

/// Configures elevation-safe Windows auto-start:
/// - Elevated mode: Task Scheduler `/RL HIGHEST` at logon (bypasses UAC startup block).
/// - `--no-admin` / standard mode: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_autostart(enabled: bool, privilege: &PrivilegeInfo) -> Result<AutoStartResult, String> {
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("Failed to locate executable path: {e}"))?;
    let exe_str = exe_path.to_string_lossy().to_string();

    if privilege.is_elevated && !privilege.no_admin_flag {
        // Ensure HKCU Run entry is cleaned up so it doesn't double-launch or get blocked by UAC
        let _ = set_hkcu_run(false, &exe_str);

        if enabled {
            let tr = format!("\"{exe_str}\" --minimized");
            let mut cmd = Command::new("schtasks");
            cmd.args([
                "/Create",
                "/TN",
                TASK_NAME,
                "/TR",
                &tr,
                "/SC",
                "ONLOGON",
                "/RL",
                "HIGHEST",
                "/F",
            ]);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);

            let out = cmd
                .output()
                .map_err(|e| format!("Failed to invoke schtasks: {e}"))?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(format!("Task Scheduler registration failed: {}", err.trim()));
            }
            Ok(AutoStartResult {
                enabled: true,
                mechanism: "Task Scheduler (RL HIGHEST)".to_string(),
                message: "Scheduled elevated auto-start at Windows logon.".to_string(),
            })
        } else {
            let mut cmd = Command::new("schtasks");
            cmd.args(["/Delete", "/TN", TASK_NAME, "/F"]);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            let _ = cmd.output();
            Ok(AutoStartResult {
                enabled: false,
                mechanism: "Task Scheduler (RL HIGHEST)".to_string(),
                message: "Removed Windows logon scheduled task.".to_string(),
            })
        }
    } else {
        set_hkcu_run(enabled, &exe_str)?;
        Ok(AutoStartResult {
            enabled,
            mechanism: "HKCU\\...\\Run Registry".to_string(),
            message: if enabled {
                "Configured user-level auto-start via HKCU Run registry key.".to_string()
            } else {
                "Removed user-level auto-start from HKCU Run registry key.".to_string()
            },
        })
    }
}

#[cfg(windows)]
fn set_hkcu_run(enabled: bool, exe_str: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_name: Vec<u16> = REG_VALUE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status.is_err() {
            return Err(format!("RegOpenKeyExW failed: {:?}", status));
        }

        let res = if enabled {
            let cmd_val = format!("\"{exe_str}\" --no-admin --minimized");
            let wide_val: Vec<u16> = cmd_val.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_slice = std::slice::from_raw_parts(
                wide_val.as_ptr() as *const u8,
                wide_val.len() * std::mem::size_of::<u16>(),
            );
            RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), 0, REG_SZ, Some(byte_slice))
        } else {
            let del = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            if del == ERROR_FILE_NOT_FOUND {
                windows::Win32::Foundation::ERROR_SUCCESS
            } else {
                del
            }
        };

        let _ = RegCloseKey(hkey);
        if res.is_err() {
            Err(format!("Registry update failed: {:?}", res))
        } else {
            Ok(())
        }
    }
}

#[cfg(not(windows))]
fn set_hkcu_run(_enabled: bool, _exe_str: &str) -> Result<(), String> {
    Ok(())
}
