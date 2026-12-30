//! Background and manual update checks. Only a verified manifest can identify a candidate, and only a
//! second affirmative user action can start the verified setup program.
mod http;
mod verify;

use crate::{redraw, strings::*, App};
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{SystemTime, UNIX_EPOCH},
};
use verify::Release;
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, TRUST_E_NOSIGNATURE, WPARAM},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
};

pub(super) const READY: u32 = WM_APP + 20;
// Poll as a fallback if a nested Windows message loop delays the notification.
pub(super) const TIMER: usize = 14;
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const AUTO_CHECK_INTERVAL: u64 = 3600;
fn now_seconds() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|t| t.as_secs())
}
fn check_stamp() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("NeoLinks/WindowsViewer/update-last-check.txt"))
}
fn auto_due(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|t| t > now || now - t >= AUTO_CHECK_INTERVAL)
}
fn remember_checked() {
    if let (Some(path), Some(now)) = (check_stamp(), now_seconds()) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, now.to_string());
    }
}

#[derive(Default)]
pub(super) struct Updater {
    pending: Option<Receiver<Result<Reply, Failure>>>,
    interactive: bool,
    pub notice: Option<&'static str>,
}

#[derive(Debug)]
enum Failure {
    Network,
    Invalid,
    Disk,
}
impl From<std::io::Error> for Failure {
    fn from(_: std::io::Error) -> Self {
        Self::Disk
    }
}
enum Reply {
    Current,
    Offer(Release),
    Downloaded(Setup),
}

fn check_release() -> Result<Reply, Failure> {
    let data = http::manifest().ok_or(Failure::Network)?;
    let release = Release::parse(&data).ok_or(Failure::Invalid)?;
    if !release.newer(CURRENT).ok_or(Failure::Invalid)? {
        return Ok(Reply::Current);
    }
    // A signed viewer must never downgrade to an unsigned preview.
    if !release.signed {
        let exe = std::env::current_exe()?;
        if verify::signature_status(&exe, &File::open(&exe)?) != TRUST_E_NOSIGNATURE.0 {
            return Err(Failure::Invalid);
        }
    }
    Ok(Reply::Offer(release))
}

struct Setup {
    path: PathBuf,
    release: Release,
    // Keep a read handle that denies writes and deletion until ShellExecute returns.
    locked: Option<File>,
    launched: bool,
}

impl Setup {
    fn download(release: Release) -> Result<Reply, Failure> {
        let data = http::installer(&release).ok_or(Failure::Network)?;
        let base = std::env::var_os("LOCALAPPDATA").ok_or(Failure::Disk)?;
        let updates = PathBuf::from(base).join("NeoLinks/WindowsViewer/Updates");
        Self::stage(&updates, release, &data).map(Reply::Downloaded)
    }

    fn stage(base: &Path, release: Release, data: &[u8]) -> Result<Self, Failure> {
        if !release.matches(data) {
            return Err(Failure::Invalid);
        }
        fs::create_dir_all(base)?;
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failure::Disk)?
            .as_nanos();
        let folder = base.join(format!("{}-{id}", std::process::id()));
        fs::create_dir(&folder)?;
        let path = folder.join(release.filename());
        let mut writer = OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&path)?;
        let mut setup = Self {
            path,
            release,
            locked: None,
            launched: false,
        };
        let written = writer.write_all(data).and_then(|_| writer.sync_all());
        drop(writer);
        written?;
        // Preserve the Internet zone so that Windows can apply its download checks.
        let mut zone = setup.path.as_os_str().to_owned();
        zone.push(":Zone.Identifier");
        fs::write(zone, b"[ZoneTransfer]\r\nZoneId=3\r\n")?;
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&setup.path)?;
        let mut saved = Vec::new();
        (&mut file)
            .take(setup.release.size as u64 + 1)
            .read_to_end(&mut saved)?;
        if !setup.release.matches(&saved) {
            return Err(Failure::Invalid);
        }
        let status = verify::signature_status(&setup.path, &file);
        let expected = if setup.release.signed {
            0
        } else {
            TRUST_E_NOSIGNATURE.0
        };
        if status != expected {
            return Err(Failure::Invalid);
        }
        setup.locked = Some(file);
        Ok(setup)
    }

    unsafe fn launch(&mut self, hwnd: HWND) -> bool {
        let program = HSTRING::from(self.path.as_os_str());
        let folder = HSTRING::from(self.path.parent().unwrap().as_os_str());
        let result = ShellExecuteW(
            Some(hwnd),
            w!("open"),
            &program,
            PCWSTR::null(),
            &folder,
            SW_SHOWNORMAL,
        );
        self.launched = result.0 as isize > 32;
        self.launched
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.locked.take();
        if !self.launched {
            let _ = fs::remove_file(&self.path);
            if let Some(folder) = self.path.parent() {
                let _ = fs::remove_dir(folder);
            }
        }
    }
}

unsafe fn start(
    hwnd: HWND,
    cell: &RefCell<App>,
    message: [&'static str; 2],
    interactive: bool,
    work: impl FnOnce() -> Result<Reply, Failure> + Send + 'static,
) {
    let (tx, rx) = mpsc::channel();
    {
        let mut app = cell.borrow_mut();
        let m = &mut app.m;
        if m.updates.pending.is_some() {
            if interactive && !m.updates.interactive {
                m.updates.interactive = true;
                m.updates.notice = Some(message[m.lang]);
                redraw(hwnd);
            }
            return;
        }
        m.updates.pending = Some(rx);
        m.updates.interactive = interactive;
        m.updates.notice = interactive.then_some(message[m.lang]);
    }
    redraw(hwnd);
    SetTimer(Some(hwnd), TIMER, 250, None);
    let window = hwnd.0 as usize;
    let spawned = std::thread::Builder::new()
        .name("update".into())
        .spawn(move || {
            let result = work();
            if tx.send(result).is_ok() {
                let _ = PostMessageW(Some(HWND(window as _)), READY, WPARAM(0), LPARAM(0));
            }
        });
    if spawned.is_err() {
        let _ = PostMessageW(Some(hwnd), READY, WPARAM(0), LPARAM(0));
    }
}

pub(super) unsafe fn check(hwnd: HWND, cell: &RefCell<App>) {
    start(hwnd, cell, UPDATE_CHECKING, true, check_release);
}

pub(super) unsafe fn check_automatically(hwnd: HWND, cell: &RefCell<App>) {
    let last = check_stamp()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse().ok());
    if now_seconds().is_some_and(|now| auto_due(last, now)) {
        start(hwnd, cell, UPDATE_CHECKING, false, check_release);
    }
}
fn show_result(interactive: bool, reply: &Result<Reply, Failure>) -> bool {
    interactive || matches!(reply, Ok(Reply::Offer(_) | Reply::Downloaded(_)))
}

fn details(release: &Release, lang: usize) -> String {
    let mut text = format!(
        "NeoLinks    {CURRENT} → {}    ({:.1} MiB)",
        release.version,
        release.size as f64 / 1048576.
    );
    if !release.signed {
        text.push_str("\n\n");
        text.push_str(UPDATE_PREVIEW[lang]);
    }
    text
}

pub(super) unsafe fn complete(hwnd: HWND, cell: &RefCell<App>) {
    // No message payload is interpreted as an address, path or installer command.
    let (lang, interactive, reply) = {
        let Ok(mut app) = cell.try_borrow_mut() else {
            return;
        };
        let m = &mut app.m;
        let Some(rx) = &m.updates.pending else {
            let _ = KillTimer(Some(hwnd), TIMER);
            return;
        };
        let result = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Failure::Network),
            Ok(result) => result,
        };
        let interactive = m.updates.interactive;
        m.updates = Updater::default();
        let _ = KillTimer(Some(hwnd), TIMER);
        (m.lang, interactive, result)
    };
    redraw(hwnd);
    if matches!(&reply, Ok(Reply::Current | Reply::Offer(_))) {
        remember_checked();
    }
    // On startup, current versions and network/errors are silent; a verified
    // newer release is the only automatic prompt. The manual entry always reports.
    if !show_result(interactive, &reply) {
        return;
    }
    let title = HSTRING::from(UPDATE_CHECK[lang]);
    let confirm = |text: String| {
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from(text),
            &title,
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
        ) == IDYES
    };
    let alert = |text: &str| {
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from(text),
            &title,
            MB_OK | MB_ICONWARNING,
        );
    };
    match reply {
        Ok(Reply::Current) => {
            let info = format!("NeoLinks {CURRENT}\n\n{}", UPDATE_CURRENT[lang]);
            MessageBoxW(
                Some(hwnd),
                &HSTRING::from(info),
                &title,
                MB_OK | MB_ICONINFORMATION,
            );
        }
        Ok(Reply::Offer(release)) => {
            let prompt = format!("{}\n\n{}", details(&release, lang), UPDATE_OFFER[lang]);
            if confirm(prompt) {
                start(hwnd, cell, UPDATE_DOWNLOADING, true, move || {
                    Setup::download(release)
                });
            }
        }
        Ok(Reply::Downloaded(mut setup)) => {
            let prompt = format!(
                "{}\n\n{}\n\n{}",
                details(&setup.release, lang),
                UPDATE_PORTABLE[lang],
                UPDATE_INSTALL[lang]
            );
            if confirm(prompt) {
                if setup.launch(hwnd) {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                } else {
                    alert(UPDATE_CANCELLED[lang]);
                }
            }
        }
        Err(Failure::Invalid) => alert(UPDATE_INVALID[lang]),
        Err(Failure::Network) => alert(UPDATE_NETWORK[lang]),
        Err(Failure::Disk) => alert(UPDATE_IO[lang]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_check_cadence_and_silent_results() {
        assert!(auto_due(None, 20));
        assert!(!auto_due(Some(10), 3609));
        assert!(auto_due(Some(10), 3610));
        assert!(auto_due(Some(500), 300));
        for result in [
            Ok(Reply::Current),
            Err(Failure::Network),
            Err(Failure::Invalid),
            Err(Failure::Disk),
        ] {
            assert!(!show_result(false, &result));
            assert!(show_result(true, &result));
        }
        let release = Release::parse(include_bytes!("../docs/windows-x64.txt")).unwrap();
        assert!(show_result(false, &Ok(Reply::Offer(release))));
    }

    #[test]
    fn rejects_invalid_bytes_before_writing() {
        let release = Release::parse(include_bytes!("../docs/windows-x64.txt")).unwrap();
        let base =
            std::env::temp_dir().join(format!("neolinks-update-invalid-{}", std::process::id()));
        assert!(matches!(
            Setup::stage(&base, release, b"bad"),
            Err(Failure::Invalid)
        ));
        assert!(!base.exists());
    }

    #[test]
    #[ignore = "Validates the published update, does not launch setup"]
    fn download_lock_and_cancel() {
        let release = Release::parse(include_bytes!("../docs/windows-x64.txt")).unwrap();
        let bytes = http::installer(&release).unwrap();
        let base = std::env::temp_dir().join(format!("neolinks-update-{}", std::process::id()));
        let setup = Setup::stage(&base, release.clone(), &bytes).unwrap();
        let path = setup.path.clone();
        assert!(path.is_file());
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        drop(setup);
        assert!(!path.exists());
        let mut mismatch = release;
        mismatch.signed = !mismatch.signed;
        assert!(matches!(
            Setup::stage(&base, mismatch, &bytes),
            Err(Failure::Invalid)
        ));
        fs::remove_dir(base).unwrap();
    }

    #[test]
    #[ignore = "Contacts the live official Pages endpoint"]
    fn published_channel_is_authentic() {
        let data = http::manifest().unwrap();
        let release = Release::parse(&data).unwrap();
        assert!(release.newer(CURRENT).is_some());
    }
}
