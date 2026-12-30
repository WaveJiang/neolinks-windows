use crate::{
    cache::{FileStamp, ImageCache},
    strings::*,
};
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{channel, Receiver, Sender},
        Arc, Mutex, MutexGuard,
    },
    thread,
};
use windows::{
    core::{w, Interface, Result, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Imaging::*,
        System::Com::{StructuredStorage::*, *},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};

const FORMATS: &str = "jpg;jpeg;jfif;png;bmp;gif;tiff;tif;ico;webp;heic;heif;avif";
const CACHE_BUDGET: usize = 256 * 1024 * 1024;
const PREFETCH_LIMIT: u64 = (CACHE_BUDGET / 3) as u64;
pub const READY: u32 = WM_APP + 1;

#[path = "thumbnails.rs"]
pub mod thumbnails;

pub unsafe fn choose(
    hwnd: HWND,
    lang: usize,
    initial: Option<&Path>,
    folder: bool,
) -> Result<Vec<PathBuf>> {
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    let options =
        dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_DONTADDTORECENT;
    if folder {
        dialog.SetOptions(options | FOS_PICKFOLDERS)?;
        dialog.SetTitle(&HSTRING::from(OPEN_FOLDER[lang]))?;
    } else {
        dialog.SetOptions(options | FOS_FILEMUSTEXIST | FOS_ALLOWMULTISELECT)?;
        let pattern = HSTRING::from(format!("*.{}", FORMATS.replace(';', ";*.")));
        let images = HSTRING::from(IMAGES[lang]);
        let all = HSTRING::from(ALL[lang]);
        dialog.SetFileTypes(&[
            Common::COMDLG_FILTERSPEC {
                pszName: PCWSTR(images.as_ptr()),
                pszSpec: PCWSTR(pattern.as_ptr()),
            },
            Common::COMDLG_FILTERSPEC {
                pszName: PCWSTR(all.as_ptr()),
                pszSpec: w!("*.*"),
            },
        ])?;
    }
    if let Some(dir) = initial {
        let item: Result<IShellItem> =
            SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None);
        if let Ok(item) = item {
            let _ = dialog.SetFolder(&item);
        }
    }
    dialog.Show(Some(hwnd))?;
    let items = dialog.GetResults()?;
    let mut paths = Vec::new();
    for i in 0..items.GetCount()? {
        let path = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
        paths.push(PathBuf::from(OsString::from_wide(path.as_wide())));
        CoTaskMemFree(Some(path.0.cast()));
    }
    Ok(paths)
}

pub unsafe fn dropped(drop: HDROP) -> Vec<PathBuf> {
    let count = DragQueryFileW(drop, u32::MAX, None);
    let mut paths = Vec::new();
    for i in 0..count {
        let mut path = vec![0; DragQueryFileW(drop, i, None) as usize + 1];
        let len = DragQueryFileW(drop, i, Some(&mut path));
        if len > 0 {
            paths.push(OsString::from_wide(&path[..len as usize]).into());
        }
    }
    DragFinish(drop);
    paths
}

pub fn supported(p: &Path) -> bool {
    p.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|e| FORMATS.split(';').any(|f| f.eq_ignore_ascii_case(e)))
}

pub fn neighbors(files: &[PathBuf], index: usize) -> Vec<PathBuf> {
    let count = files.len();
    if count <= 1 || index >= count {
        return Vec::new();
    }
    let current = &files[index];
    let mut targets = Vec::with_capacity(2);
    // Next first because forward navigation is the common direction.
    for offset in [1, count - 1] {
        let candidate = &files[(index + offset) % count];
        if candidate != current && !targets.contains(candidate) {
            targets.push(candidate.clone());
        }
    }
    targets
}

pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

unsafe fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
    let Ok(reader) = frame.GetMetadataQueryReader() else {
        return 1;
    };
    for key in [w!("/app1/ifd/{ushort=274}"), w!("/ifd/{ushort=274}")] {
        let mut value = PROPVARIANT::default();
        if reader.GetMetadataByName(key, &mut value).is_ok() {
            let n = PropVariantToUInt16(&value).unwrap_or(1);
            let _ = PropVariantClear(&mut value);
            return n;
        }
    }
    1
}

pub(crate) unsafe fn factory() -> Result<IWICImagingFactory> {
    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
}

pub unsafe fn logo() -> Result<IWICBitmapSource> {
    brand_bitmap(include_bytes!("../assets/neolinks-icon.png"))
}

pub unsafe fn wordmark() -> Result<IWICBitmapSource> {
    brand_bitmap(include_bytes!("../assets/neolinks-wordmark.png"))
}

unsafe fn brand_bitmap(bytes: &[u8]) -> Result<IWICBitmapSource> {
    let f = factory()?;
    let stream = f.CreateStream()?;
    stream.InitializeFromMemory(bytes)?;
    let decoder =
        f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)?;
    WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &decoder.GetFrame(0)?)
}

fn srgb_profile_path() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
    let path =
        PathBuf::from(root).join(r"System32\spool\drivers\color\sRGB Color Space Profile.icm");
    path.is_file().then_some(path)
}

pub(crate) unsafe fn srgb_context(f: &IWICImagingFactory) -> Result<IWICColorContext> {
    let ctx = f.CreateColorContext()?;
    if let Some(path) = srgb_profile_path() {
        if ctx
            .InitializeFromFilename(&HSTRING::from(path.as_os_str()))
            .is_ok()
        {
            return Ok(ctx);
        }
    }
    ctx.InitializeFromExifColorSpace(1)?;
    Ok(ctx)
}

/// Applies an embedded ICC profile to sRGB (32bpp BGRA) when present. Returns
/// `None` on untagged/sRGB-less sources or any profile error so the caller can
/// keep its standard fast conversion path.
pub(crate) unsafe fn icc_to_srgb(
    f: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    source: &IWICBitmapSource,
) -> Result<Option<IWICBitmapSource>> {
    let mut contexts: Vec<Option<IWICColorContext>> = vec![None; 8];
    let mut count = 0u32;
    if frame.GetColorContexts(&mut contexts, &mut count).is_err() || count == 0 {
        return Ok(None);
    }
    let Some(src_ctx) = contexts
        .into_iter()
        .flatten()
        .find(|ctx| ctx.GetType().is_ok_and(|t| t == WICColorContextProfile))
    else {
        return Ok(None);
    };
    let dst_ctx = srgb_context(f)?;
    let Ok(input) = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, source) else {
        return Ok(None);
    };
    let Ok(transform) = f.CreateColorTransformer() else {
        return Ok(None);
    };
    if transform
        .Initialize(&input, &src_ctx, &dst_ctx, &GUID_WICPixelFormat32bppBGRA)
        .is_err()
    {
        return Ok(None);
    }
    let Ok(result) = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &transform) else {
        return Ok(None);
    };
    Ok(Some(result))
}

unsafe fn to_srgb_pbgra(
    f: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
) -> Result<IWICBitmapSource> {
    let native: IWICBitmapSource = frame.cast()?;
    if let Ok(Some(converted)) = icc_to_srgb(f, frame, &native) {
        return Ok(converted);
    }
    WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &native)
}

unsafe fn decode(path: &Path, max_bytes: Option<u64>) -> Result<Pixels> {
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
    let gif_size = crate::gif::dimensions(&decoder);
    if let Some(size) = gif_size {
        (w, h) = size;
    }
    if w == 0 || h == 0 || w.max(h) > 16384 || u64::from(w) * u64::from(h) > 100_000_000 {
        return Err(E_INVALIDARG.into());
    }
    if max_bytes.is_some_and(|limit| u64::from(w) * u64::from(h) * 4 > limit) {
        return Err(E_INVALIDARG.into());
    }
    if let Some(size) = gif_size {
        return crate::gif::cover(&frame, size);
    }
    let transform = match orientation(&frame) {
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
    let mut source = to_srgb_pbgra(&f, &frame)?;
    if transform != WICBitmapTransformRotate0 {
        let rot = f.CreateBitmapFlipRotator()?;
        rot.Initialize(&source, transform)?;
        source = rot.cast()?;
        source.GetSize(&mut w, &mut h)?;
    }
    let mut data = vec![0; (w * h * 4) as usize];
    source.CopyPixels(std::ptr::null(), w * 4, &mut data)?;
    Ok(Pixels { w, h, data })
}

pub struct Request {
    pub id: u64,
    pub path: PathBuf,
}
pub enum Reply {
    Image(u64, Option<Arc<Pixels>>),
    Live(u64, crate::motion::Clip, crate::motion::VideoInfo),
}

struct Prefetch {
    id: u64,
    paths: Vec<PathBuf>,
}
struct MotionJob {
    id: u64,
    path: PathBuf,
}
#[derive(Default)]
struct Latest(AtomicU64);

impl Latest {
    fn set(&self, id: u64) {
        self.0.store(id, Ordering::Release);
    }
    fn is_current(&self, id: u64) -> bool {
        self.0.load(Ordering::Acquire) == id
    }
}

pub struct Photos {
    pub replies: Receiver<Reply>,
    jobs: Sender<Request>,
    prefetch_jobs: Sender<Prefetch>,
    latest: Arc<Latest>,
}

impl Photos {
    pub fn send(&self, request: Request) -> bool {
        self.latest.set(request.id);
        self.jobs.send(request).is_ok()
    }
    pub fn prefetch(&self, id: u64, paths: Vec<PathBuf>) {
        if !paths.is_empty() && self.latest.is_current(id) {
            let _ = self.prefetch_jobs.send(Prefetch { id, paths });
        }
    }
}

fn collapse<T>(mut current: T, rx: &Receiver<T>) -> T {
    while let Ok(newer) = rx.try_recv() {
        current = newer;
    }
    current
}

fn cache_guard(cache: &Arc<Mutex<ImageCache>>) -> MutexGuard<'_, ImageCache> {
    cache.lock().unwrap_or_else(|e| e.into_inner())
}

fn notify(results: &Sender<Reply>, handle: usize, reply: Reply) -> bool {
    results.send(reply).is_ok()
        && unsafe { PostMessageW(Some(HWND(handle as _)), READY, WPARAM(0), LPARAM(0)) }.is_ok()
}

unsafe fn decode_for_current(
    path: &Path,
    id: u64,
    cache: &Arc<Mutex<ImageCache>>,
    latest: &Latest,
) -> Option<Arc<Pixels>> {
    let before = FileStamp::of(path).ok()?;
    let pixels = Arc::new(decode(path, None).ok()?);
    if !latest.is_current(id) {
        return None;
    }
    if let Ok(after) = FileStamp::of(path) {
        if after == before && latest.is_current(id) {
            cache_guard(cache).insert(path.to_path_buf(), after, pixels.clone());
        }
    }
    Some(pixels)
}

unsafe fn prefetch_one(path: &Path, id: u64, cache: &Arc<Mutex<ImageCache>>, latest: &Latest) {
    if !latest.is_current(id) {
        return;
    }
    let before = match FileStamp::of(path) {
        Ok(stamp) => stamp,
        Err(_) => {
            cache_guard(cache).get(path, None);
            return;
        }
    };
    let cached = {
        let mut guard = cache_guard(cache);
        guard.get(path, Some(&before)).is_some()
    };
    if cached {
        return;
    }
    let Ok(pixels) = decode(path, Some(PREFETCH_LIMIT)) else {
        return;
    };
    if !latest.is_current(id) {
        return;
    }
    let Ok(after) = FileStamp::of(path) else {
        return;
    };
    if after != before {
        return;
    }
    cache_guard(cache).insert(path.to_path_buf(), after, Arc::new(pixels));
}

// COM objects stay on the decoding threads. Only owned pixels cross to the UI.
// Current images run on their own thread, ahead of prefetching and never waiting
// for motion detection or directory scanning.
pub fn worker(hwnd: HWND) -> Photos {
    let (jobs, job_rx) = channel::<Request>();
    let (prefetch_jobs, prefetch_rx) = channel::<Prefetch>();
    let (results, replies) = channel::<Reply>();
    let (motion_jobs, motion_rx) = channel::<MotionJob>();
    let cache = Arc::new(Mutex::new(ImageCache::new(CACHE_BUDGET)));
    let latest = Arc::new(Latest::default());
    let handle = hwnd.0 as usize;

    {
        let latest = latest.clone();
        let results = results.clone();
        thread::spawn(move || {
            while let Ok(job) = motion_rx.recv() {
                let job = collapse(job, &motion_rx);
                if !latest.is_current(job.id) {
                    continue;
                }
                let Some(clip) = crate::motion::detect(&job.path) else {
                    continue;
                };
                if !latest.is_current(job.id) {
                    continue;
                }
                let details = clip.video_info();
                if latest.is_current(job.id)
                    && !notify(&results, handle, Reply::Live(job.id, clip, details))
                {
                    break;
                }
            }
        });
    }

    {
        let cache = cache.clone();
        let latest = latest.clone();
        thread::spawn(move || unsafe {
            let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            while let Ok(job) = prefetch_rx.recv() {
                let job = collapse(job, &prefetch_rx);
                if !latest.is_current(job.id) {
                    continue;
                }
                for path in job.paths {
                    if !latest.is_current(job.id) {
                        break;
                    }
                    prefetch_one(&path, job.id, &cache, &latest);
                }
            }
            if initialized {
                CoUninitialize();
            }
        });
    }

    {
        let cache = cache.clone();
        let latest = latest.clone();
        let results = results.clone();
        thread::spawn(move || unsafe {
            let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            while let Ok(job) = job_rx.recv() {
                let job = collapse(job, &job_rx);
                if !latest.is_current(job.id) {
                    continue;
                }
                let stamp = FileStamp::of(&job.path).ok();
                let cached = {
                    let mut guard = cache_guard(&cache);
                    guard.get(&job.path, stamp.as_ref())
                };
                let pixels = match cached {
                    Some(pixels) => Some(pixels),
                    None => decode_for_current(&job.path, job.id, &cache, &latest),
                };
                if !latest.is_current(job.id) {
                    continue;
                }
                match pixels {
                    Some(pixels) => {
                        if !notify(&results, handle, Reply::Image(job.id, Some(pixels))) {
                            break;
                        }
                        if latest.is_current(job.id) {
                            let _ = motion_jobs.send(MotionJob {
                                id: job.id,
                                path: job.path,
                            });
                        }
                    }
                    None => {
                        if !notify(&results, handle, Reply::Image(job.id, None)) {
                            break;
                        }
                    }
                }
            }
            if initialized {
                CoUninitialize();
            }
        });
    }

    Photos {
        replies,
        jobs,
        prefetch_jobs,
        latest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    #[test]
    fn shell_drop_reads_every_unicode_path_in_order() {
        use windows::Win32::System::Memory::*;
        let names = [
            r"D:\测试 文件夹",
            r"D:\其他\多图.jpg",
            r"D:\其他\第三张.png",
        ];
        let list: Vec<u16> = names
            .iter()
            .flat_map(|s| s.encode_utf16().chain([0]))
            .chain([0])
            .collect();
        unsafe {
            let offset = size_of::<DROPFILES>();
            let mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, offset + list.len() * 2).unwrap();
            let ptr = GlobalLock(mem).cast::<u8>();
            assert!(!ptr.is_null());
            ptr.cast::<DROPFILES>().write_unaligned(DROPFILES {
                pFiles: offset as u32,
                fWide: true.into(),
                ..Default::default()
            });
            std::ptr::copy_nonoverlapping(list.as_ptr(), ptr.add(offset).cast(), list.len());
            let _ = GlobalUnlock(mem);
            assert_eq!(dropped(HDROP(mem.0)), names.map(PathBuf::from));
        }
    }
    #[test]
    fn official_brand_assets_decode_with_transparent_artwork() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let mut w = 0;
            let mut h = 0;
            logo().unwrap().GetSize(&mut w, &mut h).unwrap();
            assert_eq!((w, h), (210, 210));
            wordmark().unwrap().GetSize(&mut w, &mut h).unwrap();
            assert_eq!((w, h), (1200, 288));
            CoUninitialize();
        }
    }

    #[test]
    fn decode_and_reject() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let p = decode(Path::new("tests/fixtures/pattern.jpg"), None).unwrap();
            assert_eq!((p.w, p.h), (1024, 968));
            let png = decode(Path::new("assets/neolinks-icon.png"), None).unwrap();
            assert!(png.data.as_chunks::<4>().0.iter().any(|px| px[3] == 0));
            assert!(decode(Path::new("Cargo.toml"), None).is_err());
            CoUninitialize();
        }
    }

    #[test]
    fn prefetch_skips_above_one_third_of_cache_budget() {
        let allowed = u64::from(4096u32) * 5461 * 4;
        let rejected = u64::from(4096u32) * 5462 * 4;
        assert!(allowed <= PREFETCH_LIMIT);
        assert!(rejected > PREFETCH_LIMIT);
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let path = Path::new("tests/fixtures/pattern.jpg");
            let bytes = 1024 * 968 * 4;
            assert!(bytes <= PREFETCH_LIMIT);
            let exact = decode(path, Some(bytes));
            let below = decode(path, Some(bytes - 1));
            let current = decode(path, None);
            CoUninitialize();
            let exact = exact.unwrap();
            assert_eq!((exact.w, exact.h), (1024, 968));
            assert!(below.is_err());
            assert!(current.is_ok());
        }
    }

    #[test]
    fn honors_camera_orientation_and_releases_file() {
        // Prepend an EXIF APP1 segment with one short IFD entry (orientation 6).
        let jpeg = include_bytes!("../tests/fixtures/pattern.jpg");
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1, 0, 34];
        bytes.extend_from_slice(b"Exif\0\0II");
        bytes.extend_from_slice(&[
            42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
        ]);
        bytes.extend_from_slice(&jpeg[2..]);
        let dir = std::env::temp_dir().join(format!("neolinks-exif-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("竖拍 1.jpg");
        std::fs::write(&path, bytes).unwrap();
        let result = unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let result = decode(&path, None);
            CoUninitialize();
            result
        };
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
        let image = result.unwrap();
        assert_eq!((image.w, image.h), (968, 1024));
    }

    #[test]
    fn neighbors_wrap_and_deduplicate() {
        let paths: Vec<_> = ["a", "b", "c"].into_iter().map(PathBuf::from).collect();
        assert_eq!(
            neighbors(&paths, 0),
            vec![paths[1].clone(), paths[2].clone()]
        );
        assert_eq!(
            neighbors(&paths, 1),
            vec![paths[2].clone(), paths[0].clone()]
        );
        let two = vec![paths[0].clone(), paths[1].clone()];
        assert_eq!(neighbors(&two, 0), vec![paths[1].clone()]);
        assert!(neighbors(&paths[..1], 0).is_empty());
        assert!(neighbors(&paths, 3).is_empty());
    }

    #[test]
    fn newest_generation_wins_and_older_jobs_are_stale() {
        let (tx, rx) = channel();
        for id in 1..=3 {
            tx.send(id).unwrap();
        }
        let first = rx.recv().unwrap();
        let latest = Latest::default();
        latest.set(3);
        let current = collapse(first, &rx);
        assert_eq!(current, 3);
        assert!(!latest.is_current(first));
        assert!(latest.is_current(current));
        assert_eq!(collapse(9, &rx), 9);
    }

    #[test]
    fn prefetch_only_accepts_current_generation() {
        let (jobs, _job_rx) = channel();
        let (prefetch_jobs, prefetch_rx) = channel();
        let (_results, replies) = channel();
        let latest = Arc::new(Latest::default());
        latest.set(2);
        let photos = Photos {
            replies,
            jobs,
            prefetch_jobs,
            latest,
        };
        photos.prefetch(1, vec![PathBuf::from("old.jpg")]);
        assert!(prefetch_rx.try_recv().is_err());
        photos.prefetch(2, vec![PathBuf::from("next.jpg")]);
        assert_eq!(prefetch_rx.try_recv().unwrap().id, 2);
    }

    #[test]
    fn color_transform_pipeline_matches_srgb_reference() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let f = factory().unwrap();
            let decoder = f
                .CreateDecoderFromFilename(
                    &HSTRING::from("tests/fixtures/pattern.jpg"),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .unwrap();
            let frame = decoder.GetFrame(0).unwrap();
            let native: IWICBitmapSource = frame.cast().unwrap();
            let bgr = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &native).unwrap();
            let dst = srgb_context(&f).unwrap();
            let transform = f.CreateColorTransformer().unwrap();
            transform
                .Initialize(&bgr, &dst, &dst, &GUID_WICPixelFormat32bppBGRA)
                .unwrap();
            let transformed =
                WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &transform).unwrap();
            let mut data = vec![0u8; 1024 * 968 * 4];
            transformed
                .CopyPixels(std::ptr::null(), 1024 * 4, &mut data)
                .unwrap();
            let pbgra = to_srgb_pbgra(&f, &frame).unwrap();
            let mut out = vec![0u8; 1024 * 968 * 4];
            pbgra
                .CopyPixels(std::ptr::null(), 1024 * 4, &mut out)
                .unwrap();
            assert_eq!(data, out);
            CoUninitialize();
        }
    }
}
