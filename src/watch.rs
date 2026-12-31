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
        Foundation::{
            CloseHandle, ERROR_IO_PENDING, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT,
            WPARAM,
        },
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
/// WAIT_OBJECT_0 reserves wake/stop slots, leaving 62 event handles.
const MAX_WATCH_DIRS: usize = 62;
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

/// Owns the active watch sessions. Each `Session` is boxed so removing an
/// earlier entry never moves the `OVERLAPPED` and buffer into another address
/// while `ReadDirectoryChangesW` still references them.
#[derive(Default)]
struct SessionSet {
    watched: Vec<PathBuf>,
    // Box is required: each Session's OVERLAPPED/buffer address must stay put
    // while the Vec shifts entries; Vec<Session> would move in-flight I/O.
    #[allow(clippy::vec_box)]
    sessions: Vec<Box<Session>>,
}

impl SessionSet {
    fn clear(&mut self) {
        // Each Session Drop cancels and waits for its pending I/O before
        // closing handles, so replacement cannot race the worker.
        self.sessions.clear();
    }

    fn switch(&mut self, desired: Vec<PathBuf>) {
        self.clear();
        self.watched = desired;
        for dir in self.watched.iter().take(MAX_WATCH_DIRS) {
            if let Ok(session) = Session::open(dir) {
                self.sessions.push(Box::new(session));
            }
        }
    }

    fn rearm(&mut self) {
        self.sessions.retain_mut(|session| session.issue());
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
    requested: Arc<Mutex<Vec<PathBuf>>>,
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
                requested: Arc::new(Mutex::new(Vec::new())),
                wake: 0,
                stop: 0,
                join: None,
            };
        };
        let requested = Arc::new(Mutex::new(Vec::new()));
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

    pub fn watch(&self, dirs: &[PathBuf]) {
        let next = dirs.to_vec();
        if let Ok(mut current) = self.requested.lock() {
            if *current == next {
                return;
            }
            *current = next;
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
    requested: Arc<Mutex<Vec<PathBuf>>>,
    wake: usize,
    stop: usize,
) {
    let hwnd = HWND(hwnd_raw as *mut _);
    let wake_handle = HANDLE(wake as *mut _);
    let stop_handle = HANDLE(stop as *mut _);
    let mut sessions = SessionSet::default();
    let mut debounce = Debouncer::default();
    loop {
        if WaitForSingleObject(stop_handle, 0).0 == WAIT_OBJECT_0.0 {
            break;
        }
        let desired = requested
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        if desired != sessions.watched {
            sessions.switch(desired);
            debounce.reset();
            let _ = ResetEvent(wake_handle);
        }
        if sessions.sessions.is_empty() {
            let _ = WaitForSingleObject(wake_handle, 1000);
            let _ = ResetEvent(wake_handle);
            continue;
        }
        let now = Instant::now();
        if debounce.expired(now, DEBOUNCE) {
            debounce.reset();
            let _ = PostMessageW(Some(hwnd), CHANGED, WPARAM(0), LPARAM(0));
        }
        // Re-arm every directory whose previous overlapped read completed.
        sessions.rearm();
        if sessions.sessions.is_empty() {
            continue;
        }
        let timeout = debounce.remaining_ms(now, DEBOUNCE);
        let mut handles = Vec::with_capacity(2 + sessions.sessions.len());
        handles.push(wake_handle);
        handles.push(stop_handle);
        for session in &sessions.sessions {
            handles.push(session.io_event.0);
        }
        let status = WaitForMultipleObjects(&handles, false, timeout).0;
        if status == WAIT_OBJECT_0.0 {
            let _ = ResetEvent(wake_handle);
        } else if status == WAIT_OBJECT_0.0 + 1 {
            break;
        } else if status >= WAIT_OBJECT_0.0 + 2 && status < WAIT_OBJECT_0.0 + handles.len() as u32 {
            let index = (status - WAIT_OBJECT_0.0 - 2) as usize;
            if let Some(session) = sessions.sessions.get_mut(index) {
                session.drain();
            }
            debounce.touch(Instant::now());
        } else if status != WAIT_TIMEOUT.0 {
            // Let a failed wait breathe instead of spinning on a stale handle.
            let _ = WaitForSingleObject(stop_handle, 50);
        }
    }
    // Sessions are dropped here explicitly: cancellation waits for each
    // pending kernel request before its buffer/address is released.
    drop(sessions);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };
    use windows::Win32::Foundation::GetHandleInformation;

    static TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("neolinks-watch-{name}-{}-{id}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn handle_raw(session: &Session) -> usize {
        session.dir.0 .0 as usize
    }

    fn handle_is_closed(raw: usize) -> bool {
        let mut flags = 0u32;
        unsafe { GetHandleInformation(HANDLE(raw as *mut _), &mut flags).is_err() }
    }

    fn ov_addr(session: &Session) -> usize {
        (&session.ov as *const OVERLAPPED) as usize
    }

    fn wait_for_event(session: &Session) -> bool {
        unsafe { WaitForSingleObject(session.io_event.0, 3000).0 == WAIT_OBJECT_0.0 }
    }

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

    #[test]
    fn failed_first_open_keeps_second_directory_waiting() {
        let dir = TempDir::new("second");
        let missing = dir.0.join("missing-directory");
        assert!(Session::open(&missing).is_err());

        let mut set = SessionSet::default();
        set.switch(vec![missing, dir.0.clone()]);
        assert_eq!(set.sessions.len(), 1);
        let raw = handle_raw(&set.sessions[0]);
        assert!(!handle_is_closed(raw));
        let before = ov_addr(&set.sessions[0]);
        set.rearm();
        assert!(set.sessions[0].pending);
        assert_eq!(ov_addr(&set.sessions[0]), before);

        fs::write(dir.0.join("created.txt"), b"x").unwrap();
        assert!(wait_for_event(&set.sessions[0]));
        set.sessions[0].drain();
        assert!(!set.sessions[0].pending);
        assert!(set.sessions[0].buffer.iter().any(|&byte| byte != 0));
    }

    #[test]
    fn removing_first_session_preserves_second_overlapped_address_and_event() {
        let dir_a = TempDir::new("remove-a");
        let dir_b = TempDir::new("remove-b");
        let mut set = SessionSet::default();
        set.switch(vec![dir_a.0.clone(), dir_b.0.clone()]);
        assert_eq!(set.sessions.len(), 2);
        set.rearm();
        assert!(set.sessions.iter().all(|session| session.pending));

        let old_addr = ov_addr(&set.sessions[0]);
        let first_raw = handle_raw(&set.sessions[0]);
        let second_addr = ov_addr(&set.sessions[1]);
        let second_raw = handle_raw(&set.sessions[1]);
        let first = set.sessions.remove(0);
        assert_ne!(ov_addr(&set.sessions[0]), old_addr);
        assert_eq!(ov_addr(&set.sessions[0]), second_addr);
        assert_eq!(handle_raw(&set.sessions[0]), second_raw);

        let started = Instant::now();
        drop(first);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cancelling the removed session must finish promptly"
        );
        assert!(handle_is_closed(first_raw));
        assert!(ov_addr(&set.sessions[0]) == second_addr);
        assert!(!handle_is_closed(second_raw));

        fs::write(dir_b.0.join("after-removal.txt"), b"x").unwrap();
        assert!(wait_for_event(&set.sessions[0]));
        set.sessions[0].drain();
        assert!(!set.sessions[0].pending);
        assert!(set.sessions[0].buffer.iter().any(|&byte| byte != 0));
    }

    #[test]
    fn broken_or_disconnected_directory_is_evicted_without_disturbing_peer() {
        let dir_a = TempDir::new("broken-a");
        let dir_b = TempDir::new("broken-b");
        let mut broken = Session::open(&dir_a.0).unwrap();
        let real_a = std::mem::replace(&mut broken.dir, OwnedHandle(HANDLE::default()));
        drop(real_a);
        assert!(!broken.issue());

        let healthy = Session::open(&dir_b.0).unwrap();
        let mut set = SessionSet::default();
        set.sessions.push(Box::new(broken));
        set.sessions.push(Box::new(healthy));
        let addr_b = ov_addr(&set.sessions[1]);
        set.rearm();
        assert_eq!(set.sessions.len(), 1);
        assert_eq!(ov_addr(&set.sessions[0]), addr_b);
        assert!(set.sessions[0].pending);

        fs::write(dir_b.0.join("peer.txt"), b"x").unwrap();
        assert!(wait_for_event(&set.sessions[0]));
        set.sessions[0].drain();
        assert!(!set.sessions[0].pending);
    }

    #[test]
    fn switching_directories_cancels_and_closes_the_old_session() {
        let dir_a = TempDir::new("switch-a");
        let dir_b = TempDir::new("switch-b");
        let mut set = SessionSet::default();
        set.switch(vec![dir_a.0.clone()]);
        set.rearm();
        let raw_a = handle_raw(&set.sessions[0]);
        assert!(set.sessions[0].pending);

        // The handle may be reused immediately by the next open, so verify
        // cancellation/closing before opening the replacement directory.
        set.clear();
        assert!(handle_is_closed(raw_a));
        set.watched.clear();
        set.switch(vec![dir_b.0.clone()]);
        assert_eq!(set.watched, vec![dir_b.0.clone()]);
        assert_eq!(set.sessions.len(), 1);
        set.rearm();
        assert!(set.sessions[0].pending);

        fs::write(dir_b.0.join("switched.txt"), b"x").unwrap();
        assert!(wait_for_event(&set.sessions[0]));
        set.sessions[0].drain();
        assert!(!set.sessions[0].pending);
    }

    #[test]
    fn watcher_drop_stops_worker_with_active_directory() {
        let dir = TempDir::new("exit");
        let watcher = DirectoryWatcher::new(HWND::default());
        watcher.watch(std::slice::from_ref(&dir.0));
        thread::sleep(Duration::from_millis(120));
        let started = Instant::now();
        drop(watcher);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "worker must cancel pending I/O and exit promptly"
        );
    }
}
