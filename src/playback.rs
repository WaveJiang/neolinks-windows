//! In-memory Media Foundation playback. Every session owns its decoder and
//! cancellation channel, so late frames cannot reach a different photo.
use crate::{motion::Clip, photos::Pixels};
use std::{
    ptr::null_mut,
    sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender},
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
        match session.events.try_recv() {
            Ok(Event::Picture(frame)) => {
                self.serial += 1;
                self.frame = Some(frame);
            }
            Ok(Event::End) => self.stop(),
            Ok(Event::Failed) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.stop();
                self.failed = true;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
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

fn with_media<T>(task: impl FnOnce() -> Result<T>) -> Result<T> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let result = MFStartup(MF_VERSION, MFSTARTUP_FULL).and_then(|_| {
            let r = task();
            let _ = MFShutdown();
            r
        });
        CoUninitialize();
        result
    }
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

// Keep the lock alive only while the owned copy is made.
unsafe fn copy_bytes(buf: &IMFMediaBuffer, limit: usize) -> Result<Vec<u8>> {
    let (mut ptr, mut len) = (null_mut(), 0);
    buf.Lock(&mut ptr, None, Some(&mut len))?;
    let data = if ptr.is_null() || len as usize > limit {
        Err(E_FAIL.into())
    } else {
        Ok(std::slice::from_raw_parts(ptr, len as usize).to_vec())
    };
    buf.Unlock()?;
    data
}

unsafe fn frame(source: &IMFSourceReader, sample: &IMFSample) -> Result<Frame> {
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
    let turns = ((rotation / 90) % 4) as u8;
    let row = (w * 4) as usize;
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
        let stride = ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(w * 4) as i32;
        let pitch = stride.unsigned_abs() as usize;
        let src = copy_bytes(&buf, 160 * 1024 * 1024)?;
        if pitch < row || pitch * h as usize > src.len() {
            return Err(E_FAIL.into());
        }
        for y in 0..h {
            let offset = if stride < 0 { h - 1 - y } else { y } as usize * pitch;
            data.extend_from_slice(&src[offset..offset + row]);
        }
    }
    if data.len() != row * h as usize {
        return Err(E_FAIL.into());
    }
    Ok(Frame {
        pixels: Pixels { w, h, data },
        turns,
    })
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
            let part = copy_bytes(
                &s.ConvertToContiguousBuffer()?,
                16 * 1024 * 1024 - output.pcm.len(),
            )?;
            output.pcm.extend_from_slice(&part);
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
    let (first, origin) = sample(&source, VIDEO)?.ok_or(E_FAIL)?;
    let initial = frame(&source, &first)?;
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
        let image = frame(&source, &s)?;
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
