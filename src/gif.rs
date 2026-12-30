//! GIF decoding stays on a single worker. Each selection owns its own bounded
//! receiver, so switching photos both releases backpressure and rejects old frames.
use crate::photos::Pixels;
use std::{
    fs::File,
    io::Read,
    path::PathBuf,
    sync::{
        mpsc::{channel, sync_channel, Receiver, Sender, SyncSender},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{w, Result, PCWSTR},
    Win32::{
        Foundation::{E_INVALIDARG, HWND, LPARAM, WPARAM},
        Graphics::Imaging::*,
        System::Com::{StructuredStorage::*, *},
        UI::WindowsAndMessaging::{IsIconic, KillTimer, PostMessageW, SetTimer, WM_APP},
    },
};

pub const READY: u32 = WM_APP + 18;
pub const TIMER: usize = 13;
const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_CANVAS: u64 = 32 * 1024 * 1024;

unsafe fn number(reader: &IWICMetadataQueryReader, key: PCWSTR) -> Option<u32> {
    let mut v = PROPVARIANT::default();
    reader.GetMetadataByName(key, &mut v).ok()?;
    let n = PropVariantToUInt16(&v).ok();
    let _ = PropVariantClear(&mut v);
    n.map(u32::from)
}

unsafe fn bytes<const N: usize>(reader: &IWICMetadataQueryReader, key: PCWSTR) -> Option<[u8; N]> {
    let mut v = PROPVARIANT::default();
    reader.GetMetadataByName(key, &mut v).ok()?;
    let mut data = [0; N];
    let ok = PropVariantGetElementCount(&v) == N as u32
        && PropVariantToBuffer(&v, data.as_mut_ptr().cast(), N as u32).is_ok();
    let _ = PropVariantClear(&mut v);
    ok.then_some(data)
}

// None means infinite. A missing extension requests one pass.
unsafe fn repeats(decoder: &IWICBitmapDecoder) -> Option<u32> {
    let Ok(reader) = decoder.GetMetadataQueryReader() else {
        return Some(0);
    };
    match bytes::<11>(&reader, w!("/appext/application")) {
        Some(id) if &id == b"NETSCAPE2.0" || &id == b"ANIMEXTS1.0" => {
            match bytes::<4>(&reader, w!("/appext/data")) {
                Some([3, 1, 0, 0]) => None,
                Some([3, 1, lo, hi]) => Some(u16::from_le_bytes([lo, hi]) as u32),
                _ => Some(0),
            }
        }
        _ => Some(0),
    }
}

pub unsafe fn dimensions(decoder: &IWICBitmapDecoder) -> Option<(u32, u32)> {
    if decoder.GetContainerFormat().ok()? != GUID_ContainerFormatGif {
        return None;
    }
    let r = decoder.GetMetadataQueryReader().ok()?;
    let w = number(&r, w!("/logscrdesc/Width"))?;
    let h = number(&r, w!("/logscrdesc/Height"))?;
    (w > 0 && h > 0).then_some((w, h))
}

struct Patch {
    x: u32,
    y: u32,
    pixels: Pixels,
    disposal: u32,
    delay: Duration,
}

impl Patch {
    unsafe fn read(frame: &IWICBitmapFrameDecode, (w, h): (u32, u32)) -> Result<Self> {
        let reader = frame.GetMetadataQueryReader()?;
        let x = number(&reader, w!("/imgdesc/Left")).unwrap_or(0);
        let y = number(&reader, w!("/imgdesc/Top")).unwrap_or(0);
        let mut pixels = Pixels {
            w: 0,
            h: 0,
            data: Vec::new(),
        };
        frame.GetSize(&mut pixels.w, &mut pixels.h)?;
        if pixels.w == 0
            || pixels.h == 0
            || pixels.w > w.saturating_sub(x)
            || pixels.h > h.saturating_sub(y)
        {
            return Err(E_INVALIDARG.into());
        }
        pixels.data.resize((pixels.w * pixels.h * 4) as usize, 0);
        WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, frame)?.CopyPixels(
            std::ptr::null(),
            pixels.w * 4,
            &mut pixels.data,
        )?;
        let delay = number(&reader, w!("/grctlext/Delay")).unwrap_or(0);
        Ok(Self {
            x,
            y,
            pixels,
            disposal: number(&reader, w!("/grctlext/Disposal")).unwrap_or(0),
            delay: Duration::from_millis(if delay < 2 { 100 } else { delay as u64 * 10 }),
        })
    }

    fn apply(&self, canvas: &mut Pixels, clear: bool) {
        let stride = self.pixels.w as usize * 4;
        for (row, src) in self.pixels.data.chunks_exact(stride).enumerate() {
            let start = ((self.y as usize + row) * canvas.w as usize + self.x as usize) * 4;
            let dst = &mut canvas.data[start..start + stride];
            if clear {
                dst.fill(0);
            } else {
                // GIF transparency is binary. Transparent indices preserve the canvas.
                for (to, from) in dst
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.as_chunks::<4>().0.iter())
                {
                    if from[3] != 0 {
                        to.copy_from_slice(from);
                    }
                }
            }
        }
    }

    fn compose(&self, canvas: &mut Pixels) -> Pixels {
        if self.disposal != 3 {
            self.apply(canvas, false);
        }
        let mut output = Pixels {
            w: canvas.w,
            h: canvas.h,
            data: canvas.data.clone(),
        };
        // Restore previous: only the displayed copy gets this patch.
        if self.disposal == 3 {
            self.apply(&mut output, false);
        }
        if self.disposal == 2 {
            self.apply(canvas, true);
        }
        output
    }
}

fn blank((w, h): (u32, u32)) -> Pixels {
    Pixels {
        w,
        h,
        data: vec![0; (w * h * 4) as usize],
    }
}

pub unsafe fn cover(frame: &IWICBitmapFrameDecode, size: (u32, u32)) -> Result<Pixels> {
    let patch = Patch::read(frame, size)?;
    if (patch.pixels.w, patch.pixels.h) == size {
        return Ok(patch.pixels);
    }
    let mut canvas = blank(size);
    patch.apply(&mut canvas, false);
    Ok(canvas)
}

struct Frame {
    pixels: Arc<Pixels>,
    delay: Duration,
    last: bool,
}
struct Job {
    path: PathBuf,
    size: (u32, u32),
    tx: SyncSender<Frame>,
}

unsafe fn stream(handle: usize, job: Job) -> Result<()> {
    // Keep the source unlocked even while paused.
    let file = File::open(&job.path).map_err(|_| E_INVALIDARG)?;
    let length = file.metadata().map_err(|_| E_INVALIDARG)?.len();
    if length > MAX_FILE {
        return Ok(());
    }
    let mut data = Vec::with_capacity(length as usize);
    let mut file = file.take(MAX_FILE + 1);
    file.read_to_end(&mut data).map_err(|_| E_INVALIDARG)?;
    drop(file);
    if data.len() as u64 > MAX_FILE {
        return Ok(());
    }
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let source = factory.CreateStream()?;
    source.InitializeFromMemory(&data)?;
    let decoder = factory.CreateDecoderFromStream(
        &source,
        std::ptr::null(),
        WICDecodeMetadataCacheOnDemand,
    )?;
    if dimensions(&decoder) != Some(job.size) {
        return Ok(());
    }
    let count = decoder.GetFrameCount()?;
    if count < 2 {
        return Ok(());
    }
    let mut loops = repeats(&decoder);
    let mut canvas = blank(job.size);
    loop {
        canvas.data.fill(0);
        for index in 0..count {
            let patch = Patch::read(&decoder.GetFrame(index)?, job.size)?;
            let last = index + 1 == count && loops == Some(0);
            let frame = Frame {
                pixels: Arc::new(patch.compose(&mut canvas)),
                delay: patch.delay,
                last,
            };
            if job.tx.send(frame).is_err() {
                return Ok(());
            }
            PostMessageW(Some(HWND(handle as _)), READY, WPARAM(0), LPARAM(0))?;
            if last {
                return Ok(());
            }
        }
        if let Some(left) = &mut loops {
            *left -= 1;
        }
    }
}

fn worker(handle: usize) -> Sender<Job> {
    let (tx, rx) = channel();
    std::thread::spawn(move || unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return;
        }
        while let Ok(mut job) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                job = newer;
            }
            let _ = stream(handle, job);
        }
        CoUninitialize();
    });
    tx
}

#[derive(Default)]
pub struct Player {
    jobs: Option<Sender<Job>>,
    frames: Option<Receiver<Frame>>,
    due: Option<Instant>,
    pub animated: bool,
    pub paused: bool,
    pub ended: bool,
}

impl Player {
    pub unsafe fn stop(&mut self, hwnd: HWND) {
        let _ = KillTimer(Some(hwnd), TIMER);
        *self = Self {
            jobs: self.jobs.take(),
            ..Self::default()
        };
    }

    pub unsafe fn start(&mut self, hwnd: HWND, path: &std::path::Path, p: &Pixels) {
        self.stop(hwnd);
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
            || p.data.len() as u64 > MAX_CANVAS
        {
            return;
        }
        let jobs = self.jobs.get_or_insert_with(|| worker(hwnd.0 as usize));
        let (tx, rx) = sync_channel(1);
        if jobs
            .send(Job {
                path: path.to_owned(),
                size: (p.w, p.h),
                tx,
            })
            .is_ok()
        {
            self.frames = Some(rx);
        }
    }

    pub unsafe fn tick(&mut self, hwnd: HWND) -> Option<Arc<Pixels>> {
        let rx = self.frames.as_ref()?;
        let _ = KillTimer(Some(hwnd), TIMER);
        if self.paused || IsIconic(hwnd).as_bool() {
            return None;
        }
        let now = Instant::now();
        if let Some(left) = self.due.and_then(|d| d.checked_duration_since(now)) {
            SetTimer(Some(hwnd), TIMER, (left.as_millis() as u32).max(1), None);
            return None;
        }
        let frame = match rx.try_recv() {
            Ok(frame) => frame,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(_) => {
                self.frames = None;
                self.animated = false;
                return None;
            }
        };
        self.animated = true;
        self.ended = frame.last;
        if self.ended {
            self.frames = None;
        } else {
            // Compensate for timer rounding without racing through frames
            // after a manual pause or a minimized window.
            let late = self
                .due
                .map_or(Duration::ZERO, |due| now.saturating_duration_since(due));
            let delay = if late < frame.delay / 2 {
                frame.delay - late
            } else {
                frame.delay
            };
            self.due = Some(now + delay);
            SetTimer(Some(hwnd), TIMER, delay.as_millis() as u32, None);
        }
        Some(frame.pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(repeat: Option<u16>) -> Vec<u8> {
        // Two one-pixel patches on a 2x1 logical screen, red then blue.
        let mut gif = b"GIF89a\x02\0\x01\0\x80\0\0\xff\0\0\0\0\xff".to_vec();
        if let Some(n) = repeat {
            gif.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01");
            gif.extend_from_slice(&n.to_le_bytes());
            gif.push(0);
        }
        for i in 0..2 {
            gif.extend_from_slice(b"\x21\xf9\x04\x04\x0c\0\0\0\x2c");
            gif.extend_from_slice(&[i, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44 + i * 8, 1, 0]);
        }
        gif.push(0x3b);
        gif
    }

    #[test]
    fn wic_reads_offsets_delays_canvas_and_repetitions() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            {
                let f: IWICImagingFactory =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
                for (n, expected) in [(None, Some(0)), (Some(0), None), (Some(258), Some(258))] {
                    let data = fixture(n);
                    let stream = f.CreateStream().unwrap();
                    stream.InitializeFromMemory(&data).unwrap();
                    let decoder = f
                        .CreateDecoderFromStream(
                            &stream,
                            std::ptr::null(),
                            WICDecodeMetadataCacheOnDemand,
                        )
                        .unwrap();
                    assert_eq!(dimensions(&decoder), Some((2, 1)));
                    assert_eq!(repeats(&decoder), expected);
                    assert_eq!(decoder.GetFrameCount().unwrap(), 2);
                    let mut canvas = cover(&decoder.GetFrame(0).unwrap(), (2, 1)).unwrap();
                    assert_eq!(canvas.data, [0, 0, 255, 255, 0, 0, 0, 0]);
                    let next = Patch::read(&decoder.GetFrame(1).unwrap(), (2, 1)).unwrap();
                    assert_eq!(next.delay, Duration::from_millis(120));
                    assert_eq!(
                        next.compose(&mut canvas).data,
                        [0, 0, 255, 255, 255, 0, 0, 255]
                    );
                    assert!(Patch::read(&decoder.GetFrame(1).unwrap(), (1, 1)).is_err());
                }
            }
            CoUninitialize();
        }
    }

    #[test]
    fn restore_previous_and_clear_only_affect_patch() {
        let mut canvas = Pixels {
            w: 3,
            h: 1,
            data: vec![255; 12],
        };
        let mut patch = Patch {
            x: 1,
            y: 0,
            disposal: 3,
            delay: Duration::ZERO,
            pixels: Pixels {
                w: 2,
                h: 1,
                data: vec![0, 0, 0, 0, 0, 0, 0, 255],
            },
        };
        let frame = patch.compose(&mut canvas);
        assert_eq!(&frame.data[..8], &[255; 8]);
        assert_eq!(&frame.data[8..], &[0, 0, 0, 255]);
        assert_eq!(canvas.data, [255; 12]);
        patch.disposal = 2;
        assert_eq!(patch.compose(&mut canvas).data, frame.data);
        assert_eq!(&canvas.data[..4], &[255; 4]);
        assert_eq!(&canvas.data[4..], &[0; 8]);
    }
}
