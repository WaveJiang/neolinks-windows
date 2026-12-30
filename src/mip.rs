//! Downscale mip pyramid for large photographs.
//!
//! Drawing a 24–60 MP photo straight from full resolution into a ~1–2k window
//! with bilinear filtering samples only a 2x2 texel neighborhood, causing
//! moire and detail loss. Prebuilding 1/2, 1/4… levels with WIC's area filter
//! keeps texture density near 1 texel per screen pixel.
use crate::photos::{factory, Pixels};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{channel, Receiver, Sender},
        Arc,
    },
    thread,
};
use windows::{
    core::Interface,
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        Graphics::Imaging::{
            GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, WICBitmapInterpolationModeFant,
            WICConvertBitmapSource,
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
};

pub const MIP_READY: u32 = WM_APP + 22;
const MIN_BASE_EDGE: u32 = 2000;
const MIN_LEVEL_EDGE: u32 = 128;
const MAX_LEVELS: usize = 5;

pub(crate) fn scaled_dim(value: u32) -> u32 {
    (value / 2).max(1)
}

/// Pure mip-level choice. Returns `None` for the full-resolution base texture,
/// or `Some(i)` for `mips[i]`. Picks the level whose texel density is closest
/// to 1 texel per display pixel.
pub fn select_mip(
    base: (u32, u32),
    mips: &[(u32, u32)],
    dest_w: f32,
    dest_h: f32,
) -> Option<usize> {
    if dest_w <= 0. || dest_h <= 0. {
        return None;
    }
    let score = |(w, h): (u32, u32)| {
        let density = (w as f32 / dest_w).min(h as f32 / dest_h);
        (density.max(1e-4).ln()).abs()
    };
    let mut best: (Option<usize>, f32) = (None, score(base));
    for (index, &dims) in mips.iter().enumerate() {
        let s = score(dims);
        // Prefer mips on near-ties so the sharper texture wins.
        if s <= best.1 + 0.05 {
            best = (Some(index), s);
        }
    }
    best.0
}

/// Pure validity rule for using mip levels: they must belong to the exact
/// `image_serial` whose pixels are currently uploaded in the base texture, and
/// static-image drawing must be active (not GIF frames or Live video frames).
pub fn mip_serial_valid(
    mip_serial: Option<u64>,
    texture_serial: u64,
    model_serial: u64,
    shown: bool,
    gif_animated: bool,
    live_frame: bool,
) -> bool {
    shown
        && !gif_animated
        && !live_frame
        && texture_serial == model_serial
        && mip_serial == Some(texture_serial)
}

pub fn build_mips(cancel: &AtomicU64, token: u64, pixels: &Pixels) -> Vec<Arc<Pixels>> {
    if pixels.w.max(pixels.h) < MIN_BASE_EDGE || cancel.load(Ordering::Acquire) != token {
        return Vec::new();
    }
    let Ok(f) = (unsafe { factory() }) else {
        return Vec::new();
    };
    let mut w = pixels.w;
    let mut h = pixels.h;
    let mut dims: Vec<(u32, u32)> = Vec::new();
    for _ in 0..MAX_LEVELS {
        let tw = scaled_dim(w);
        let th = scaled_dim(h);
        if tw.min(th) < MIN_LEVEL_EDGE {
            break;
        }
        dims.push((tw, th));
        w = tw;
        h = th;
    }
    if dims.is_empty() {
        return Vec::new();
    }
    let Ok(input) = (unsafe {
        f.CreateBitmapFromMemory(
            pixels.w,
            pixels.h,
            &GUID_WICPixelFormat32bppPBGRA,
            pixels.w * 4,
            &pixels.data,
        )
    }) else {
        return Vec::new();
    };
    let Ok(mut source) = input.cast::<IWICBitmapSource>() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(dims.len());
    for (tw, th) in dims {
        if cancel.load(Ordering::Acquire) != token {
            break;
        }
        let Ok(scaler) = (unsafe { f.CreateBitmapScaler() }) else {
            break;
        };
        if unsafe { scaler.Initialize(&source, tw, th, WICBitmapInterpolationModeFant) }.is_err() {
            break;
        }
        let Ok(bgra) = (unsafe { WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &scaler) })
        else {
            break;
        };
        let mut data = vec![0u8; (tw * th * 4) as usize];
        if unsafe { bgra.CopyPixels(std::ptr::null(), tw * 4, &mut data) }.is_err() {
            break;
        }
        source = bgra;
        out.push(Arc::new(Pixels { w: tw, h: th, data }));
    }
    out
}

struct Job {
    token: u64,
    pixels: Arc<Pixels>,
}

pub struct MipWorker {
    jobs: Sender<Job>,
    results: Receiver<(u64, Vec<Arc<Pixels>>)>,
    latest: Arc<AtomicU64>,
}

impl MipWorker {
    pub fn new(hwnd: HWND) -> Self {
        let (job_tx, job_rx) = channel::<Job>();
        let (res_tx, results) = channel();
        let latest = Arc::new(AtomicU64::new(0));
        let worker_latest = latest.clone();
        let handle = hwnd.0 as usize;
        let _ = thread::Builder::new()
            .name("neolinks-mips".into())
            .spawn(move || unsafe {
                let initialized = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                )
                .is_ok();
                while let Ok(mut job) = job_rx.recv() {
                    while let Ok(newer) = job_rx.try_recv() {
                        job = newer;
                    }
                    if worker_latest.load(Ordering::Acquire) != job.token {
                        continue;
                    }
                    let mips = build_mips(&worker_latest, job.token, &job.pixels);
                    if worker_latest.load(Ordering::Acquire) == job.token
                        && res_tx.send((job.token, mips)).is_ok()
                    {
                        let _ =
                            PostMessageW(Some(HWND(handle as _)), MIP_READY, WPARAM(0), LPARAM(0));
                    }
                }
                if initialized {
                    windows::Win32::System::Com::CoUninitialize();
                }
            });
        Self {
            jobs: job_tx,
            results,
            latest,
        }
    }

    pub fn submit(&self, token: u64, pixels: &Arc<Pixels>) {
        self.latest.store(token, Ordering::Release);
        let _ = self.jobs.send(Job {
            token,
            pixels: pixels.clone(),
        });
    }

    pub fn drain(&self) -> Vec<(u64, Vec<Arc<Pixels>>)> {
        let mut out = Vec::new();
        while let Ok(item) = self.results.try_recv() {
            out.push(item);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mip_choice_tracks_display_density() {
        let base = (6000u32, 4000u32);
        let dims = [(3000, 2000), (1500, 1000), (750, 500)];
        assert_eq!(select_mip(base, &dims, 6000., 4000.), None);
        assert_eq!(select_mip(base, &dims, 3000., 2000.), Some(0));
        assert_eq!(select_mip(base, &dims, 1500., 1000.), Some(1));
        assert_eq!(select_mip(base, &dims, 600., 400.), Some(2));
        assert_eq!(select_mip(base, &[], 100., 100.), None);
    }

    #[test]
    fn mip_serial_matches_only_same_texture_pixels() {
        assert!(mip_serial_valid(Some(5), 5, 5, true, false, false));
        // New photo B displayed with stale mip levels from photo A:
        assert!(!mip_serial_valid(Some(5), 6, 6, true, false, false));
        assert!(!mip_serial_valid(Some(5), 5, 6, true, false, false));
        // Base texture not yet uploaded to the current model serial:
        assert!(!mip_serial_valid(Some(6), 5, 6, true, false, false));
        assert!(!mip_serial_valid(Some(5), 5, 5, false, false, false));
        assert!(!mip_serial_valid(Some(5), 5, 5, true, true, false));
        assert!(!mip_serial_valid(Some(5), 5, 5, true, false, true));
        assert!(!mip_serial_valid(None, 0, 0, false, false, false));
    }

    #[test]
    fn builds_bounded_area_filtered_levels() {
        unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            )
            .ok()
            .unwrap();
            let f = factory().unwrap();
            let stream = f.CreateStream().unwrap();
            stream
                .InitializeFromMemory(include_bytes!("../tests/fixtures/pattern.jpg"))
                .unwrap();
            let dec = f
                .CreateDecoderFromStream(
                    &stream,
                    std::ptr::null(),
                    windows::Win32::Graphics::Imaging::WICDecodeMetadataCacheOnLoad,
                )
                .unwrap();
            // pattern.jpg is 1024px wide, below mip threshold; scale it up in memory to test pyramid.
            let frame = dec.GetFrame(0).unwrap();
            let src = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &frame).unwrap();
            let scaler = f.CreateBitmapScaler().unwrap();
            scaler
                .Initialize(&src, 2400, 1600, WICBitmapInterpolationModeFant)
                .unwrap();
            let mut big = vec![0u8; 2400 * 1600 * 4];
            scaler
                .CopyPixels(std::ptr::null(), 2400 * 4, &mut big)
                .unwrap();
            windows::Win32::System::Com::CoUninitialize();

            let pixels = Pixels {
                w: 2400,
                h: 1600,
                data: big,
            };
            let token = AtomicU64::new(1);
            let mips = build_mips(&token, 1, &pixels);
            assert!(mips.len() >= 2);
            assert_eq!((mips[0].w, mips[0].h), (1200, 800));
            assert_eq!((mips[1].w, mips[1].h), (600, 400));
            token.store(2, Ordering::Release);
            assert!(build_mips(&token, 1, &pixels).is_empty());
        }
    }
}
