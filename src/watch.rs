//! Debounced `ReadDirectoryChangesW` watcher on one background thread.
//! Main-thread callers only swap the requested folder; the worker owns every
//! handle and cancels pending overlapped I/O before closing or switching.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{HRESULT, HSTRING, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, ERROR_IO_PENDING, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM},
        Storage::FileSystem::{
            CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
            FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_CREATION,
            FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::{
            Threading::{
                CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
            },
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
};

pub const CHANGED: u32 = WM_APP + 23;

const DEBOUNCE: Duration = Duration::from_millis(320);
const FILTER: FILE_NOTIFY_CHANGE = FILE_NOTIFY_CHANGE(
    FILE_NOTIFY_CHANGE_FILE_NAME.0
        | FILE_NOTIFY_CHANGE_SIZE.0
        | FILE_NOTIFY_CHANGE_LAST_WRITE.0
        | FILE_NOTIFY_CHANGE_CREATION.0,
);

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Session {
    dir: OwnedHandle,
    io_event: OwnedHandle,
    ov: OVERLAPPED,
    buffer: Box<[u8]>,
    pending: bool,
}

impl Session {
    fn open(path: &Path) -> windows::core::Result<Self> {
        let dir = unsafe {
            CreateFileW(
                &HSTRING::from(path.as_os_str()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )?
        };
        let io_event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(handle) => handle,
            Err(err) => {
                unsafe {
                    let _ = CloseHandle(dir);
                }
                return Err(err);
            }
        };
        Ok(Self {
            dir: OwnedHandle(dir),
            io_event: OwnedHandle(io_event),
            ov: OVERLAPPED::default(),
            buffer: vec![0u8; 64 * 1024].into_boxed_slice(),
            pending: false,
        })
    }

    fn issue(&mut self) -> bool {
        if self.pending {
            return true;
        }
        unsafe {
            let _ = ResetEvent(self.io_event.0);
        }
        self.ov = OVERLAPPED {
            hEvent: self.io_event.0,
            ..Default::default()
        };
        let result = unsafe {
            ReadDirectoryChangesW(
                self.dir.0,
                self.buffer.as_mut_ptr().cast(),
                self.buffer.len() as u32,
                false,
                FILTER,
                None,
                Some(&mut self.ov),
                None,
            )
        };
        match result {
            Ok(()) => self.pending = true,
            Err(err) => {
                self.pending = err.code() == HRESULT::from_win32(ERROR_IO_PENDING.0);
            }
        }
        self.pending
    }

    fn drain(&mut self) {
        if !self.pending {
            return;
        }
        let mut transferred = 0u32;
        let _ = unsafe { GetOverlappedResult(self.dir.0, &self.ov, &mut transferred, false) };
        self.pending = false;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.pending {
            unsafe {
                let _ = CancelIoEx(self.dir.0, Some(&self.ov));
            }
            let mut transferred = 0u32;
            let _ = unsafe { GetOverlappedResult(self.dir.0, &self.ov, &mut transferred, true) };
            self.pending = false;
        }
    }
}

/// Fixed-window debounce from the first event so continuous bursts still fire
/// once per window instead of being postponed forever.
#[derive(Default)]
struct Debouncer(Option<Instant>);

impl Debouncer {
    fn touch(&mut self, now: Instant) {
        if self.0.is_none() {
            self.0 = Some(now);
        }
    }
    fn reset(&mut self) {
        self.0 = None;
    }
    fn expired(&self, now: Instant, window: Duration) -> bool {
        self.0
            .is_some_and(|start| now.saturating_duration_since(start) >= window)
    }
    fn remaining_ms(&self, now: Instant, window: Duration) -> u32 {
        let Some(start) = self.0 else { return u32::MAX };
        let left = window.saturating_sub(now.saturating_duration_since(start));
        if left.is_zero() {
            1
        } else {
            (left.as_millis() as u32).clamp(1, 60_000)
        }
    }
}

pub struct DirectoryWatcher {
    requested: Arc<Mutex<Option<PathBuf>>>,
    wake: usize,
    stop: usize,
    join: Option<thread::JoinHandle<()>>,
}

impl DirectoryWatcher {
    pub fn new(hwnd: HWND) -> Self {
        let wake = unsafe { CreateEventW(None, true, false, PCWSTR::null()) };
        let stop = unsafe { CreateEventW(None, true, false, PCWSTR::null()) };
        let (Ok(wake_h), Ok(stop_h)) = (wake, stop) else {
            return Self {
                requested: Arc::new(Mutex::new(None)),
                wake: 0,
                stop: 0,
                join: None,
            };
        };
        let requested = Arc::new(Mutex::new(None));
        let shared = requested.clone();
        let wake = wake_h.0 as usize;
        let stop = stop_h.0 as usize;
        // Keep the handles open in self until after the worker thread joins.
        let handle = hwnd.0 as usize;
        let join = thread::Builder::new()
            .name("neolinks-dir-watch".into())
            .spawn(move || unsafe { run_worker(handle, shared, wake, stop) })
            .ok();
        Self {
            requested,
            wake,
            stop,
            join,
        }
    }

    pub fn watch(&self, dir: Option<PathBuf>) {
        if let Ok(mut current) = self.requested.lock() {
            if *current == dir {
                return;
            }
            *current = dir;
        }
        self.signal_wake();
    }

    fn signal_wake(&self) {
        if self.wake != 0 {
            unsafe {
                let _ = SetEvent(HANDLE(self.wake as *mut _));
            }
        }
    }
}

impl Drop for DirectoryWatcher {
    fn drop(&mut self) {
        if self.stop != 0 {
            unsafe {
                let _ = SetEvent(HANDLE(self.stop as *mut _));
            }
        }
        self.signal_wake();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        for raw in [self.wake, self.stop] {
            if raw != 0 {
                unsafe {
                    let _ = CloseHandle(HANDLE(raw as *mut _));
                }
            }
        }
    }
}

unsafe fn run_worker(
    hwnd_raw: usize,
    requested: Arc<Mutex<Option<PathBuf>>>,
    wake: usize,
    stop: usize,
) {
    let hwnd = HWND(hwnd_raw as *mut _);
    let wake_handle = HANDLE(wake as *mut _);
    let stop_handle = HANDLE(stop as *mut _);
    let mut watched: Option<PathBuf> = None;
    let mut session: Option<Session> = None;
    let mut debounce = Debouncer::default();
    loop {
        if WaitForSingleObject(stop_handle, 0).0 == WAIT_OBJECT_0.0 {
            break;
        }
        let desired = requested.lock().ok().and_then(|guard| guard.clone());
        if desired != watched || (desired.is_some() && session.is_none()) {
            session = None;
            watched = desired.clone();
            debounce.reset();
            if let Some(dir) = &desired {
                session = Session::open(dir).ok();
            }
            let _ = ResetEvent(wake_handle);
        }
        let Some(sess) = session.as_mut() else {
            let _ = WaitForSingleObject(wake_handle, 1000);
            let _ = ResetEvent(wake_handle);
            continue;
        };
        let now = Instant::now();
        if debounce.expired(now, DEBOUNCE) {
            debounce.reset();
            let _ = PostMessageW(Some(hwnd), CHANGED, WPARAM(0), LPARAM(0));
        }
        if !sess.issue() {
            session = None;
            let _ = WaitForSingleObject(wake_handle, 1000);
            let _ = ResetEvent(wake_handle);
            continue;
        }
        let timeout = debounce.remaining_ms(now, DEBOUNCE);
        let handles = [sess.io_event.0, wake_handle, stop_handle];
        let status = WaitForMultipleObjects(&handles, false, timeout).0;
        if status == WAIT_OBJECT_0.0 {
            sess.drain();
            debounce.touch(Instant::now());
        } else if status == WAIT_OBJECT_0.0 + 1 {
            let _ = ResetEvent(wake_handle);
        } else if status == WAIT_OBJECT_0.0 + 2 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debouncer_coalesces_bursts_without_starving() {
        let t0 = Instant::now();
        let mut d = Debouncer::default();
        assert!(!d.expired(t0, DEBOUNCE));
        assert_eq!(d.remaining_ms(t0, DEBOUNCE), u32::MAX);
        d.touch(t0);
        d.touch(t0 + Duration::from_millis(250)); // later touch does not push deadline out
        assert!(!d.expired(t0 + Duration::from_millis(300), DEBOUNCE));
        assert!(d.expired(t0 + Duration::from_millis(320), DEBOUNCE));
        d.reset();
        assert_eq!(d.remaining_ms(t0, DEBOUNCE), u32::MAX);
    }
}
