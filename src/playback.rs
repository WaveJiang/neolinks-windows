//! In-memory Media Foundation playback. Every session owns its decoder and
//! cancellation channel, so late frames cannot reach a different photo.
use crate::{motion::Clip, photos::Pixels};
use std::{
    ptr::null_mut,
    sync::{
        mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender},
        Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, Result, PSTR},
    Win32::{
        Foundation::*,
        Media::{Audio::*, MediaFoundation::*},
        System::Com::*,
        UI::{
            Shell::SHCreateMemStream,
            WindowsAndMessaging::{PostMessageW, WM_APP},
        },
    },
};

pub const FRAME: u32 = WM_APP + 4;
#[derive(Default)]
pub struct Player {
    pub clip: Option<Clip>,
    session: Option<Session>,
    pub frame: Option<Frame>,
    pub serial: u64,
    pub held: bool,
    pub failed: bool,
    pub muted: bool,
}
impl Player {
    pub fn clear_clip(&mut self) {
        self.stop();
        self.clip = None;
        self.failed = false;
    }
    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(session) = &self.session {
            let _ = session.mute.send(self.muted);
        }
    }
    pub fn active(&self) -> bool {
        self.session.is_some()
    }
    pub fn stop(&mut self) {
        self.session = None;
        self.frame = None;
        self.held = false;
    }
    pub fn release(&mut self) {
        if self.held {
            self.stop();
        }
    }
    pub fn start(&mut self, hwnd: HWND, held: bool) {
        if let Some(clip) = self.clip.clone() {
            self.failed = false;
            self.held = held;
            self.session = Some(Session::start(hwnd, clip, self.muted));
        }
    }
    pub fn update(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        // Collapse bursts of posted FRAME messages into the newest frame, and
        // apply terminal state transitions in the same tick.
        loop {
            match session.events.try_recv() {
                Ok(Event::Picture(frame)) => {
                    self.serial += 1;
                    self.frame = Some(frame);
                }
                Ok(Event::End) => {
                    self.stop();
                    break;
                }
                Ok(Event::Failed) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.stop();
                    self.failed = true;
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
            }
        }
    }
}
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

pub struct Frame {
    pub pixels: Pixels,
    pub turns: u8,
}
pub enum Event {
    Picture(Frame),
    End,
    Failed,
}

pub struct Session {
    pub events: Receiver<Event>,
    // Dropping either endpoint interrupts a pending send or timer.
    mute: Sender<bool>,
}

impl Session {
    pub fn start(hwnd: HWND, clip: Clip, muted: bool) -> Self {
        let (tx, events) = sync_channel(1);
        let (mute, changes) = channel();
        let handle = hwnd.0 as usize;
        std::thread::spawn(move || {
            let notify = |event| {
                tx.send(event).is_ok()
                    && unsafe {
                        PostMessageW(Some(HWND(handle as _)), FRAME, WPARAM(0), LPARAM(0)).is_ok()
                    }
            };
            let result = with_media(|| unsafe {
                let bytes = clip.read().map_err(|_| E_FAIL)?;
                let control = Control { changes, muted };
                play(&bytes, control, |frame| notify(Event::Picture(frame)))
            });
            notify(if result.is_ok() {
                Event::End
            } else {
                Event::Failed
            });
        });
        Self { events, mute }
    }
}

// Process-wide Media Foundation reference count: overlapping or back-to-back
// Live sessions share one MF runtime and never tear it down underneath a peer.
static MF_REFS: Mutex<usize> = Mutex::new(0);
struct MediaGuard;

impl MediaGuard {
    fn acquire() -> Result<Self> {
        let mut refs = MF_REFS.lock().unwrap_or_else(|e| e.into_inner());
        if *refs == 0 {
            unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        }
        *refs += 1;
        Ok(Self)
    }
}
impl Drop for MediaGuard {
    fn drop(&mut self) {
        let mut refs = MF_REFS.lock().unwrap_or_else(|e| e.into_inner());
        if *refs > 1 {
            *refs -= 1;
        } else {
            unsafe {
                let _ = MFShutdown();
            }
            *refs = 0;
        }
    }
}

fn with_media<T>(task: impl FnOnce() -> Result<T>) -> Result<T> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let result = MediaGuard::acquire().and_then(|_guard| task());
    unsafe { CoUninitialize() };
    result
}

unsafe fn reader(stream: &IStream, track: u32) -> Result<IMFSourceReader> {
    let mut attrs = None;
    MFCreateAttributes(&mut attrs, 1)?;
    let attrs = attrs.ok_or(E_FAIL)?;
    if track == VIDEO {
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
    }
    let source =
        MFCreateSourceReaderFromByteStream(&MFCreateMFByteStreamOnStream(stream)?, &attrs)?;
    source.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
    source.SetStreamSelection(track, true)?;
    let format = MFCreateMediaType()?;
    if track == VIDEO {
        format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        format.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
    } else {
        format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        format.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
    }
    source.SetCurrentMediaType(track, None, &format)?;
    Ok(source)
}

unsafe fn sample(source: &IMFSourceReader, track: u32) -> Result<Option<(IMFSample, i64)>> {
    for _ in 0..64 {
        let (mut flags, mut time, mut sample) = (0, 0, None);
        source.ReadSample(
            track,
            0,
            None,
            Some(&mut flags),
            Some(&mut time),
            Some(&mut sample),
        )?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(E_FAIL.into());
        }
        if let Some(data) = sample {
            return Ok(Some((data, time)));
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(None);
        }
    }
    Err(E_FAIL.into())
}

// Run `f` with a locked linear buffer and always unlock afterwards, avoiding
// an extra whole-buffer allocation for PCM chunks and strided video frames.
unsafe fn with_locked<R>(
    buf: &IMFMediaBuffer,
    limit: usize,
    f: impl FnOnce(&[u8]) -> Result<R>,
) -> Result<R> {
    let (mut ptr, mut len) = (null_mut(), 0);
    buf.Lock(&mut ptr, None, Some(&mut len))?;
    let result = if ptr.is_null() || len as usize > limit {
        Err(E_FAIL.into())
    } else {
        f(std::slice::from_raw_parts(ptr, len as usize))
    };
    buf.Unlock()?;
    result
}

#[cfg(test)]
unsafe fn copy_bytes(buf: &IMFMediaBuffer, limit: usize) -> Result<Vec<u8>> {
    with_locked(buf, limit, |bytes| Ok(bytes.to_vec()))
}

/// Pure strided row copy (bottom-up when `stride < 0`). Returns false on size mismatch.
fn copy_strided_rows(
    src: &[u8],
    row: usize,
    h: usize,
    pitch: usize,
    negative_stride: bool,
    out: &mut Vec<u8>,
) -> bool {
    if row == 0 || h == 0 || pitch < row || pitch.checked_mul(h).is_none_or(|n| n > src.len()) {
        return false;
    }
    for y in 0..h {
        let line = if negative_stride { h - 1 - y } else { y };
        let offset = line * pitch;
        out.extend_from_slice(&src[offset..offset + row]);
    }
    true
}

// Media type geometry and stride do not change per frame; query them once per
// source reader instead of calling GetCurrentMediaType on every 30/60fps frame.
struct VideoFormat {
    w: u32,
    h: u32,
    row: usize,
    stride: i32,
    turns: u8,
}

impl VideoFormat {
    unsafe fn of(source: &IMFSourceReader) -> Result<Self> {
        let ty = source.GetCurrentMediaType(VIDEO)?;
        let size = ty.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        if w == 0 || h == 0 || w.max(h) > 8192 || u64::from(w) * u64::from(h) > 34_000_000 {
            return Err(E_FAIL.into());
        }
        let rotation = ty
            .GetUINT32(&MF_MT_VIDEO_ROTATION)
            .or_else(|_| {
                source
                    .GetNativeMediaType(VIDEO, 0)?
                    .GetUINT32(&MF_MT_VIDEO_ROTATION)
            })
            .unwrap_or(0);
        Ok(Self {
            w,
            h,
            row: (w * 4) as usize,
            stride: ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(w * 4) as i32,
            turns: ((rotation / 90) % 4) as u8,
        })
    }

    unsafe fn read(&self, sample: &IMFSample) -> Result<Frame> {
        let (w, h, row) = (self.w, self.h, self.row);
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut data = Vec::with_capacity(row * h as usize);
        if let Ok(surface) = buf.cast::<IMF2DBuffer2>() {
            let (mut top, mut stride, mut first, mut len) = (null_mut(), 0, null_mut(), 0);
            surface.Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut top,
                &mut stride,
                &mut first,
                &mut len,
            )?;
            for y in 0..h {
                let start = (top as i128 - first as i128) + y as i128 * stride as i128;
                if first.is_null() || start < 0 || start + row as i128 > len as i128 {
                    break;
                }
                data.extend_from_slice(std::slice::from_raw_parts(first.add(start as usize), row));
            }
            surface.Unlock2D()?;
        } else {
            let pitch = self.stride.unsigned_abs() as usize;
            let (row, h, stride) = (row, h as usize, self.stride);
            let copied = with_locked(&buf, 160 * 1024 * 1024, |bytes| {
                Ok(copy_strided_rows(
                    bytes,
                    row,
                    h,
                    pitch,
                    stride < 0,
                    &mut data,
                ))
            })?;
            if !copied {
                return Err(E_FAIL.into());
            }
        }
        if data.len() != row * h as usize {
            return Err(E_FAIL.into());
        }
        Ok(Frame {
            pixels: Pixels { w, h, data },
            turns: self.turns,
        })
    }
}

#[cfg(test)]
unsafe fn frame(source: &IMFSourceReader, sample: &IMFSample) -> Result<Frame> {
    VideoFormat::of(source)?.read(sample)
}

// Short clips fit in one PCM buffer. Keep its address and header stable until
// the device has returned the buffer, including on navigation or cancellation.
struct Sound {
    device: HWAVEOUT,
    header: Box<WAVEHDR>,
    pcm: Vec<u8>,
    rate: u32,
    block: u16,
    prepared: bool,
}
const HEADER: u32 = size_of::<WAVEHDR>() as u32;
impl Sound {
    unsafe fn prepare(stream: &IStream, control: &mut Control) -> Result<Self> {
        let source = reader(stream, AUDIO)?;
        let ty = source.GetCurrentMediaType(AUDIO)?;
        let mut format = null_mut();
        MFCreateWaveFormatExFromMFMediaType(&ty, &mut format, None, 0)?;
        let (rate, block) = ((*format).nSamplesPerSec, (*format).nBlockAlign);
        let mut device = HWAVEOUT::default();
        let status = waveOutOpen(
            Some(&mut device),
            WAVE_MAPPER,
            format,
            None,
            None,
            CALLBACK_NULL,
        );
        CoTaskMemFree(Some(format.cast()));
        if status != 0 {
            return Err(E_FAIL.into());
        }
        let mut output = Self {
            device,
            header: Box::default(),
            pcm: Vec::new(),
            rate,
            block,
            prepared: false,
        };
        while let Some((s, _)) = sample(&source, AUDIO)? {
            if !control.refresh() {
                return Err(E_ABORT.into());
            }
            let buffer = s.ConvertToContiguousBuffer()?;
            let remaining = (16 * 1024 * 1024usize).saturating_sub(output.pcm.len());
            with_locked(&buffer, remaining, |bytes| {
                output.pcm.extend_from_slice(bytes);
                Ok(())
            })?;
        }
        if output.pcm.is_empty() || rate == 0 || block == 0 {
            return Err(E_FAIL.into());
        }
        Ok(output)
    }
    // Only change our own queued PCM. Never change device or session volume.
    unsafe fn sync(&mut self, muted: bool, elapsed: Duration) {
        if self.prepared {
            waveOutReset(self.device);
            if waveOutUnprepareHeader(self.device, &mut *self.header, HEADER) != 0 {
                return;
            }
            self.prepared = false;
        }
        if muted {
            return;
        }
        let offset = pcm_offset(elapsed, self.rate, self.block);
        let Some(tail) = self.pcm.get_mut(offset..).filter(|s| !s.is_empty()) else {
            return;
        };
        *self.header = WAVEHDR {
            lpData: PSTR(tail.as_mut_ptr()),
            dwBufferLength: tail.len() as u32,
            ..Default::default()
        };
        if waveOutPrepareHeader(self.device, &mut *self.header, HEADER) == 0 {
            self.prepared = true;
            waveOutWrite(self.device, &mut *self.header, HEADER);
        }
    }
}
impl Drop for Sound {
    fn drop(&mut self) {
        unsafe {
            self.sync(true, Duration::ZERO);
            waveOutClose(self.device);
        }
    }
}

fn pcm_offset(elapsed: Duration, rate: u32, block: u16) -> usize {
    let samples = elapsed.as_nanos() * rate as u128 / 1_000_000_000;
    (samples * block as u128).try_into().unwrap_or(usize::MAX)
}

struct Control {
    changes: Receiver<bool>,
    muted: bool,
}

impl Control {
    fn refresh(&mut self) -> bool {
        loop {
            match self.changes.try_recv() {
                Ok(muted) => self.muted = muted,
                Err(std::sync::mpsc::TryRecvError::Empty) => return true,
                Err(_) => return false,
            }
        }
    }

    fn wait(&mut self, clock: Instant, ticks: i64, sound: &mut Option<Sound>) -> bool {
        let deadline = Duration::from_nanos(ticks.clamp(0, 600_000_000) as u64 * 100);
        loop {
            match self
                .changes
                .recv_timeout(deadline.saturating_sub(clock.elapsed()))
            {
                Err(RecvTimeoutError::Timeout) => return true,
                Err(RecvTimeoutError::Disconnected) => return false,
                Ok(muted) => {
                    self.muted = muted;
                    if !self.refresh() {
                        return false;
                    }
                    if let Some(sound) = sound {
                        unsafe {
                            sound.sync(self.muted, clock.elapsed());
                        }
                    }
                }
            }
        }
    }
}

unsafe fn play(
    data: &[u8],
    mut control: Control,
    mut send: impl FnMut(Frame) -> bool,
) -> Result<()> {
    let stream = SHCreateMemStream(Some(data)).ok_or(E_FAIL)?;
    let audio = stream.Clone().ok();
    let source = reader(&stream, VIDEO)?;
    let format = VideoFormat::of(&source)?;
    let (first, origin) = sample(&source, VIDEO)?.ok_or(E_FAIL)?;
    let initial = format.read(&first)?;
    let mut sound = audio.and_then(|s| Sound::prepare(&s, &mut control).ok());
    if !send(initial) || !control.refresh() {
        return Ok(());
    }
    let clock = Instant::now();
    if let Some(sound) = sound.as_mut() {
        sound.sync(control.muted, Duration::ZERO);
    }
    let mut end = first.GetSampleDuration().unwrap_or(333_333);
    while let Some((s, time)) = sample(&source, VIDEO)? {
        let pts = time.saturating_sub(origin);
        if pts > 600_000_000 {
            return Ok(());
        }
        end = pts.saturating_add(s.GetSampleDuration().unwrap_or(333_333));
        let image = format.read(&s)?;
        if !control.wait(clock, pts, &mut sound) || !send(image) {
            return Ok(());
        }
    }
    control.wait(clock, end, &mut sound);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_and_end_drop_queued_frames() {
        for held in [true, false] {
            let (tx, events) = channel();
            let (cancel, rx) = channel();
            let mut player = Player {
                session: Some(Session {
                    events,
                    mute: cancel,
                }),
                held,
                ..Default::default()
            };
            tx.send(Event::Picture(Frame {
                pixels: Pixels {
                    w: 1,
                    h: 1,
                    data: vec![0; 4],
                },
                turns: 0,
            }))
            .unwrap();
            player.update();
            assert!(player.frame.is_some());
            player.release();
            assert_eq!(player.active(), !held);
            if !held {
                tx.send(Event::End).unwrap();
                player.update();
            }
            assert!(player.frame.is_none() && !player.active());
            assert!(tx.send(Event::Failed).is_err());
            let mut control = Control {
                changes: rx,
                muted: false,
            };
            assert!(!control.wait(Instant::now(), 10_000_000, &mut None));
        }
    }
    #[test]
    fn mute_keeps_session_and_tracks_pcm_sample_boundaries() {
        let (_tx, events) = channel();
        let (mute, changes) = channel();
        let mut player = Player {
            session: Some(Session { events, mute }),
            ..Default::default()
        };
        let mut control = Control {
            changes,
            muted: false,
        };
        player.toggle_mute();
        assert!(control.wait(Instant::now(), 0, &mut None));
        assert!(control.muted && player.active());
        player.toggle_mute();
        assert!(control.refresh() && !control.muted);
        assert_eq!(
            pcm_offset(Duration::from_micros(500_019), 48_000, 4),
            96_000
        );
        player.toggle_mute();
        player.clear_clip();
        assert!(player.muted && !player.active());
        assert!(!control.refresh());
    }
    #[test]
    fn strided_row_copy_handles_padding_and_bottom_up_stride() {
        // Two rows of 4 bytes (1px RGBA placeholder) inside 6-byte pitch with 2B padding.
        let src = [1, 2, 3, 4, 99, 99, 5, 6, 7, 8, 88, 88];
        let mut top_down = Vec::new();
        assert!(copy_strided_rows(&src, 4, 2, 6, false, &mut top_down));
        assert_eq!(top_down, [1, 2, 3, 4, 5, 6, 7, 8]);
        let mut bottom_up = Vec::new();
        assert!(copy_strided_rows(&src, 4, 2, 6, true, &mut bottom_up));
        assert_eq!(bottom_up, [5, 6, 7, 8, 1, 2, 3, 4]);
        assert!(!copy_strided_rows(&src, 4, 3, 6, false, &mut Vec::new()));
    }

    #[test]
    fn media_runtime_startup_is_refcounted_for_overlapping_sessions() {
        // Other tests may hold a guard concurrently, so only assert that the
        // inner guard dropping never releases the outer guard's reference.
        with_media(|| {
            with_media(|| Ok(()))?;
            assert!(*MF_REFS.lock().unwrap() >= 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn update_coalesces_multiple_queued_frames() {
        let (tx, events) = channel();
        let (mute, _rx) = channel();
        let mut player = Player {
            session: Some(Session { events, mute }),
            ..Default::default()
        };
        for i in 0..3 {
            tx.send(Event::Picture(Frame {
                pixels: Pixels {
                    w: 1,
                    h: 1,
                    data: vec![i as u8, 0, 0, 255],
                },
                turns: 0,
            }))
            .unwrap();
        }
        player.update();
        assert_eq!(player.serial, 3);
        assert_eq!(player.frame.as_ref().unwrap().pixels.data[0], 2);
    }

    #[test]
    fn decodes_video_and_audio_from_memory() {
        with_media(|| unsafe {
            let bytes = include_bytes!("../tests/fixtures/sdr_avc.mp4");
            let stream = SHCreateMemStream(Some(bytes)).unwrap();
            let audio = reader(&stream.Clone()?, AUDIO)?;
            let (s, _) = sample(&audio, AUDIO)?.unwrap();
            assert!(!copy_bytes(&s.ConvertToContiguousBuffer()?, 1 << 20)?.is_empty());
            let video = reader(&stream, VIDEO)?;
            let mut n = 0;
            let mut first = None;
            let mut motion = false;
            while let Some((s, _)) = sample(&video, VIDEO)? {
                let pixels = frame(&video, &s)?.pixels;
                assert_eq!((pixels.w, pixels.h), (640, 360));
                if let Some(ref original) = first {
                    motion |= original != &pixels.data;
                } else {
                    first = Some(pixels.data);
                }
                n += 1;
            }
            assert_eq!(n, 60);
            assert!(motion);
            Ok(())
        })
        .unwrap();
    }
}
