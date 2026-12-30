//! Native "Launch at Login" integration with zero external crates:
//! - macOS 13+: `SMAppService.mainApp` (`ServiceManagement.framework`)
//! - Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`

use std::path::Path;

use anyhow::Result;

/// Whether native Launch at Login is available in the current launch context.
/// On macOS, `SMAppService.mainApp` requires running from a `.app` bundle.
#[must_use]
pub fn is_supported() -> bool {
    platform::is_supported()
}

/// Whether Launch at Login is currently enabled in the OS.
#[must_use]
pub fn is_enabled() -> bool {
    platform::is_enabled()
}

/// Enable or disable Launch at Login in the OS.
pub fn set_enabled(enable: bool) -> Result<()> {
    platform::set_enabled(enable)
}

/// Returns `true` if `exe` looks like `<Anything>.app/Contents/MacOS/<bin>`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn is_app_bundle_executable(exe: &Path) -> bool {
    let Some(macos_dir) = exe.parent() else {
        return false;
    };
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return false;
    }
    let Some(contents_dir) = macos_dir.parent() else {
        return false;
    };
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return false;
    }
    let Some(app_dir) = contents_dir.parent() else {
        return false;
    };
    app_dir
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

#[cfg(target_os = "macos")]
mod platform {
    use anyhow::{Result, bail};
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    use super::is_app_bundle_executable;

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    /// `SMAppServiceStatusEnabled` from `<ServiceManagement/SMAppService.h>`.
    const SM_APP_SERVICE_STATUS_ENABLED: isize = 1;

    fn main_app_service() -> Option<Retained<AnyObject>> {
        let cls = AnyClass::get(c"SMAppService")?;
        unsafe { msg_send![cls, mainAppService] }
    }

    pub fn is_supported() -> bool {
        let in_bundle = std::env::current_exe()
            .ok()
            .is_some_and(|exe| is_app_bundle_executable(&exe));
        in_bundle && AnyClass::get(c"SMAppService").is_some()
    }

    pub fn is_enabled() -> bool {
        if !is_supported() {
            return false;
        }
        let Some(service) = main_app_service() else {
            return false;
        };
        let status: isize = unsafe { msg_send![&*service, status] };
        status == SM_APP_SERVICE_STATUS_ENABLED
    }

    pub fn set_enabled(enable: bool) -> Result<()> {
        if !is_supported() {
            bail!("Launch at Login on macOS requires running from Logi Battery RGB.app");
        }
        let Some(service) = main_app_service() else {
            bail!("SMAppService.mainAppService unavailable on this macOS version");
        };
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let ok: bool = unsafe {
            if enable {
                msg_send![&*service, registerAndReturnError: &mut error]
            } else {
                msg_send![&*service, unregisterAndReturnError: &mut error]
            }
        };
        if ok {
            return Ok(());
        }
        let detail = if error.is_null() {
            "unknown ServiceManagement error".to_owned()
        } else {
            let desc: Option<Retained<NSString>> =
                unsafe { msg_send![error, localizedDescription] };
            desc.map_or_else(
                || "unknown ServiceManagement error".to_owned(),
                |s| s.to_string(),
            )
        };
        bail!(
            "failed to {} Launch at Login: {detail}",
            if enable { "enable" } else { "disable" }
        );
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;

    use anyhow::{Context, Result, bail};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "LogiBatteryRgb";

    fn to_wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    struct RegKey(HKEY);

    impl Drop for RegKey {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn open_run_key(access: u32) -> Result<RegKey> {
        let subkey = to_wide(OsStr::new(RUN_SUBKEY));
        let mut hkey: HKEY = std::ptr::null_mut();
        let status =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, access, &raw mut hkey) };
        if status != ERROR_SUCCESS {
            bail!("RegOpenKeyExW(HKCU\\{RUN_SUBKEY}) failed with Win32 error {status}");
        }
        Ok(RegKey(hkey))
    }

    pub const fn is_supported() -> bool {
        true
    }

    pub fn is_enabled() -> bool {
        let Ok(key) = open_run_key(KEY_READ) else {
            return false;
        };
        let name = to_wide(OsStr::new(VALUE_NAME));
        let mut data_len: u32 = 0;
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut data_len,
            )
        };
        status == ERROR_SUCCESS && data_len > 2
    }

    pub fn set_enabled(enable: bool) -> Result<()> {
        let key = open_run_key(KEY_SET_VALUE)?;
        let name = to_wide(OsStr::new(VALUE_NAME));
        if enable {
            let exe = std::env::current_exe().context("resolve current executable path")?;
            let quoted = format!("\"{}\"", exe.display());
            let wide = to_wide(OsStr::new(&quoted));
            let byte_len = u32::try_from(wide.len() * 2).context("executable path too long")?;
            let status = unsafe {
                RegSetValueExW(
                    key.0,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    wide.as_ptr().cast::<u8>(),
                    byte_len,
                )
            };
            if status != ERROR_SUCCESS {
                bail!("RegSetValueExW failed with Win32 error {status}");
            }
        } else {
            let status = unsafe { RegDeleteValueW(key.0, name.as_ptr()) };
            if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
                bail!("RegDeleteValueW failed with Win32 error {status}");
            }
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use anyhow::{Result, bail};

    pub const fn is_supported() -> bool {
        false
    }

    pub const fn is_enabled() -> bool {
        false
    }

    pub fn set_enabled(_enable: bool) -> Result<()> {
        bail!("Launch at Login is only supported on macOS and Windows")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::is_app_bundle_executable;

    #[test]
    fn detects_macos_app_bundle_executables() {
        assert!(is_app_bundle_executable(Path::new(
            "/Applications/Logi Battery RGB.app/Contents/MacOS/logi-battery-rgb"
        )));
        assert!(is_app_bundle_executable(Path::new(
            "/Users/filipe/Applications/Logi Battery RGB.app/Contents/MacOS/logi-battery-rgb"
        )));
        assert!(!is_app_bundle_executable(Path::new(
            "/Users/filipe/.local/bin/logi-battery-rgb"
        )));
        assert!(!is_app_bundle_executable(Path::new(
            "/Users/filipe/projects/target/release/logi-battery-rgb"
        )));
    }
}
