//! Background thumbnails for the bottom filmstrip.
//!
//! The worker only keeps the latest visible set requested by the UI. Covers are
//! decoded first (WIC scaler before allocating pixel memory), then live-motion
//! detection runs at lower priority for the covered, currently visible paths.

use super::{factory, orientation, Pixels};
use crate::{
    cache::{FileStamp, ImageCache},
    motion,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        mpsc::{channel, Receiver, Sender},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, HSTRING, Result},
    Win32::{
        Foundation::*,
        Graphics::Imaging::*,
        System::Com::*,
        UI::WindowsAndMessaging::*,
    },
};

pub const READY: u32 = WM_APP + 12;
const THUMB_EDGE: u32 = 192;
const CACHE_BUDGET: usize = 64 * 1024 * 1024;
const LIVE_CACHE_LIMIT: usize = 2048;
const STAMP_RETRY_DELAY: Duration = Duration::from_millis(200);

pub struct Reply {
    pub id: u64,
    pub path: PathBuf,
    pub pixels: Option<Arc<super::Pixels>>,
    pub live: bool,
    /// Set once LIVE-motion detection finished for this generation. Cover
    /// replies leave this false; negative probes report `live = false` with
    /// `live_checked = true` so the UI can clear a stale badge.
    pub live_checked: bool,
}

struct Plan {
    gen: u64,
    id: u64,
    paths: Vec<PathBuf>,
    closed: bool,
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            gen: 0,
            id: 0,
            paths: Vec::new(),
            closed: false,
        }
    }
}

pub struct Worker {
    shared: Arc<(Mutex<Plan>, Condvar)>,
    replies: Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn new(hwnd: HWND) -> Self {
        let shared = Arc::new((Mutex::new(Plan::default()), Condvar::new()));
        let (results, replies) = channel();
        let handle = hwnd.0 as usize;
        let worker_shared = shared.clone();
        let thread = thread::Builder::new()
            .name("neolinks-thumbnails".into())
            .spawn(move || unsafe {
                let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                run_loop(worker_shared, results, handle);
                if initialized {
                    CoUninitialize();
                }
            })
            .ok();
        Self {
            shared,
            replies,
            thread,
        }
    }

    /// Replace the current visible set. An empty set cancels all pending work.
    pub fn request(&self, id: u64, paths: Vec<PathBuf>) {
        let mut plan = lock_plan(&self.shared);
        // The plan lock keeps the worker from sending new replies while old
        // generation results are discarded from the channel.
        while self.replies.try_recv().is_ok() {}
        plan.id = id;
        plan.paths = paths;
        plan.gen = plan.gen.wrapping_add(1);
        self.shared.1.notify_all();
    }

    /// Take every reply produced so far in one call.
    pub fn drain(&self) -> Vec<Reply> {
        let mut out = Vec::new();
        while let Ok(reply) = self.replies.try_recv() {
            out.push(reply);
        }
        out
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        {
            let mut plan = lock_plan(&self.shared);
            plan.closed = true;
            plan.gen = plan.gen.wrapping_add(1);
            self.shared.1.notify_all();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn lock_plan(shared: &Arc<(Mutex<Plan>, Condvar)>) -> MutexGuard<'_, Plan> {
    shared.0.lock().unwrap_or_else(|e| e.into_inner())
}

fn scaled_size(w: u32, h: u32) -> (u32, u32) {
    let longest = w.max(h);
    if longest <= THUMB_EDGE {
        return (w, h);
    }
    if w >= h {
        let th = ((u64::from(h) * u64::from(THUMB_EDGE) + u64::from(w) / 2) / u64::from(w))
            .max(1) as u32;
        (THUMB_EDGE, th)
    } else {
        let tw = ((u64::from(w) * u64::from(THUMB_EDGE) + u64::from(h) / 2) / u64::from(h))
            .max(1) as u32;
        (tw, THUMB_EDGE)
    }
}

// Keep the same orientation mapping as the main viewer, then let WIC scale
// before we allocate the output buffer.
unsafe fn decode_thumbnail(path: &Path) -> Result<Pixels> {
    let f = factory()?;
    let decoder = f.CreateDecoderFromFilename(
        &HSTRING::from(path.as_os_str()),
        None,
        GENERIC_READ,
        WICDecodeMetadataCacheOnDemand,
    )?;
    let frame = decoder.GetFrame(0)?;
    let (mut w, mut h) = (0, 0);
    frame.GetSize(&mut w, &mut h)?;
    if w == 0 || h == 0 || w.max(h) > 16384 || u64::from(w) * u64::from(h) > 100_000_000 {
        return Err(E_INVALIDARG.into());
    }
    let exif = orientation(&frame);
    let transform = match exif {
        2 => WICBitmapTransformFlipHorizontal,
        3 => WICBitmapTransformRotate180,
        4 => WICBitmapTransformFlipVertical,
        5 => WICBitmapTransformOptions(
            WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0,
        ),
        6 => WICBitmapTransformRotate90,
        7 => WICBitmapTransformOptions(
            WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0,
        ),
        8 => WICBitmapTransformRotate270,
        _ => WICBitmapTransformRotate0,
    };
    let swaps = matches!(exif, 5 | 6 | 7 | 8);
    let (ow, oh) = if swaps { (h, w) } else { (w, h) };
    let (tw, th) = scaled_size(ow, oh);
    // Scale while still reading the native frame, then rotate the small
    // bitmap. A WIC scaler downstream of a flip rotator is pathologically slow.
    let (pre_w, pre_h) = if swaps { (th, tw) } else { (tw, th) };
    let mut source: IWICBitmapSource =
        WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &frame)?;
    if (pre_w, pre_h) != (w, h) {
        let scaler = f.CreateBitmapScaler()?;
        scaler.Initialize(&source, pre_w, pre_h, WICBitmapInterpolationModeHighQualityCubic)?;
        source = scaler.cast()?;
    }
    if transform != WICBitmapTransformRotate0 {
        let rot = f.CreateBitmapFlipRotator()?;
        rot.Initialize(&source, transform)?;
        source = rot.cast()?;
    }
    let mut data = vec![0; (tw * th * 4) as usize];
    source.CopyPixels(std::ptr::null(), tw * 4, &mut data)?;
    Ok(Pixels {
        w: tw,
        h: th,
        data,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LiveKey {
    cover: FileStamp,
    sidecar: Option<FileStamp>,
}

impl LiveKey {
    // Paired MOV files are detected alongside the cover, so their metadata is
    // part of the validity key as well.
    fn of(path: &Path, cover: FileStamp) -> Self {
        Self {
            cover,
            sidecar: FileStamp::of(&path.with_extension("MOV")).ok(),
        }
    }
}

struct LiveEntry {
    key: LiveKey,
    found: bool,
    last_use: u64,
}

struct LiveCache {
    entries: HashMap<PathBuf, LiveEntry>,
    clock: u64,
    limit: usize,
}

impl LiveCache {
    fn new(limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            limit,
        }
    }

    fn get(&mut self, path: &Path, key: &LiveKey) -> Option<bool> {
        let valid = self
            .entries
            .get(path)
            .is_some_and(|entry| entry.key == *key);
        if !valid {
            self.entries.remove(path);
            return None;
        }
        self.clock += 1;
        let entry = self.entries.get_mut(path)?;
        entry.last_use = self.clock;
        Some(entry.found)
    }

    fn insert(&mut self, path: PathBuf, key: LiveKey, found: bool) {
        if self.limit == 0 {
            return;
        }
        if !self.entries.contains_key(&path) && self.entries.len() >= self.limit {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(path, _)| path.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.clock += 1;
        self.entries.insert(
            path,
            LiveEntry {
                key,
                found,
                last_use: self.clock,
            },
        );
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

struct Session {
    gen: u64,
    order: Vec<PathBuf>,
    covers: HashMap<PathBuf, Option<Arc<Pixels>>>,
    live_done: HashSet<PathBuf>,
    cover_retry: HashMap<PathBuf, Instant>,
    live_retry: HashMap<PathBuf, Instant>,
}

impl Session {
    fn new(gen: u64, paths: Vec<PathBuf>) -> Self {
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        for path in paths {
            if seen.insert(path.clone()) {
                order.push(path);
            }
        }
        Self {
            gen,
            order,
            covers: HashMap::new(),
            live_done: HashSet::new(),
            cover_retry: HashMap::new(),
            live_retry: HashMap::new(),
        }
    }
}

fn visible_now(shared: &Arc<(Mutex<Plan>, Condvar)>, path: &Path) -> bool {
    let plan = lock_plan(shared);
    !plan.closed && plan.paths.iter().any(|p| p == path)
}

/// Send only if this generation and path are still current. The plan lock is
/// held across channel send so a newer request cannot race an obsolete reply.
fn deliver(
    shared: &Arc<(Mutex<Plan>, Condvar)>,
    results: &Sender<Reply>,
    handle: usize,
    gen: u64,
    path: &Path,
    pixels: Option<Arc<Pixels>>,
    live: bool,
    live_checked: bool,
) -> bool {
    let plan = lock_plan(shared);
    if plan.closed || plan.gen != gen || !plan.paths.iter().any(|p| p == path) {
        return false;
    }
    let reply = Reply {
        id: plan.id,
        path: path.to_path_buf(),
        pixels,
        live,
        live_checked,
    };
    if results.send(reply).is_err() {
        return false;
    }
    if handle != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(handle as _)), READY, WPARAM(0), LPARAM(0));
        }
    }
    true
}

fn run_loop(shared: Arc<(Mutex<Plan>, Condvar)>, results: Sender<Reply>, handle: usize) {
    let mut cache = ImageCache::new(CACHE_BUDGET);
    let mut live_cache = LiveCache::new(LIVE_CACHE_LIMIT);
    let mut session: Option<Session> = None;
    loop {
        let refresh = {
            let plan = lock_plan(&shared);
            if plan.closed {
                break;
            }
            session
                .as_ref()
                .is_none_or(|current| current.gen != plan.gen)
                .then(|| (plan.gen, plan.paths.clone()))
        };
        if let Some((gen, paths)) = refresh {
            session = Some(Session::new(gen, paths));
        }
        let current = session.as_mut().expect("session initialized");
        let now = Instant::now();

        // Highest priority: cover for any visible path that has not answered
        // in this generation yet.
        let next_cover = current
            .order
            .iter()
            .find(|path| {
                !current.covers.contains_key(*path)
                    && current
                        .cover_retry
                        .get(*path)
                        .is_none_or(|until| *until <= now)
            })
            .cloned();
        if let Some(path) = next_cover {
            let stamp = FileStamp::of(&path).ok();
            let cached = stamp
                .as_ref()
                .and_then(|stamp| cache.get(&path, Some(stamp)));
            if let Some(pixels) = cached {
                if deliver(
                    &shared,
                    &results,
                    handle,
                    current.gen,
                    &path,
                    Some(pixels.clone()),
                    false,
                    false,
                ) {
                    current.cover_retry.remove(&path);
                    current.covers.insert(path, Some(pixels));
                }
                continue;
            }
            let Some(stamp) = stamp else {
                if deliver(
                    &shared,
                    &results,
                    handle,
                    current.gen,
                    &path,
                    None,
                    false,
                    false,
                ) {
                    current.cover_retry.remove(&path);
                    current.covers.insert(path, None);
                }
                continue;
            };
            match unsafe { decode_thumbnail(&path) } {
                Ok(pixels) => {
                    let pixels = Arc::new(pixels);
                    let after = FileStamp::of(&path).ok();
                    if after.as_ref() == Some(&stamp) {
                        if visible_now(&shared, &path) {
                            current.cover_retry.remove(&path);
                            cache.insert(path, stamp, pixels);
                        }
                    } else if visible_now(&shared, &path) {
                        // The file changed while decoding. Defer this path instead
                        // of immediately re-decoding in a tight loop.
                        current
                            .cover_retry
                            .insert(path, Instant::now() + STAMP_RETRY_DELAY);
                    }
                    // Loop so the top refreshes the generation. If this path is
                    // still visible, the cache hit above sends it for the new id.
                }
                Err(_) => {
                    if deliver(
                        &shared,
                        &results,
                        handle,
                        current.gen,
                        &path,
                        None,
                        false,
                        false,
                    ) {
                        current.cover_retry.remove(&path);
                        current.covers.insert(path, None);
                    }
                }
            }
            continue;
        }

        // Lower priority: identify live photos only after every visible cover
        // has been answered or cached.
        let next_live = current
            .order
            .iter()
            .find(|path| {
                matches!(current.covers.get(*path), Some(Some(_)))
                    && !current.live_done.contains(*path)
                    && current
                        .live_retry
                        .get(*path)
                        .is_none_or(|until| *until <= now)
            })
            .cloned();
        if let Some(path) = next_live {
            let Some(cover_stamp) = FileStamp::of(&path).ok() else {
                current.live_retry.remove(&path);
                current.live_done.insert(path);
                continue;
            };
            let key = LiveKey::of(&path, cover_stamp);
            if let Some(found) = live_cache.get(&path, &key) {
                current.live_retry.remove(&path);
                let pixels = current.covers.get(&path).cloned().flatten();
                if deliver(
                    &shared,
                    &results,
                    handle,
                    current.gen,
                    &path,
                    pixels,
                    found,
                    true,
                ) {
                    current.live_done.insert(path);
                }
                continue;
            }
            let found = motion::detect(&path).is_some();
            let after = FileStamp::of(&path)
                .ok()
                .map(|cover| LiveKey::of(&path, cover));
            if after.as_ref() == Some(&key) {
                if visible_now(&shared, &path) {
                    current.live_retry.remove(&path);
                    live_cache.insert(path.clone(), key, found);
                    let pixels = current.covers.get(&path).cloned().flatten();
                    if deliver(
                        &shared,
                        &results,
                        handle,
                        current.gen,
                        &path,
                        pixels,
                        found,
                        true,
                    ) {
                        current.live_done.insert(path);
                    }
                }
            } else if visible_now(&shared, &path) {
                current
                    .live_retry
                    .insert(path, Instant::now() + STAMP_RETRY_DELAY);
            }
            continue;
        }

        let next_retry = current
            .order
            .iter()
            .filter_map(|path| {
                let cover = (!current.covers.contains_key(path))
                    .then(|| current.cover_retry.get(path).copied())
                    .flatten();
                let live = (matches!(current.covers.get(path), Some(Some(_)))
                    && !current.live_done.contains(path))
                .then(|| current.live_retry.get(path).copied())
                .flatten();
                match (cover, live) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }
            })
            .min();
        let plan = lock_plan(&shared);
        if plan.closed || plan.gen != current.gen {
            continue;
        }
        match next_retry {
            Some(deadline) => {
                let timeout = deadline.saturating_duration_since(Instant::now());
                drop(
                    shared
                        .1
                        .wait_timeout(plan, timeout)
                        .unwrap_or_else(|e| e.into_inner()),
                );
            }
            None => {
                drop(shared.1.wait(plan).unwrap_or_else(|e| e.into_inner()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{Duration, Instant},
    };

    const JPEG: &[u8] = include_bytes!("../tests/fixtures/pattern.jpg");
    const VIDEO: &[u8] = include_bytes!("../tests/fixtures/sdr_avc.mp4");

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "neolinks-thumbs-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait_for(
        worker: &Worker,
        timeout: Duration,
        mut done: impl FnMut(&[Reply]) -> bool,
    ) -> Vec<Reply> {
        let deadline = Instant::now() + timeout;
        let mut replies = Vec::new();
        loop {
            replies.extend(worker.drain());
            if done(&replies) || Instant::now() >= deadline {
                return replies;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn scales_long_edge_proportionally_without_upscaling() {
        assert_eq!(scaled_size(1024, 968), (192, 182));
        assert_eq!(scaled_size(968, 1024), (182, 192));
        assert_eq!(scaled_size(100, 50), (100, 50));
        assert_eq!(scaled_size(192, 100), (192, 100));
        assert_eq!(scaled_size(193, 100), (192, 99));
        assert_eq!(scaled_size(16384, 1), (192, 1));
        assert_eq!(scaled_size(1, 16384), (1, 192));
    }

    #[test]
    fn decodes_thumbnail_at_scaled_size_and_keeps_exif_orientation() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        }
        let thumb = unsafe { decode_thumbnail(Path::new("tests/fixtures/pattern.jpg")) }
            .unwrap();
        assert_eq!((thumb.w, thumb.h), (192, 182));
        assert_eq!(thumb.data.len(), 192 * 182 * 4);

        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1, 0, 34];
        bytes.extend_from_slice(b"Exif\0\0II");
        bytes.extend_from_slice(&[
            42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ]);
        bytes.extend_from_slice(&JPEG[2..]);
        let dir = temp_dir("exif");
        let path = dir.join("竖拍 1.jpg");
        fs::write(&path, bytes).unwrap();
        let rotated = unsafe { decode_thumbnail(&path) }.unwrap();
        assert_eq!((rotated.w, rotated.h), (182, 192));
        assert_eq!(rotated.data.len(), 182 * 192 * 4);
        let _ = fs::remove_dir_all(dir);
        unsafe {
            CoUninitialize();
        }
    }

    #[test]
    fn sends_cover_first_then_live_and_none_on_failure() {
        let dir = temp_dir("worker");
        let live_path = dir.join("photo.jpg");
        fs::write(&live_path, JPEG).unwrap();
        fs::write(live_path.with_extension("MOV"), VIDEO).unwrap();
        let bad_path = dir.join("broken.jpg");
        fs::write(&bad_path, b"not an image").unwrap();

        let worker = Worker::new(HWND(std::ptr::null_mut()));
        worker.request(1, vec![live_path.clone(), bad_path.clone()]);
        let replies = wait_for(&worker, Duration::from_secs(10), |replies| {
            replies.iter().any(|reply| reply.live)
                && replies.iter().filter(|reply| !reply.live).count() >= 2
        });
        drop(worker);
        let _ = fs::remove_dir_all(dir);

        let cover = replies
            .iter()
            .find(|reply| reply.path == live_path && !reply.live && !reply.live_checked)
            .expect("cover reply");
        assert_eq!(cover.id, 1);
        let pixels = cover.pixels.as_ref().expect("cover pixels");
        assert_eq!((pixels.w, pixels.h), (192, 182));

        let failed = replies
            .iter()
            .find(|reply| reply.path == bad_path && !reply.live)
            .expect("failure reply");
        assert_eq!(failed.id, 1);
        assert!(failed.pixels.is_none());

        let live = replies
            .iter()
            .find(|reply| reply.path == live_path && reply.live)
            .expect("live reply");
        assert_eq!(live.id, 1);
        assert!(live.live_checked);
        assert!(live
            .pixels
            .as_ref()
            .is_some_and(|pixels| (pixels.w, pixels.h) == (192, 182)));

        let cover_index = replies
            .iter()
            .position(|reply| reply.path == live_path && !reply.live && !reply.live_checked)
            .unwrap();
        let live_index = replies
            .iter()
            .position(|reply| reply.path == live_path && reply.live)
            .unwrap();
        assert!(cover_index < live_index);
    }

    #[test]
    fn reuses_cached_cover_across_generations_and_cancels_empty_set() {
        let dir = temp_dir("reuse");
        let path = dir.join("plain.jpg");
        fs::write(&path, JPEG).unwrap();
        let worker = Worker::new(HWND(std::ptr::null_mut()));

        worker.request(7, vec![path.clone()]);
        let first = wait_for(&worker, Duration::from_secs(10), |replies| {
            replies.iter().any(|reply| reply.id == 7 && !reply.live)
        });
        let first = first
            .into_iter()
            .find(|reply| reply.id == 7 && !reply.live)
            .expect("first cover");
        let first_pixels = first.pixels.expect("first pixels");

        worker.request(8, vec![path.clone()]);
        let second = wait_for(&worker, Duration::from_secs(10), |replies| {
            replies.iter().any(|reply| reply.id == 8 && !reply.live)
        });
        let second = second
            .into_iter()
            .find(|reply| reply.id == 8 && !reply.live)
            .expect("second cover");
        let second_pixels = second.pixels.expect("second pixels");
        assert!(Arc::ptr_eq(&first_pixels, &second_pixels));

        worker.request(9, Vec::new());
        thread::sleep(Duration::from_millis(30));
        assert!(worker.drain().iter().all(|reply| reply.id != 9));

        drop(worker);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reports_confirmed_non_live_probe_without_cover_ambiguity() {
        let dir = temp_dir("negative-probe");
        let path = dir.join("plain.jpg");
        fs::write(&path, JPEG).unwrap();
        let worker = Worker::new(HWND(std::ptr::null_mut()));
        worker.request(4, vec![path.clone()]);
        let replies = wait_for(&worker, Duration::from_secs(10), |replies| {
            replies
                .iter()
                .any(|reply| reply.id == 4 && !reply.live && reply.live_checked)
        });
        drop(worker);
        let _ = fs::remove_dir_all(dir);
        let cover_index = replies
            .iter()
            .position(|reply| {
                reply.id == 4 && reply.path == path && !reply.live && !reply.live_checked
            })
            .expect("cover reply before probe");
        let cover = &replies[cover_index];
        let cover_pixels = cover.pixels.clone().expect("cover pixels");
        let probe = replies
            .iter()
            .enumerate()
            .find(|(_, reply)| {
                reply.id == 4
                    && reply.path == path
                    && !reply.live
                    && reply.live_checked
                    && reply.pixels.is_some()
            })
            .expect("negative probe reply");
        assert!(probe.0 > cover_index);
        assert!(Arc::ptr_eq(
            &cover_pixels,
            probe.1.pixels.as_ref().unwrap()
        ));
    }

    #[test]
    fn live_cache_is_bounded_and_tracks_paired_mov_state() {
        let dir = temp_dir("live-cache");
        let path = dir.join("cover.jpg");
        fs::write(&path, JPEG).unwrap();
        let cover = FileStamp::of(&path).unwrap();
        let no_sidecar = LiveKey::of(&path, cover.clone());
        assert!(no_sidecar.sidecar.is_none());

        let mut cache = LiveCache::new(4);
        cache.insert(path.clone(), no_sidecar.clone(), false);
        assert_eq!(cache.get(&path, &no_sidecar), Some(false));

        let mov = path.with_extension("MOV");
        fs::write(&mov, b"movie").unwrap();
        let with_sidecar = LiveKey::of(&path, cover.clone());
        assert!(with_sidecar.sidecar.is_some());
        assert_ne!(with_sidecar, no_sidecar);
        assert_eq!(cache.get(&path, &with_sidecar), None);

        for i in 0..10 {
            cache.insert(PathBuf::from(format!("item-{i}")), no_sidecar.clone(), i % 2 == 0);
        }
        assert_eq!(cache.len(), 4);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn paired_mov_add_and_remove_invalidates_live_state() {
        let dir = temp_dir("paired");
        let path = dir.join("pair.jpg");
        let mov = path.with_extension("MOV");
        fs::write(&path, JPEG).unwrap();
        let worker = Worker::new(HWND(std::ptr::null_mut()));

        worker.request(1, vec![path.clone()]);
        let first = wait_for(&worker, Duration::from_secs(5), |replies| {
            replies.iter().any(|reply| reply.id == 1 && !reply.live)
        });
        assert!(first.iter().any(|reply| reply.id == 1 && !reply.live));

        fs::write(&mov, VIDEO).unwrap();
        worker.request(2, vec![path.clone()]);
        let with_mov = wait_for(&worker, Duration::from_secs(5), |replies| {
            replies
                .iter()
                .any(|reply| reply.id == 2 && reply.live && reply.live_checked)
        });
        assert!(with_mov.iter().any(|reply| reply.id == 2
            && reply.live
            && reply.live_checked
            && reply.pixels.is_some()));

        fs::remove_file(&mov).unwrap();
        worker.request(3, vec![path.clone()]);
        let without_mov = wait_for(&worker, Duration::from_secs(5), |replies| {
            replies
                .iter()
                .any(|reply| reply.id == 3 && !reply.live && reply.live_checked)
        });
        assert!(without_mov.iter().any(|reply| reply.id == 3
            && !reply.live
            && reply.live_checked
            && reply.pixels.is_some()));
        thread::sleep(Duration::from_millis(300));
        assert!(worker
            .drain()
            .iter()
            .all(|reply| reply.id != 3 || (!reply.live && reply.live_checked)));

        drop(worker);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn newer_request_discards_queued_stale_replies() {
        let dir = temp_dir("stale");
        let path = dir.join("plain.jpg");
        fs::write(&path, JPEG).unwrap();
        let worker = Worker::new(HWND(std::ptr::null_mut()));

        worker.request(10, vec![path.clone()]);
        thread::sleep(Duration::from_millis(100));
        worker.request(11, vec![path.clone()]);
        let replies = wait_for(&worker, Duration::from_secs(5), |replies| {
            replies.iter().any(|reply| reply.id == 11 && !reply.live)
        });
        assert!(replies.iter().all(|reply| reply.id == 11));
        assert!(replies
            .iter()
            .any(|reply| reply.id == 11 && !reply.live && reply.pixels.is_some()));

        drop(worker);
        let _ = fs::remove_dir_all(dir);
    }
}
