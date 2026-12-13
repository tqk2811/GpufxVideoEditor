//! Registers `.gpufxproj` for the current user, so a project file double-clicked in Explorer opens
//! in this editor (see `crate::launcher::startup`). Written under `HKCU\Software\Classes`, which
//! needs no administrator rights; each window start points it at the running executable, so the
//! build started last (debug or release) is the one Explorer opens.

/// The file type the extension names.
pub const PROG_ID: &str = "GpufxEditor.Project";
/// The extension Windows sees on `<stem>.json.gpufxproj` and `<stem>.zip.gpufxproj`.
pub const EXTENSION: &str = ".gpufxproj";

/// The command Explorer runs to open a project with `exe`.
pub fn open_command(exe: &std::path::Path) -> String {
    format!("\"{}\" \"%1\"", exe.display())
}

/// Points `.gpufxproj` at the running executable. Writes only what differs, and tells Explorer
/// when something changed. The error says which key could not be written and why.
#[cfg(windows)]
pub fn register() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| format!("registering {EXTENSION}: the editor's own path is not known: {error}"))?;
    let command = open_command(&exe);
    let icon = format!("\"{}\",0", exe.display());
    let entries = [
        (format!(r"Software\Classes\{EXTENSION}"), PROG_ID.to_owned()),
        (format!(r"Software\Classes\{PROG_ID}"), "GpufxVideoEditor project".to_owned()),
        (format!(r"Software\Classes\{PROG_ID}\DefaultIcon"), icon),
        (format!(r"Software\Classes\{PROG_ID}\shell\open\command"), command),
    ];
    let mut changed = false;
    for (key, value) in &entries {
        if registry::default_value(key).as_deref() != Some(value.as_str()) {
            registry::set_default_value(key, value).map_err(|error| format!("registering {EXTENSION}: writing HKEY_CURRENT_USER\\{key} failed: {error}"))?;
            changed = true;
        }
    }
    if changed {
        use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn register() -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
mod registry {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ};

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The default value of `HKCU\<key>`, if it is there and a string.
    pub fn default_value(key: &str) -> Option<String> {
        let key = wide(key);
        let mut size = 0u32;
        let status = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), std::ptr::null(), RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) };
        if status != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        let status = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), std::ptr::null(), RRF_RT_REG_SZ, std::ptr::null_mut(), buffer.as_mut_ptr().cast(), &mut size) };
        if status != ERROR_SUCCESS {
            return None;
        }
        let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..end]))
    }

    /// Creates `HKCU\<key>` if needed and sets its default value to `value`.
    pub fn set_default_value(key: &str, value: &str) -> Result<(), String> {
        let key_name = wide(key);
        let mut handle: HKEY = std::ptr::null_mut();
        let status = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, key_name.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, std::ptr::null(), &mut handle, std::ptr::null_mut()) };
        if status != ERROR_SUCCESS {
            return Err(format!("{}", std::io::Error::from_raw_os_error(status as i32)));
        }
        let data = wide(value);
        let status = unsafe { RegSetValueExW(handle, std::ptr::null(), 0, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32) };
        unsafe { RegCloseKey(handle) };
        if status != ERROR_SUCCESS {
            return Err(format!("{}", std::io::Error::from_raw_os_error(status as i32)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_open_command_quotes_the_editor_and_the_file() {
        assert_eq!(super::open_command(std::path::Path::new(r"C:\Apps\gpufx editor\gpufx-editor.exe")), r#""C:\Apps\gpufx editor\gpufx-editor.exe" "%1""#);
    }
}
