//! Per-user "Open with" and default-app registration.
//!
//! Only additive keys under `HKCU\Software\Classes` and the per-user
//! `HKCU\Software\RegisteredApplications` value are touched. Windows `UserChoice`
//! hashes and existing default handlers are never read, modified or deleted.
use std::path::Path;
use windows::{
    core::{w, HRESULT, HSTRING, PCWSTR},
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HWND},
        System::{
            Com::{CoCreateInstance, CLSCTX_ALL},
            Registry::{
                RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW,
                RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE,
                REG_OPTION_NON_VOLATILE, REG_SZ,
            },
        },
        UI::{
            Shell::{
                ApplicationAssociationRegistrationUI, IApplicationAssociationRegistrationUI,
                SHChangeNotify, ShellExecuteW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
};

pub const APP_CLASSES_KEY: &str = r"Software\Classes\Applications\NeoLinks.exe";
pub const PROGID_KEY: &str = r"Software\Classes\NeoLinks.Image";
pub const REGISTERED_APPS_KEY: &str = r"Software\RegisteredApplications";
const CAPABILITIES_RELATIVE: &str = r"Software\Classes\Applications\NeoLinks.exe\Capabilities";

pub const OPEN_WITH_EXTENSIONS: &[&str] = &[
    ".jpg", ".jpeg", ".jfif", ".png", ".bmp", ".gif", ".tiff", ".tif", ".ico", ".webp", ".heic",
    ".heif", ".avif", ".dng", ".cr2", ".cr3", ".nef", ".nrw", ".arw", ".orf", ".rw2", ".pef",
    ".raf", ".srw", ".erf", ".jxl",
];

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn open_command(exe: &Path) -> String {
    let clean = exe.to_string_lossy().replace('"', "");
    format!("\"{clean}\" \"%1\"")
}

fn icon_reference(exe: &Path) -> String {
    format!("{},0", exe.to_string_lossy().replace('"', ""))
}

unsafe fn create_key(parent: HKEY, sub: &str) -> windows::core::Result<RegKey> {
    let mut handle = HKEY::default();
    let status = RegCreateKeyExW(
        parent,
        &HSTRING::from(sub),
        None,
        w!(""),
        REG_OPTION_NON_VOLATILE,
        KEY_WRITE,
        None,
        &mut handle,
        None,
    );
    if status == ERROR_SUCCESS {
        Ok(RegKey(handle))
    } else {
        Err(windows::core::Error::from_thread())
    }
}

unsafe fn set_string(key: HKEY, name: Option<&str>, value: &str) -> windows::core::Result<()> {
    let name_wide = name.map(HSTRING::from);
    let name_ptr = name_wide
        .as_ref()
        .map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    let data = utf16z(value);
    let status = RegSetValueExW(key, name_ptr, None, REG_SZ, Some(&data));
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(windows::core::Error::from_thread())
    }
}

pub fn notify_assoc_changed() {
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

pub fn register_open_with() -> Result<(), windows::core::Error> {
    let exe = std::env::current_exe()?;
    register_open_with_for(&exe)
}

pub fn register_open_with_for(exe: &Path) -> Result<(), windows::core::Error> {
    unsafe {
        let command = open_command(exe);
        let icon = icon_reference(exe);

        let app = create_key(HKEY_CURRENT_USER, APP_CLASSES_KEY)?;
        set_string(app.0, Some("FriendlyAppName"), "NeoLinks")?;
        let open = create_key(app.0, "shell\\open")?;
        set_string(open.0, Some("FriendlyAppName"), "NeoLinks")?;
        let cmd = create_key(open.0, "command")?;
        set_string(cmd.0, None, &command)?;
        let icon_key = create_key(app.0, "DefaultIcon")?;
        set_string(icon_key.0, None, &icon)?;
        let supported = create_key(app.0, "SupportedTypes")?;
        for ext in OPEN_WITH_EXTENSIONS {
            set_string(supported.0, Some(ext), "")?;
        }
        let caps = create_key(app.0, "Capabilities")?;
        set_string(caps.0, Some("ApplicationName"), "NeoLinks")?;
        set_string(
            caps.0,
            Some("ApplicationDescription"),
            "NeoLinks Windows photo viewer",
        )?;
        set_string(caps.0, Some("ApplicationIcon"), &icon)?;
        let assoc = create_key(caps.0, "FileAssociations")?;
        for ext in OPEN_WITH_EXTENSIONS {
            set_string(assoc.0, Some(ext), "NeoLinks.Image")?;
        }

        let progid = create_key(HKEY_CURRENT_USER, PROGID_KEY)?;
        set_string(progid.0, None, "NeoLinks image")?;
        set_string(progid.0, Some("FriendlyTypeName"), "NeoLinks image")?;
        let progid_icon = create_key(progid.0, "DefaultIcon")?;
        set_string(progid_icon.0, None, &icon)?;
        let progid_open = create_key(progid.0, "shell\\open")?;
        let progid_cmd = create_key(progid_open.0, "command")?;
        set_string(progid_cmd.0, None, &command)?;

        let reg_apps = create_key(HKEY_CURRENT_USER, REGISTERED_APPS_KEY)?;
        set_string(reg_apps.0, Some("NeoLinks"), CAPABILITIES_RELATIVE)?;
    }
    notify_assoc_changed();
    Ok(())
}

pub fn unregister_open_with() -> Result<(), windows::core::Error> {
    unsafe {
        let status_app = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(APP_CLASSES_KEY));
        let status_progid = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(PROGID_KEY));
        for status in [status_app, status_progid] {
            if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
                return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                    status.0,
                )));
            }
        }
        if let Ok(apps) = create_key(HKEY_CURRENT_USER, REGISTERED_APPS_KEY) {
            let _ = RegDeleteValueW(apps.0, w!("NeoLinks"));
        }
    }
    notify_assoc_changed();
    Ok(())
}

pub fn is_open_with_registered() -> bool {
    unsafe {
        let sub = format!("{APP_CLASSES_KEY}\\shell\\open\\command");
        let mut raw = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(sub),
            None,
            KEY_READ,
            &mut raw,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let key = RegKey(raw);
        let mut size = 0u32;
        let status = RegQueryValueExW(key.0, PCWSTR::null(), None, None, None, Some(&mut size));
        size >= 2 && status == ERROR_SUCCESS
    }
}

pub unsafe fn open_default_app_settings(hwnd: HWND, lang: usize) -> Option<&'static str> {
    let _ = register_open_with();
    if let Ok(ui) = CoCreateInstance::<_, IApplicationAssociationRegistrationUI>(
        &ApplicationAssociationRegistrationUI,
        None,
        CLSCTX_ALL,
    ) {
        if ui.LaunchAdvancedAssociationUI(w!("NeoLinks")).is_ok() {
            return Some(crate::strings::DEFAULT_APPS_HINT[lang]);
        }
    }
    let result = ShellExecuteW(
        Some(hwnd),
        w!("open"),
        w!("ms-settings:defaultapps"),
        PCWSTR::null(),
        PCWSTR::null(),
        SW_SHOWNORMAL,
    );
    if result.0 as isize > 32 {
        Some(crate::strings::DEFAULT_APPS_HINT[lang])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_command_quotes_path_and_placeholder() {
        let exe = Path::new(r"C:\Users\Test User\AppData\Local\Programs\NeoLinks\NeoLinks.exe");
        assert_eq!(
            open_command(exe),
            r#""C:\Users\Test User\AppData\Local\Programs\NeoLinks\NeoLinks.exe" "%1""#
        );
        assert!(icon_reference(exe).ends_with(".exe,0"));
    }

    #[test]
    fn open_with_keys_stay_additive_and_scoped() {
        assert!(APP_CLASSES_KEY.starts_with(r"Software\Classes\Applications\NeoLinks"));
        assert_eq!(PROGID_KEY, r"Software\Classes\NeoLinks.Image");
        assert_eq!(REGISTERED_APPS_KEY, r"Software\RegisteredApplications");
        assert!(CAPABILITIES_RELATIVE.starts_with(r"Software\Classes\Applications\NeoLinks.exe"));
        for ext in OPEN_WITH_EXTENSIONS {
            assert!(ext.starts_with('.') && ext.len() > 2);
            assert_eq!(ext.to_lowercase(), *ext);
        }
        assert!(!OPEN_WITH_EXTENSIONS.contains(&".txt"));
        assert!(!OPEN_WITH_EXTENSIONS.contains(&".mp4"));
    }

    #[test]
    fn nsis_installer_mirrors_open_with_registration_and_never_touches_user_choice() {
        let nsi = include_str!("../installer/NeoLinks.nsi");
        for ext in OPEN_WITH_EXTENSIONS {
            assert!(
                nsi.contains(&format!("!insertmacro REGISTER_EXTENSION {ext}")),
                "installer missing Open With extension {ext}"
            );
        }
        assert!(nsi.contains(r"Software\Classes\Applications\NeoLinks.exe\SupportedTypes"));
        assert!(nsi
            .contains(r"Software\Classes\Applications\NeoLinks.exe\Capabilities\FileAssociations"));
        assert!(nsi.contains(r"Software\Classes\NeoLinks.Image"));
        assert!(nsi.contains(r#"WriteRegStr HKCU "Software\RegisteredApplications" "NeoLinks" "Software\Classes\Applications\NeoLinks.exe\Capabilities""#));
        assert!(nsi.contains(r#"DeleteRegKey HKCU "Software\Classes\Applications\NeoLinks.exe""#));
        assert!(nsi.contains(r#"DeleteRegKey HKCU "Software\Classes\NeoLinks.Image""#));
        assert!(nsi.contains(r#"DeleteRegValue HKCU "Software\RegisteredApplications" "NeoLinks""#));
        assert!(nsi.contains("FindWindow") && nsi.contains("NeoLinks.Viewer"));
        assert!(nsi.contains("WM_CLOSE"));
        assert!(nsi.contains("SHChangeNotify"));
        assert!(!nsi.contains(r"FileExts\") && !nsi.contains(r"\UserChoice"));
    }
}
