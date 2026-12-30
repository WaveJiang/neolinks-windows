//! Native desktop settings menu and one local preference.
use crate::{strings, view::Theme};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::{ERROR_SUCCESS, HWND, POINT},
        System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
        UI::{
            Controls::{
                TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDCBF_CLOSE_BUTTON,
                TDF_ALLOW_DIALOG_CANCELLATION,
            },
            WindowsAndMessaging::*,
        },
    },
};

const SYSTEM: usize = 1;
const LIGHT: usize = 2;
const DARK: usize = 3;
const ABOUT: usize = 4;
const INFO: usize = 5;
const UPDATE: usize = 7;
const REGISTER_OPEN_WITH: usize = 8;
const DEFAULT_APPS: usize = 9;
const SINGLE_WINDOW: usize = 10;
const ANDROID_URL: &str = "https://neolinks.top/#download";

/// User's appearance choice. `System` follows the Windows app color mode;
/// explicit `Light` / `Dark` pin the UI regardless of later OS changes.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub fn from_theme(theme: Theme) -> Self {
        if theme.dark() {
            Self::Dark
        } else {
            Self::Light
        }
    }

    pub fn resolve(self, system_dark: bool) -> Theme {
        match self {
            Self::System if system_dark => Theme::Dark,
            Self::System => Theme::Light,
            Self::Light => Theme::Light,
            Self::Dark => Theme::Dark,
        }
    }

    fn value(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

pub enum Command {
    Theme(ThemePreference),
    About,
    Update,
    Info,
    RegisterOpenWith,
    DefaultApps,
    SingleWindow,
}

fn preference_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("NeoLinks").join("WindowsViewer"))
}

/// Unified preference file (`key=value` per line). Legacy `*.txt` files are
/// still read as fallback so existing users keep all settings, never deleted.
fn parse_config(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            if !k.is_empty() {
                map.insert(k.to_owned(), v.trim().to_owned());
            }
        }
    }
    map
}

fn config_path(dir: &Path) -> PathBuf {
    dir.join("settings.cfg")
}

fn read_key_in(dir: &Path, key: &str, legacy_file: &str) -> Option<String> {
    if let Ok(raw) = fs::read_to_string(config_path(dir)) {
        if let Some(value) = parse_config(&raw).get(key) {
            return Some(value.clone());
        }
    }
    fs::read_to_string(dir.join(legacy_file))
        .ok()
        .map(|s| s.trim_end_matches(['\r', '\n']).trim().to_owned())
}

fn write_key_in(dir: &Path, key: &str, value: &str) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut map = fs::read_to_string(config_path(dir))
        .ok()
        .map(|raw| parse_config(&raw))
        .unwrap_or_default();
    map.insert(key.to_owned(), value.trim().to_owned());
    let mut text = String::from("# NeoLinks settings\n");
    for (k, v) in &map {
        text.push_str(k);
        text.push('=');
        text.push_str(&v.replace(['\r', '\n'], " "));
        text.push('\n');
    }
    let target = config_path(dir);
    let tmp = dir.join(format!("settings.cfg.tmp-{}", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        // Same-volume rename atomically replaces the previous settings.cfg.
        fs::rename(&tmp, &target)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

fn read_key(key: &str, legacy_file: &str) -> Option<String> {
    read_key_in(&preference_dir()?, key, legacy_file)
}

fn write_key(key: &str, value: &str) {
    if let Some(dir) = preference_dir() {
        let _ = write_key_in(&dir, key, value);
    }
}

fn parse_preference(raw: &str) -> ThemePreference {
    match raw.trim() {
        "light" => ThemePreference::Light,
        "dark" => ThemePreference::Dark,
        _ => ThemePreference::System,
    }
}

fn serialize_order(order: crate::collection::Order) -> String {
    use crate::collection::Field::*;
    let field = match order.field {
        Name => "name",
        Taken => "taken",
        Modified => "modified",
        Size => "size",
    };
    format!("{field},{}", u8::from(order.descending))
}

fn parse_order(raw: &str) -> Option<crate::collection::Order> {
    use crate::collection::{Field, Order};
    let (field, descending) = raw.trim().split_once(',')?;
    let field = match field {
        "name" => Field::Name,
        "taken" => Field::Taken,
        "modified" => Field::Modified,
        "size" => Field::Size,
        _ => return None,
    };
    let descending = match descending {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    Some(Order { field, descending })
}

pub fn load_order() -> Option<crate::collection::Order> {
    parse_order(&read_key("sort", "sort.txt")?)
}

pub fn save_order(order: crate::collection::Order) {
    write_key("sort", &serialize_order(order));
}

pub fn load_single_window() -> bool {
    read_key("single_window", "single_window.txt").is_some_and(|v| v == "1")
}

pub fn save_single_window(enabled: bool) {
    write_key("single_window", if enabled { "1" } else { "0" });
}

/// Windows "app mode" dark flag (Settings → Personalization → Colors).
/// Missing or unreadable values fall back to the light theme.
pub fn system_dark() -> bool {
    let mut light: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut light as *mut u32).cast::<c_void>()),
            Some(&mut size),
        )
    };
    status == ERROR_SUCCESS && light == 0
}

pub fn load_preference() -> ThemePreference {
    read_key("theme", "theme.txt")
        .map(|s| parse_preference(&s))
        .unwrap_or_default()
}

pub fn save_preference(preference: ThemePreference) {
    write_key("theme", preference.value());
}

pub fn load_live_muted() -> bool {
    read_key("live_muted", "live_muted.txt").is_some_and(|v| v == "1")
}

pub fn save_live_muted(muted: bool) {
    write_key("live_muted", if muted { "1" } else { "0" });
}

pub fn load_info_width() -> Option<f32> {
    read_key("info_width", "info_width.txt")?.parse().ok()
}

pub fn save_info_width(width: f32) {
    write_key("info_width", &width.to_string());
}

/// Screen-space window rectangle (physical pixels, matching Win32 window
/// placement coordinates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl WindowRect {
    pub fn right(self) -> i32 {
        self.left + self.width
    }
}

/// Work area of one monitor in the same screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Last remembered window placement: normal (restored) bounds plus whether the
/// window was maximized. Minimized is never stored as a restored state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowMemory {
    pub rect: WindowRect,
    pub maximized: bool,
}

const MIN_SAVED_WIDTH: i32 = 200;
const MIN_SAVED_HEIGHT: i32 = 120;
const TITLE_GRAB_HEIGHT: i32 = 32;
const MIN_TITLE_VISIBLE_WIDTH: i32 = 80;
const MIN_TITLE_VISIBLE_HEIGHT: i32 = 16;

impl WindowMemory {
    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.split_whitespace();
        let left = parts.next()?.parse().ok()?;
        let top = parts.next()?.parse().ok()?;
        let width: i32 = parts.next()?.parse().ok()?;
        let height: i32 = parts.next()?.parse().ok()?;
        let maximized = match parts.next()? {
            "1" => true,
            "0" => false,
            _ => return None,
        };
        if parts.next().is_some() || width < MIN_SAVED_WIDTH || height < MIN_SAVED_HEIGHT {
            return None;
        }
        Some(Self {
            rect: WindowRect {
                left,
                top,
                width,
                height,
            },
            maximized,
        })
    }

    pub fn serialize(self) -> String {
        format!(
            "{} {} {} {} {}",
            self.rect.left,
            self.rect.top,
            self.rect.width,
            self.rect.height,
            u8::from(self.maximized)
        )
    }

    /// The remembered window must still offer a grabbable strip of its title
    /// bar on at least one monitor, otherwise it would be lost off-screen.
    pub fn usable_on(self, works: &[WorkArea]) -> bool {
        let r = self.rect;
        let title_height = TITLE_GRAB_HEIGHT.min(r.height);
        works.iter().any(|w| {
            let visible_width = (r.right().min(w.right) - r.left.max(w.left)).max(0);
            let visible_title_height =
                ((r.top + title_height).min(w.bottom) - r.top.max(w.top)).max(0);
            visible_width >= MIN_TITLE_VISIBLE_WIDTH
                && visible_title_height >= MIN_TITLE_VISIBLE_HEIGHT
        })
    }
}

pub fn load_window() -> Option<WindowMemory> {
    WindowMemory::parse(&read_key("window", "window.txt")?)
}

pub fn save_window(memory: WindowMemory) {
    write_key("window", &memory.serialize());
}

/// Folder used by the previous Open dialog; ignored if it no longer exists.
pub fn load_last_dir() -> Option<PathBuf> {
    let raw = read_key("last_dir", "last_dir.txt")?;
    let dir = PathBuf::from(raw.trim());
    (!dir.as_os_str().is_empty() && dir.is_dir()).then_some(dir)
}

pub fn save_last_dir(dir: &std::path::Path) {
    write_key("last_dir", &dir.to_string_lossy());
}

/// Titlebar context menu. Keep the ordinary Alt+Space system menu intact.
pub unsafe fn popup(
    hwnd: HWND,
    point: POINT,
    lang: usize,
    preference: ThemePreference,
    info_available: bool,
    open_with_registered: bool,
    single_window: bool,
) -> Option<Command> {
    let menu = CreatePopupMenu().ok()?;
    let sub = match CreatePopupMenu() {
        Ok(h) => h,
        Err(_) => {
            let _ = DestroyMenu(menu);
            return None;
        }
    };
    let check = |value: ThemePreference| {
        if preference == value {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        }
    };
    let entries = AppendMenuW(
        sub,
        MF_STRING | check(ThemePreference::System),
        SYSTEM,
        &HSTRING::from(strings::SYSTEM_THEME[lang]),
    )
    .and_then(|_| {
        AppendMenuW(
            sub,
            MF_STRING | check(ThemePreference::Light),
            LIGHT,
            &HSTRING::from(strings::LIGHT_THEME[lang]),
        )
    })
    .and_then(|_| {
        AppendMenuW(
            sub,
            MF_STRING | check(ThemePreference::Dark),
            DARK,
            &HSTRING::from(strings::DARK_THEME[lang]),
        )
    })
    .and_then(|_| AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null()))
    .and_then(|_| {
        let checked = if open_with_registered {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        AppendMenuW(
            sub,
            MF_STRING | checked,
            REGISTER_OPEN_WITH,
            &HSTRING::from(strings::REGISTER_OPEN_WITH[lang]),
        )
    })
    .and_then(|_| {
        AppendMenuW(
            sub,
            MF_STRING,
            DEFAULT_APPS,
            &HSTRING::from(strings::DEFAULT_APPS[lang]),
        )
    })
    .and_then(|_| AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null()))
    .and_then(|_| {
        let checked = if single_window {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        AppendMenuW(
            sub,
            MF_STRING | checked,
            SINGLE_WINDOW,
            &HSTRING::from(strings::SINGLE_WINDOW[lang]),
        )
    });
    let info_added = !info_available
        || (AppendMenuW(
            menu,
            MF_STRING,
            INFO,
            &HSTRING::from(strings::GALLERY_INFO_IMAGE[lang]),
        )
        .is_ok()
            && AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()).is_ok());
    let attached = info_added
        && entries.is_ok()
        && AppendMenuW(
            menu,
            MF_POPUP,
            sub.0 as usize,
            &HSTRING::from(strings::SETTINGS[lang]),
        )
        .is_ok();
    let ready = attached
        && AppendMenuW(
            menu,
            MF_STRING,
            UPDATE,
            &HSTRING::from(strings::UPDATE_CHECK[lang]),
        )
        .is_ok()
        && AppendMenuW(menu, MF_STRING, ABOUT, &HSTRING::from(strings::ABOUT[lang])).is_ok();
    let selection = if ready {
        let _ = SetForegroundWindow(hwnd);
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            None,
            hwnd,
            None,
        )
        .0 as usize
    } else {
        0
    };
    let _ = DestroyMenu(menu);
    if !attached {
        let _ = DestroyMenu(sub);
    }
    match selection {
        SYSTEM => Some(Command::Theme(ThemePreference::System)),
        LIGHT => Some(Command::Theme(ThemePreference::Light)),
        DARK => Some(Command::Theme(ThemePreference::Dark)),
        ABOUT => Some(Command::About),
        UPDATE => Some(Command::Update),
        INFO => Some(Command::Info),
        REGISTER_OPEN_WITH => Some(Command::RegisterOpenWith),
        DEFAULT_APPS => Some(Command::DefaultApps),
        SINGLE_WINDOW => Some(Command::SingleWindow),
        _ => None,
    }
}

pub unsafe fn open_android(hwnd: HWND, lang: usize) {
    let result = windows::Win32::UI::Shell::ShellExecuteW(
        Some(hwnd),
        w!("open"),
        &HSTRING::from(ANDROID_URL),
        PCWSTR::null(),
        PCWSTR::null(),
        SW_SHOWNORMAL,
    );
    if result.0 as isize <= 32 {
        let message = format!("{}\n\n{ANDROID_URL}", strings::BROWSER_FAILED[lang]);
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from(message),
            w!("NeoLinks"),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

/// Returns true when the user requests a manual update check from About.
pub unsafe fn about(hwnd: HWND, lang: usize) -> bool {
    let title = HSTRING::from(strings::ABOUT[lang]);
    let content = HSTRING::from(format!(
        "{}\n{} {}",
        strings::ABOUT_DESCRIPTION[lang],
        strings::VERSION[lang],
        env!("CARGO_PKG_VERSION")
    ));
    let android = HSTRING::from(strings::ANDROID_LINK[lang]);
    let update = HSTRING::from(strings::UPDATE_CHECK[lang]);
    let website = HSTRING::from(strings::ABOUT_WEBSITE[lang]);
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: 100,
            pszButtonText: PCWSTR(update.as_ptr()),
        },
        TASKDIALOG_BUTTON {
            nButtonID: 101,
            pszButtonText: PCWSTR(website.as_ptr()),
        },
        TASKDIALOG_BUTTON {
            nButtonID: 102,
            pszButtonText: PCWSTR(android.as_ptr()),
        },
    ];
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: hwnd,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        dwCommonButtons: TDCBF_CLOSE_BUTTON,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszMainInstruction: w!("NeoLinks"),
        pszContent: PCWSTR(content.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: 8, // IDCLOSE
        ..Default::default()
    };
    let mut chosen = 0;
    if TaskDialogIndirect(&config, Some(&mut chosen), None, None).is_ok() {
        match chosen {
            100 => return true,
            101 => {
                let _ = windows::Win32::UI::Shell::ShellExecuteW(
                    Some(hwnd),
                    w!("open"),
                    w!("https://wavejiang.github.io/neolinks-windows/"),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
            102 => open_android(hwnd, lang),
            _ => {}
        }
    } else {
        let text = HSTRING::from(format!(
            "NeoLinks\n{}\n\n{}\n{}",
            content.to_string_lossy(),
            strings::ANDROID_LINK[lang],
            ANDROID_URL
        ));
        if MessageBoxW(
            Some(hwnd),
            &text,
            &title,
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONINFORMATION,
        ) == IDYES
        {
            open_android(hwnd, lang);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn theme_roundtrips_and_unknown_values_follow_system() {
        for preference in [
            ThemePreference::System,
            ThemePreference::Light,
            ThemePreference::Dark,
        ] {
            assert_eq!(parse_preference(preference.value()), preference);
        }
        assert_eq!(parse_preference("dark\r\n"), ThemePreference::Dark);
        assert_eq!(parse_preference("light"), ThemePreference::Light);
        assert_eq!(parse_preference(""), ThemePreference::System);
        assert_eq!(parse_preference("unknown"), ThemePreference::System);
    }

    #[test]
    fn preference_resolves_against_system_dark() {
        assert_eq!(ThemePreference::System.resolve(false), Theme::Light);
        assert_eq!(ThemePreference::System.resolve(true), Theme::Dark);
        assert_eq!(ThemePreference::Light.resolve(true), Theme::Light);
        assert_eq!(ThemePreference::Dark.resolve(false), Theme::Dark);
        assert_eq!(
            ThemePreference::from_theme(Theme::Dark),
            ThemePreference::Dark
        );
        assert_eq!(
            ThemePreference::from_theme(Theme::Light),
            ThemePreference::Light
        );
    }

    #[test]
    fn window_memory_roundtrips_and_rejects_invalid_values() {
        let memory = WindowMemory {
            rect: WindowRect {
                left: -1280,
                top: 40,
                width: 900,
                height: 600,
            },
            maximized: true,
        };
        assert_eq!(WindowMemory::parse(&memory.serialize()), Some(memory));
        assert_eq!(
            WindowMemory::parse("10 20 800 600 0"),
            Some(WindowMemory {
                rect: WindowRect {
                    left: 10,
                    top: 20,
                    width: 800,
                    height: 600,
                },
                maximized: false,
            })
        );
        assert_eq!(WindowMemory::parse("1 2 3"), None);
        assert_eq!(WindowMemory::parse("1 2 -5 600 0"), None);
        assert_eq!(WindowMemory::parse("1 2 100 600 0"), None);
        assert_eq!(WindowMemory::parse("1 2 800 600 2"), None);
        assert_eq!(WindowMemory::parse("1 2 800 600 0 extra"), None);
        assert_eq!(WindowMemory::parse("a b c d 0"), None);
        assert_eq!(WindowMemory::parse(""), None);
    }

    #[test]
    fn window_memory_requires_grabbable_titlebar_on_some_monitor() {
        let primary = WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let secondary = WorkArea {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1040,
        };
        let memory = |left, top, width, height| WindowMemory {
            rect: WindowRect {
                left,
                top,
                width,
                height,
            },
            maximized: false,
        };
        assert!(memory(100, 100, 900, 600).usable_on(&[primary]));
        assert!(memory(2500, 100, 900, 600).usable_on(&[primary, secondary]));
        assert!(!memory(3000, 100, 900, 600).usable_on(&[primary]));
        // Fully off the left edge, or the title bar above the screen.
        assert!(!memory(-1000, 100, 900, 600).usable_on(&[primary]));
        assert!(!memory(100, -800, 900, 600).usable_on(&[primary]));
        // Only 20px of the title bar peeks in; 120px is still grabbable.
        assert!(!memory(1900, 100, 900, 600).usable_on(&[primary]));
        assert!(memory(1800, 100, 900, 600).usable_on(&[primary]));
        // Title bar overlapping the screen bottom edge is not useful.
        assert!(!memory(100, 1030, 900, 600).usable_on(&[primary]));
        assert!(!memory(100, 100, 900, 600).usable_on(&[]));
    }

    #[test]
    fn sort_order_preference_roundtrips_and_rejects_unknown() {
        use crate::collection::{Field, Order};
        for field in [Field::Name, Field::Taken, Field::Modified, Field::Size] {
            for descending in [false, true] {
                let order = Order { field, descending };
                assert_eq!(parse_order(&serialize_order(order)), Some(order));
            }
        }
        assert_eq!(parse_order("unknown,1"), None);
        assert_eq!(parse_order("size,maybe"), None);
        assert_eq!(parse_order(""), None);
    }

    #[test]
    fn unified_config_writes_atomically_and_falls_back_to_legacy_txt() {
        let dir = std::env::temp_dir().join(format!("neolinks-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("theme.txt"), "dark\r\n").unwrap();
        fs::write(dir.join("sort.txt"), "name,0").unwrap();
        // Legacy fallback when settings.cfg does not yet contain the key.
        assert_eq!(
            read_key_in(&dir, "theme", "theme.txt").as_deref(),
            Some("dark")
        );

        write_key_in(&dir, "sort", "size,1").unwrap();
        // Repeated writes replace settings.cfg atomically via rename (no temp left behind).
        write_key_in(&dir, "theme", "light").unwrap();
        write_key_in(&dir, "theme", "dark").unwrap();
        assert_eq!(
            read_key_in(&dir, "theme", "theme.txt").as_deref(),
            Some("dark")
        );
        assert_eq!(
            read_key_in(&dir, "sort", "sort.txt").as_deref(),
            Some("size,1")
        );
        // Legacy .txt files stay intact and unmodified for safe rollback.
        assert_eq!(
            fs::read_to_string(dir.join("theme.txt")).unwrap(),
            "dark\r\n"
        );

        // Values containing '=' (e.g. folder name) split only on the first '='.
        write_key_in(&dir, "last_dir", r"C:\photos=a\b").unwrap();
        assert_eq!(
            read_key_in(&dir, "last_dir", "last_dir.txt").as_deref(),
            Some(r"C:\photos=a\b")
        );
        assert_eq!(
            parse_config("theme=light\ntheme=dark\n")
                .get("theme")
                .unwrap(),
            "dark"
        );

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }
}
