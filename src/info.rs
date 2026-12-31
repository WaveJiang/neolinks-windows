//! Slide-out image info panel, local EXIF/GPS reading and its background worker.
//!
//! The panel is purely local: it reads file metadata and EXIF headers and never
//! touches the network. Layout and formatting stay in pure functions so the
//! panel geometry and wrapped document can be tested without a window.

use crate::{
    anim::fast_out_slow_in,
    cache::FileStamp,
    paint::{self, Painter, Palette},
    strings::*,
    view::{Action, Button, Layout, Point},
    Model,
};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{channel, Receiver, Sender},
        Arc,
    },
    thread,
    time::Instant,
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Imaging::*,
        Storage::FileSystem::FileTimeToLocalFileTime,
        System::{
            Com::{StructuredStorage::*, *},
            Time::FileTimeToSystemTime,
        },
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP},
        },
    },
};

pub const READY: u32 = WM_APP + 13;
pub const REVEAL_MS: f32 = 220.;
pub const PANEL_MAX_WIDTH: f32 = 348.;
pub const PANEL_MARGIN: f32 = 12.;
pub const PANEL_RADIUS: f32 = 16.;
pub const WHEEL_STEP: f32 = 54.;

const PAD_X: f32 = 18.;
const PAD_TOP: f32 = 14.;
const PAD_BOTTOM: f32 = 14.;
const HEADER_HEIGHT: f32 = 28.;
const HEADER_GAP: f32 = 10.;
const DIVIDER_BELOW: f32 = 10.;
const ACTION_HEIGHT: f32 = 30.;
const CONTENT_TOP: f32 = PAD_TOP + HEADER_HEIGHT + ACTION_HEIGHT + HEADER_GAP + DIVIDER_BELOW;
const CLOSE_SIZE: f32 = 28.;
const CLOSE_RIGHT: f32 = 12.;
const TAG_HEIGHT: f32 = 20.;
const TAG_GAP: f32 = 6.;
const TAG_MIN_WIDTH: f32 = 42.;
const TAG_FONT_SIZE: f32 = 10.5;
const SCROLLBAR_SPACE: f32 = 8.;

const SECTION_HEIGHT: f32 = 20.;
const SECTION_AFTER: f32 = 4.;
const SECTION_GAP: f32 = 12.;
const LABEL_HEIGHT: f32 = 16.;
const VALUE_LINE_HEIGHT: f32 = 19.;
const VALUE_FONT_SIZE: f32 = 13.;
const ROW_GAP: f32 = 10.;
const COL_GAP: f32 = 16.;
const STATUS_HEIGHT: f32 = 24.;
const TITLE_FONT_SIZE: f32 = 15.5;

const CACHE_LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn right(self) -> f32 {
        self.left + self.width
    }
    pub fn bottom(self) -> f32 {
        self.top + self.height
    }
    pub fn center(self) -> Point {
        Point(self.left + self.width / 2., self.top + self.height / 2.)
    }
    pub fn contains(self, p: Point) -> bool {
        p.0 >= self.left && p.0 < self.right() && p.1 >= self.top && p.1 < self.bottom()
    }
}

pub const MIN_PANEL_WIDTH: f32 = 220.;
pub const MIN_CONTENT_WIDTH: f32 = 200.;
const PANEL_SLIDE_EXTRA: f32 = 4.;

fn sidebar_max_width(w: f32) -> f32 {
    let available = (w - PANEL_MARGIN * 2.).max(1.);
    (available - MIN_CONTENT_WIDTH).max(1.).min(available)
}

/// Effective sidebar width for the current window width. Keeps a minimum
/// image/content column so the docked panel never crowds the controls and
/// picture out of the window.
pub fn sidebar_width_for(w: f32, preferred: f32) -> f32 {
    let max = sidebar_max_width(w);
    let min = MIN_PANEL_WIDTH.min(max);
    preferred.clamp(min, max)
}

fn default_panel_rect(l: Layout, width: f32, progress: f32) -> Rect {
    let progress = if progress.is_finite() {
        progress.clamp(0., 1.)
    } else {
        0.
    };
    let top = l.caption_height() + PANEL_MARGIN;
    let height = (l.h - top - PANEL_MARGIN).max(1.);
    let slide = (1. - progress) * (width + PANEL_MARGIN + PANEL_SLIDE_EXTRA);
    Rect {
        left: PANEL_MARGIN - slide,
        top,
        width,
        height,
    }
}

#[cfg(test)]
pub fn panel_rect(l: Layout, progress: f32) -> Rect {
    default_panel_rect(l, sidebar_width_for(l.w, PANEL_MAX_WIDTH), progress)
}

pub fn close_rect(panel: Rect) -> Rect {
    Rect {
        left: panel.left + panel.width - CLOSE_RIGHT - CLOSE_SIZE,
        top: panel.top + PAD_TOP + (HEADER_HEIGHT - CLOSE_SIZE) / 2.,
        width: CLOSE_SIZE,
        height: CLOSE_SIZE,
    }
}

pub fn file_buttons(panel: Rect) -> [Button; 3] {
    let width = ((panel.width - 20.) / 3.).clamp(1., 84.);
    let mut x = panel.left + 10. + width / 2.;
    [Action::CopyName, Action::CopyPath, Action::RevealFile].map(|action| {
        let button = Button {
            id: action.into(),
            action,
            x,
            y: panel.top + PAD_TOP + HEADER_HEIGHT + 4. + ACTION_HEIGHT / 2.,
            width,
            height: ACTION_HEIGHT,
        };
        x += width;
        button
    })
}

pub fn file_action_at(panel: Rect, p: Point) -> Option<Action> {
    file_buttons(panel)
        .into_iter()
        .find(|b| b.contains(p))
        .map(|b| b.action)
}

pub const MAP_BAR_HEIGHT: f32 = 48.;

/// Docked bottom bar holding the explicit map button (never auto-opened).
pub fn map_rect(panel: Rect) -> Rect {
    Rect {
        left: panel.left + PAD_X,
        top: panel.bottom() - PAD_BOTTOM - 32.,
        width: (panel.width - PAD_X * 2.).max(1.),
        height: 32.,
    }
}

/// OpenStreetMap link for validated coordinates. Coordinates are formatted
/// from `f64` only, so no untrusted text ever enters the URL.
pub fn map_url(lat: f64, lng: f64) -> String {
    format!("https://www.openstreetmap.org/?mlat={lat:.5}&mlon={lng:.5}#map=15/{lat:.5}/{lng:.5}")
}

/// Called only on an explicit user click / keyboard activation.
pub fn open_map(hwnd: HWND, lat: f64, lng: f64) {
    if !is_usable_gps(lat, lng) {
        return;
    }
    let url = HSTRING::from(map_url(lat, lng));
    unsafe {
        ShellExecuteW(
            Some(hwnd),
            w!("open"),
            PCWSTR(url.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Hot strip along the sidebar's right edge for width dragging. It starts
/// below the header and extends slightly outside the card so the divider is
/// easy to grab without touching text or scrollbar.
pub fn resize_rect(panel: Rect) -> Rect {
    let top = panel.top + CONTENT_TOP;
    Rect {
        left: panel.right() - 5.,
        top,
        width: 12.,
        height: (panel.bottom() - top).max(1.),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelHit {
    Close,
    Map,
    Resize,
    Body,
}

pub fn hit_test(panel: Rect, p: Point, has_map: bool) -> Option<PanelHit> {
    if resize_rect(panel).contains(p) {
        return Some(PanelHit::Resize);
    }
    if !panel.contains(p) {
        return None;
    }
    if close_rect(panel).contains(p) {
        Some(PanelHit::Close)
    } else if has_map && map_rect(panel).contains(p) {
        Some(PanelHit::Map)
    } else {
        Some(PanelHit::Body)
    }
}

fn divider_y(panel: Rect) -> f32 {
    panel.top + PAD_TOP + HEADER_HEIGHT + ACTION_HEIGHT + HEADER_GAP
}

fn content_viewport(panel: Rect, has_map: bool) -> Rect {
    let bottom_reserve = if has_map { MAP_BAR_HEIGHT } else { 0. };
    Rect {
        left: panel.left + PAD_X,
        top: panel.top + CONTENT_TOP,
        width: (panel.width - PAD_X * 2.).max(1.),
        height: (panel.height - CONTENT_TOP - PAD_BOTTOM - bottom_reserve).max(1.),
    }
}

pub fn text_column_width(panel: Rect) -> f32 {
    (panel.width - PAD_X * 2. - SCROLLBAR_SPACE).max(1.)
}

#[derive(Clone, Copy, Debug)]
struct Reveal {
    value: f32,
    from: f32,
    to: f32,
    start: Option<Instant>,
}

impl Default for Reveal {
    fn default() -> Self {
        Self {
            value: 0.,
            from: 0.,
            to: 0.,
            start: None,
        }
    }
}

impl Reveal {
    fn settle(&mut self) {
        self.value = self.to;
        self.from = self.to;
        self.start = None;
    }

    fn animate_to(&mut self, target: f32, now: Instant) {
        let target = target.clamp(0., 1.);
        if (self.to - target).abs() < 0.0001
            && (self.start.is_some() || (self.value - target).abs() < 0.0001)
        {
            return;
        }
        if (self.value - target).abs() < 0.0001 {
            self.value = target;
            self.from = target;
            self.to = target;
            self.start = None;
            return;
        }
        self.from = self.value;
        self.to = target;
        self.start = Some(now);
    }

    fn step(&mut self, now: Instant) -> bool {
        if let Some(start) = self.start {
            let elapsed = now.saturating_duration_since(start).as_secs_f32() * 1000.;
            let t = fast_out_slow_in((elapsed / REVEAL_MS).clamp(0., 1.));
            self.value = self.from + (self.to - self.from) * t;
            if elapsed >= REVEAL_MS {
                self.value = self.to;
                self.start = None;
            }
        }
        self.start.is_some()
    }
}

struct PendingInfo {
    id: u64,
    path: PathBuf,
}

#[derive(Clone, Copy)]
struct ResizeState {
    start_x: f32,
    start_width: f32,
}

pub struct InfoState {
    open: bool,
    reveal: Reveal,
    pub scroll: f32,
    pub loading: bool,
    pub failed: bool,
    pub info: Option<Arc<ImageInfo>>,
    live: Option<crate::motion::VideoInfo>,
    latest_live: Option<(u64, crate::motion::VideoInfo)>,
    request_id: u64,
    pending: Option<PendingInfo>,
    spin_start: Option<Instant>,
    pub spin: f32,
    layout: DocLayout,
    layout_width: f32,
    layout_rev: u64,
    content_rev: u64,
    width: f32,
    resize: Option<ResizeState>,
}

impl Default for InfoState {
    fn default() -> Self {
        Self {
            open: false,
            reveal: Reveal::default(),
            scroll: 0.,
            loading: false,
            failed: false,
            info: None,
            live: None,
            latest_live: None,
            request_id: 0,
            pending: None,
            spin_start: None,
            spin: 0.,
            layout: DocLayout::default(),
            layout_width: 0.,
            layout_rev: 1,
            content_rev: 0,
            width: PANEL_MAX_WIDTH,
            resize: None,
        }
    }
}

impl InfoState {
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn is_visual(&self) -> bool {
        self.open || self.reveal.value > 0.001
    }
    pub fn progress(&self) -> f32 {
        self.reveal.value.clamp(0., 1.)
    }
    pub fn is_animating(&self) -> bool {
        self.reveal.start.is_some()
    }
    pub fn has_info(&self) -> bool {
        self.info.is_some()
    }
    pub fn set_open(&mut self, open: bool, now: Instant) {
        if self.open != open {
            self.open = open;
            self.reveal.animate_to(if open { 1. } else { 0. }, now);
        }
        if !open {
            self.pending = None;
            self.loading = false;
            self.spin_start = None;
            self.resize = None;
        }
    }
    pub fn toggle(&mut self, now: Instant) -> bool {
        self.set_open(!self.open, now);
        self.open
    }
    pub fn step_reveal(&mut self, now: Instant) -> bool {
        self.reveal.step(now)
    }
    pub fn settle_reveal(&mut self) {
        self.reveal.settle();
    }
    pub fn has_map(&self) -> bool {
        self.map_coordinates().is_some()
    }
    /// Validated GPS coordinates from the displayed document, if present.
    pub fn map_coordinates(&self) -> Option<(f64, f64)> {
        let info = self.info.as_deref()?;
        match (info.latitude, info.longitude) {
            (Some(lat), Some(lng)) if is_usable_gps(lat, lng) => Some((lat, lng)),
            _ => None,
        }
    }
    pub fn sidebar_width(&self, l: Layout) -> f32 {
        sidebar_width_for(l.w, self.width)
    }
    pub fn preferred_width(&self) -> f32 {
        self.width
    }
    pub fn set_preferred_width(&mut self, width: f32) {
        if width.is_finite() && width >= MIN_PANEL_WIDTH {
            self.width = width;
        }
    }
    pub fn file_actions_ready(&self) -> bool {
        self.open && self.pending.is_none() && self.has_info()
    }
    pub fn refresh_pending(&self) -> bool {
        self.pending.is_some()
    }
    /// Logical horizontal space the docked sidebar takes from the image area.
    pub fn inset(&self, window_w: f32) -> f32 {
        if self.is_visual() {
            self.progress() * (sidebar_width_for(window_w, self.width) + PANEL_MARGIN * 2.)
        } else {
            0.
        }
    }
    pub fn resting_rect(&self, l: Layout) -> Rect {
        default_panel_rect(l, self.sidebar_width(l), 1.)
    }
    pub fn panel_rect(&self, l: Layout) -> Rect {
        default_panel_rect(l, self.sidebar_width(l), self.progress())
    }
    pub fn is_resizing(&self) -> bool {
        self.resize.is_some()
    }
    pub fn start_resize(&mut self, pointer_x: f32, l: Layout) {
        self.resize = Some(ResizeState {
            start_x: pointer_x,
            start_width: self.sidebar_width(l),
        });
    }
    pub fn resize_to(&mut self, pointer_x: f32, l: Layout, lang: usize) -> bool {
        let Some(state) = self.resize else {
            return false;
        };
        let target = sidebar_width_for(l.w, state.start_width + (pointer_x - state.start_x));
        if (target - self.sidebar_width(l)).abs() > 0.05 {
            self.width = target;
            self.sync_layout(l, lang);
            true
        } else {
            false
        }
    }
    pub fn finish_resize(&mut self) -> bool {
        self.resize.take().is_some()
    }
    pub fn set_live(&mut self, id: u64, details: crate::motion::VideoInfo) {
        self.latest_live = Some((id, details));
        if self.request_id == id && self.pending.is_none() {
            self.sync_live();
            self.content_rev = self.content_rev.wrapping_add(1);
        }
    }
    // The Live probe can finish before or after EXIF. Keep the badge and the
    // video section bound to the same document, including during a resize.
    fn sync_live(&mut self) {
        self.live = self
            .latest_live
            .as_ref()
            .filter(|(id, _)| *id == self.request_id)
            .map(|(_, video)| video.clone());
    }
    pub fn begin_loading(&mut self, id: u64, path: &Path, dims: Option<(u32, u32)>) {
        self.request_id = id;
        self.sync_live();
        self.pending = None;
        self.loading = true;
        self.failed = false;
        self.scroll = 0.;
        self.spin = 0.;
        self.spin_start = Some(Instant::now());
        self.info = Some(Arc::new(basic_info(path, dims)));
        self.content_rev = self.content_rev.wrapping_add(1);
    }
    /// Keeps the current document on screen while the next image's info is
    /// read, so fast navigation swaps content in one step with no loading
    /// flash. A delayed timer promotes it to a loading state if the read is
    /// genuinely slow.
    pub fn begin_refresh(&mut self, id: u64, path: &Path) {
        self.request_id = id;
        self.pending = Some(PendingInfo {
            id,
            path: path.to_path_buf(),
        });
        self.loading = false;
        self.failed = false;
    }
    pub fn promote_pending(&mut self) -> bool {
        let Some(pending) = self.pending.take() else {
            return false;
        };
        if pending.id != self.request_id {
            return false;
        }
        self.loading = true;
        self.failed = false;
        self.spin = 0.;
        self.spin_start = Some(Instant::now());
        self.scroll = 0.;
        self.info = Some(Arc::new(basic_info(&pending.path, None)));
        self.sync_live();
        self.content_rev = self.content_rev.wrapping_add(1);
        true
    }
    pub fn on_reply(&mut self, id: u64, info: Option<Arc<ImageInfo>>) -> bool {
        if id != self.request_id {
            return false;
        }
        let pending = self.pending.take().filter(|pending| pending.id == id);
        if !self.loading && pending.is_none() {
            return false;
        }
        if pending.is_some() {
            self.scroll = 0.;
        }
        self.sync_live();
        self.loading = false;
        self.spin_start = None;
        match info {
            Some(info) => {
                self.info = Some(info);
                self.failed = false;
            }
            None => {
                self.failed = true;
                if let Some(pending) = &pending {
                    self.info = Some(Arc::new(basic_info(&pending.path, None)));
                }
            }
        }
        self.content_rev = self.content_rev.wrapping_add(1);
        true
    }
    pub fn mark_failed(&mut self) {
        self.pending = None;
        self.loading = false;
        self.spin_start = None;
        self.failed = true;
        self.content_rev = self.content_rev.wrapping_add(1);
    }
    /// Rebuild the wrapped document only when the info content or text column
    /// width changes. Scrolling, hover and slide animation reuse this layout.
    pub fn sync_layout(&mut self, l: Layout, lang: usize) {
        let panel = self.resting_rect(l);
        let width = text_column_width(panel);
        if self.layout_rev != self.content_rev || self.layout_width.to_bits() != width.to_bits() {
            let mut doc = self
                .info
                .as_deref()
                .map(|info| build_doc(info, lang, self.loading))
                .unwrap_or_default();
            if let Some(video) = self.live.as_ref().and_then(|v| video_section(v, lang)) {
                doc.push(video);
            }
            self.layout = layout_doc(&doc, width, status_for(self, lang));
            self.layout_width = width;
            self.layout_rev = self.content_rev;
        }
        // A height-only window resize can also shrink the scroll range.
        self.scroll = self.scroll.clamp(0., max_scroll(self, l));
    }
    pub fn advance_spinner(&mut self, now: Instant) -> bool {
        if !self.loading {
            return false;
        }
        let elapsed = self
            .spin_start
            .map(|start| now.saturating_duration_since(start).as_secs_f32())
            .unwrap_or(0.);
        self.spin = (elapsed * 4.5).rem_euclid(std::f32::consts::TAU);
        true
    }
    pub fn scroll_by(&mut self, delta: f32, max: f32) -> bool {
        if !delta.is_finite() {
            return false;
        }
        let next = (self.scroll + delta).clamp(0., max.max(0.));
        if (next - self.scroll).abs() > 0.01 {
            self.scroll = next;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ImageKind {
    #[default]
    Unknown,
    Jpeg,
    Png,
    Webp,
    Gif,
    Heif,
    Tiff,
    Bmp,
    Other(String),
}

impl ImageKind {
    pub fn label(&self, lang: usize) -> String {
        match self {
            Self::Unknown => GALLERY_INFO_PHOTO[lang].to_string(),
            Self::Jpeg => GALLERY_FMT_JPEG[lang].to_string(),
            Self::Png => GALLERY_FMT_PNG[lang].to_string(),
            Self::Webp => GALLERY_FMT_WEBP[lang].to_string(),
            Self::Gif => GALLERY_FMT_GIF[lang].to_string(),
            Self::Heif => GALLERY_FMT_HEIF[lang].to_string(),
            Self::Tiff => GALLERY_FMT_TIFF[lang].to_string(),
            Self::Bmp => GALLERY_FMT_BMP[lang].to_string(),
            Self::Other(ext) if !ext.is_empty() => ext.clone(),
            Self::Other(_) => GALLERY_INFO_PHOTO[lang].to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageInfo {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub kind: ImageKind,
    pub width: u32,
    pub height: u32,
    pub captured_at: Option<String>,
    pub modified_at: Option<String>,
    pub added_at: Option<String>,
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub author: Option<String>,
    pub iso: Option<String>,
    pub shutter: Option<String>,
    pub aperture: Option<String>,
    pub equiv_focal: Option<String>,
    pub physical_focal: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub altitude: Option<f64>,
    pub gif: bool,
}

impl Default for ImageInfo {
    fn default() -> Self {
        Self {
            name: String::new(),
            path: String::new(),
            size: 0,
            kind: ImageKind::Unknown,
            width: 0,
            height: 0,
            captured_at: None,
            modified_at: None,
            added_at: None,
            camera: None,
            lens: None,
            author: None,
            iso: None,
            shutter: None,
            aperture: None,
            equiv_focal: None,
            physical_focal: None,
            latitude: None,
            longitude: None,
            altitude: None,
            gif: false,
        }
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub fn basic_info(path: &Path, dims: Option<(u32, u32)>) -> ImageInfo {
    let metadata = std::fs::metadata(path).ok();
    let (size, modified_at, added_at) = match &metadata {
        Some(meta) => (
            meta.file_size(),
            filetime_string(meta.last_write_time()),
            filetime_string(meta.creation_time()),
        ),
        None => (0, None, None),
    };
    let kind = kind_from_extension(path);
    let gif = kind == ImageKind::Gif;
    let (width, height) = dims.unwrap_or((0, 0));
    ImageInfo {
        name: display_name(path),
        path: path.to_string_lossy().into_owned(),
        size,
        kind,
        width,
        height,
        modified_at,
        added_at,
        gif,
        ..Default::default()
    }
}

fn local_time(value: u64) -> Option<SYSTEMTIME> {
    if value == 0 {
        return None;
    }
    let ft = FILETIME {
        dwLowDateTime: value as u32,
        dwHighDateTime: (value >> 32) as u32,
    };
    unsafe {
        let mut local = FILETIME::default();
        if FileTimeToLocalFileTime(&ft, &mut local).is_err() {
            return None;
        }
        let mut system = SYSTEMTIME::default();
        if FileTimeToSystemTime(&local, &mut system).is_err() || system.wYear == 0 {
            return None;
        }
        Some(system)
    }
}

fn filetime_string(value: u64) -> Option<String> {
    let system = local_time(value)?;
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        system.wYear, system.wMonth, system.wDay, system.wHour, system.wMinute
    ))
}

fn date_key(parts: [u16; 6]) -> Option<u64> {
    let [year, month, day, hour, minute, second] = parts;
    if year == 0
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(
        parts
            .into_iter()
            .fold(0, |n, part| n * 100 + u64::from(part)),
    )
}

fn exif_sort_key(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if !raw.is_ascii() || raw.len() < 19 {
        return None;
    }
    date_key([
        raw[..4].parse().ok()?,
        raw[5..7].parse().ok()?,
        raw[8..10].parse().ok()?,
        raw[11..13].parse().ok()?,
        raw[14..16].parse().ok()?,
        raw[17..19].parse().ok()?,
    ])
}

/// EXIF is in camera-local time. Compare to the same local wall clock used
/// in the panel, retaining seconds and skipping WIC decode entirely.
pub fn capture_sort_key(path: &Path) -> Option<u64> {
    if let Some(exif) = read_exif(path) {
        if let Some(key) = exif
            .date_original
            .as_deref()
            .and_then(exif_sort_key)
            .or_else(|| exif.datetime.as_deref().and_then(exif_sort_key))
        {
            return Some(key);
        }
    }
    let t = local_time(std::fs::metadata(path).ok()?.last_write_time())?;
    date_key([t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond])
}

fn read_head(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; limit];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}

fn kind_from_extension(path: &Path) -> ImageKind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "jfif" => ImageKind::Jpeg,
        "png" => ImageKind::Png,
        "webp" => ImageKind::Webp,
        "gif" => ImageKind::Gif,
        "heic" | "heif" => ImageKind::Heif,
        "tif" | "tiff" => ImageKind::Tiff,
        "bmp" => ImageKind::Bmp,
        "" => ImageKind::Unknown,
        other => ImageKind::Other(other.to_ascii_uppercase()),
    }
}

fn sniff_kind(head: &[u8], path: &Path) -> ImageKind {
    if head.len() >= 3 && head[0] == 0xFF && head[1] == 0xD8 && head[2] == 0xFF {
        return ImageKind::Jpeg;
    }
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return ImageKind::Png;
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return ImageKind::Gif;
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return ImageKind::Webp;
    }
    if head.starts_with(b"BM") {
        return ImageKind::Bmp;
    }
    if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        return ImageKind::Tiff;
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        let brand = &head[8..12];
        if matches!(
            brand,
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
        ) {
            return ImageKind::Heif;
        }
        if matches!(brand, b"avif" | b"avis") {
            return ImageKind::Other("AVIF".into());
        }
    }
    if head.len() >= 4 && head[0] == 0 && head[1] == 0 && head[2] == 1 && head[3] == 0 {
        return ImageKind::Other("ICO".into());
    }
    kind_from_extension(path)
}

pub fn read_image_info(path: &Path) -> Option<ImageInfo> {
    let metadata = std::fs::metadata(path).ok()?;
    let head = read_head(path, 32);
    let kind = match &head {
        Some(head) => sniff_kind(head, path),
        None => kind_from_extension(path),
    };
    let gif = kind == ImageKind::Gif;
    let mut info = ImageInfo {
        name: display_name(path),
        path: path.to_string_lossy().into_owned(),
        size: metadata.file_size(),
        kind,
        modified_at: filetime_string(metadata.last_write_time()),
        added_at: filetime_string(metadata.creation_time()),
        gif,
        ..Default::default()
    };

    let exif = read_exif(path);
    let (mut width, mut height, wic_orientation) = unsafe { frame_info(path) }.unwrap_or((0, 0, 1));
    let orientation = if wic_orientation > 1 {
        wic_orientation
    } else {
        exif.as_ref()
            .and_then(|e| e.orientation)
            .filter(|v| *v > 1)
            .unwrap_or(wic_orientation)
    };
    if width == 0 || height == 0 {
        if let Some(exif) = &exif {
            if let (Some(x), Some(y)) = (exif.pixel_x, exif.pixel_y) {
                width = x;
                height = y;
            }
        }
    }
    let source_width = width;
    if (5..=8).contains(&orientation) {
        std::mem::swap(&mut width, &mut height);
    }
    info.width = width;
    info.height = height;

    if let Some(exif) = exif {
        let camera = [exif.make.as_deref(), exif.model.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !camera.is_empty() {
            info.camera = Some(camera);
        }
        info.lens = clean(exif.lens);
        info.author = clean(exif.artist);
        info.captured_at = exif
            .date_original
            .as_deref()
            .and_then(format_exif_date)
            .or_else(|| exif.datetime.as_deref().and_then(format_exif_date));
        if let Some(iso) = exif.iso {
            info.iso = Some(iso.to_string());
        }
        info.shutter = exif.exposure.and_then(format_shutter);
        info.aperture = exif.f_number.map(|v| format!("f/{}", format_decimal1(v)));
        let equiv = exif.focal_35.filter(|v| *v > 0.).or_else(|| {
            equivalent_focal(
                exif.focal?,
                if source_width > 0 {
                    source_width as f64
                } else {
                    exif.pixel_x.unwrap_or(0) as f64
                },
                exif.focal_plane_x?,
                exif.focal_plane_unit,
            )
        });
        if let Some(equiv) = equiv {
            info.equiv_focal = Some(format!("{}mm", format_decimal1(equiv)));
        } else {
            info.physical_focal = exif.focal.map(|v| format!("{}mm", format_decimal1(v)));
        }
        if let (Some(lat), Some(lng)) = (exif.latitude, exif.longitude) {
            if is_usable_gps(lat, lng) {
                info.latitude = Some(lat);
                info.longitude = Some(lng);
            }
        }
        if let Some(altitude) = exif.altitude {
            if altitude.is_finite() && altitude != 0. {
                info.altitude = Some(altitude);
            }
        }
    }

    Some(info)
}

fn clean(value: Option<String>) -> Option<String> {
    value.and_then(|v| {
        let trimmed = v.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    })
}

fn is_usable_gps(latitude: f64, longitude: f64) -> bool {
    latitude.is_finite()
        && longitude.is_finite()
        && (-90. ..=90.).contains(&latitude)
        && (-180. ..=180.).contains(&longitude)
        && (latitude != 0. || longitude != 0.)
}

fn equivalent_focal(
    focal: f64,
    image_width: f64,
    plane_x_resolution: f64,
    plane_unit: Option<u16>,
) -> Option<f64> {
    if !(focal > 0. && image_width > 0. && plane_x_resolution > 0.) {
        return None;
    }
    let millimeters_per_unit = match plane_unit? {
        2 => 25.4,
        3 => 10.,
        4 => 1.,
        5 => 0.001,
        _ => return None,
    };
    let sensor_width = image_width / plane_x_resolution * millimeters_per_unit;
    if !sensor_width.is_finite() || sensor_width <= 0. {
        return None;
    }
    let equivalent = focal * 36. / sensor_width;
    (equivalent.is_finite() && (1. ..=1000.).contains(&equivalent)).then_some(equivalent)
}

fn format_decimal1(value: f64) -> String {
    let rounded = (value * 10.).round() / 10.;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{}", rounded.round() as i64)
    } else {
        format!("{:.1}", rounded)
    }
}

fn format_shutter(value: f64) -> Option<String> {
    if !value.is_finite() || value <= 0. {
        return None;
    }
    if value < 1. {
        let denominator = (1. / value).round().max(1.) as u64;
        Some(format!("1/{denominator}s"))
    } else {
        Some(format!("{}s", format_decimal1(value)))
    }
}

fn format_exif_date(raw: &str) -> Option<String> {
    let raw = raw.trim_matches('\0').trim();
    if raw.is_empty() {
        return None;
    }
    if raw.is_ascii() && raw.len() >= 16 {
        let b = raw.as_bytes();
        if b[4] == b':' && b[7] == b':' && (b[10] == b' ' || b[10] == b'T') && b[13] == b':' {
            return Some(format!(
                "{}-{}-{} {}",
                &raw[0..4],
                &raw[5..7],
                &raw[8..10],
                &raw[11..16]
            ));
        }
    }
    Some(
        raw.rsplit_once(':')
            .map(|(head, _)| head.to_string())
            .unwrap_or_else(|| raw.to_string()),
    )
}

fn format_size(size: u64) -> String {
    const KB: f64 = 1024.;
    const MB: f64 = 1024. * 1024.;
    const GB: f64 = 1024. * 1024. * 1024.;
    let bytes = size as f64;
    if bytes < KB {
        format!("{size} B")
    } else if bytes < MB {
        format!("{:.1} KB", bytes / KB)
    } else if bytes < GB {
        format!("{:.1} MB", bytes / MB)
    } else {
        format!("{:.1} GB", bytes / GB)
    }
}

fn format_resolution(width: u32, height: u32) -> String {
    let megapixels = f64::from(width) * f64::from(height) / 1_000_000.;
    format!("{width} × {height} · {megapixels:.1} MP")
}

unsafe fn frame_info(path: &Path) -> Option<(u32, u32, u16)> {
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
    let decoder = factory
        .CreateDecoderFromFilename(
            &HSTRING::from(path.as_os_str()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )
        .ok()?;
    if let Some((w, h)) = crate::gif::dimensions(&decoder) {
        return Some((w, h, 1));
    }
    let frame = decoder.GetFrame(0).ok()?;
    let (mut width, mut height) = (0u32, 0u32);
    frame.GetSize(&mut width, &mut height).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let mut orientation = 1u16;
    if let Ok(reader) = frame.GetMetadataQueryReader() {
        for key in [w!("/app1/ifd/{ushort=274}"), w!("/ifd/{ushort=274}")] {
            let mut value = PROPVARIANT::default();
            if reader.GetMetadataByName(key, &mut value).is_ok() {
                orientation = PropVariantToUInt16(&value).unwrap_or(1);
                let _ = PropVariantClear(&mut value);
                break;
            }
        }
    }
    Some((width, height, orientation))
}

// ---------------------------------------------------------------------------
// EXIF parsing (JPEG APP1, standalone TIFF, WebP EXIF chunk and PNG eXIf)
// ---------------------------------------------------------------------------

const TAG_MAKE: u16 = 0x010F;
const TAG_MODEL: u16 = 0x0110;
const TAG_ORIENTATION: u16 = 0x0112;
const TAG_DATETIME: u16 = 0x0132;
const TAG_ARTIST: u16 = 0x013B;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_GPS_IFD: u16 = 0x8825;
const TAG_EXPOSURE_TIME: u16 = 0x829A;
const TAG_F_NUMBER: u16 = 0x829D;
const TAG_ISO: u16 = 0x8827;
const TAG_DATETIME_ORIGINAL: u16 = 0x9003;
const TAG_FOCAL_LENGTH: u16 = 0x920A;
const TAG_PIXEL_X: u16 = 0xA002;
const TAG_PIXEL_Y: u16 = 0xA003;
const TAG_FOCAL_PLANE_X_RES: u16 = 0xA20E;
const TAG_FOCAL_PLANE_UNIT: u16 = 0xA210;
const TAG_FOCAL_LENGTH_35: u16 = 0xA405;
const TAG_LENS_MODEL: u16 = 0xA434;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

#[derive(Clone, Debug, Default)]
struct ExifData {
    make: Option<String>,
    model: Option<String>,
    lens: Option<String>,
    artist: Option<String>,
    date_original: Option<String>,
    datetime: Option<String>,
    orientation: Option<u16>,
    exposure: Option<f64>,
    f_number: Option<f64>,
    iso: Option<u32>,
    focal: Option<f64>,
    focal_35: Option<f64>,
    pixel_x: Option<u32>,
    pixel_y: Option<u32>,
    focal_plane_x: Option<f64>,
    focal_plane_unit: Option<u16>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    altitude: Option<f64>,
}

#[derive(Clone, Copy)]
struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    inline: [u8; 4],
}

fn type_size(typ: u16) -> Option<usize> {
    match typ {
        1 | 2 | 6 | 7 => Some(1),
        3 | 8 => Some(2),
        4 | 9 | 11 => Some(4),
        5 | 10 | 12 => Some(8),
        _ => None,
    }
}

fn u16_at(little: bool, b: &[u8], offset: usize) -> Option<u16> {
    let bytes = [*b.get(offset)?, *b.get(offset + 1)?];
    Some(if little {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    })
}

fn u32_at(little: bool, b: &[u8], offset: usize) -> Option<u32> {
    let bytes = [
        *b.get(offset)?,
        *b.get(offset + 1)?,
        *b.get(offset + 2)?,
        *b.get(offset + 3)?,
    ];
    Some(if little {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    })
}

fn parse_ifd<R: FnMut(u32, usize) -> Option<Vec<u8>>>(
    little: bool,
    read: &mut R,
    offset: u32,
) -> Option<Vec<Entry>> {
    let count_bytes = read(offset, 2)?;
    let count = u16_at(little, &count_bytes, 0)? as usize;
    if count > 512 {
        return None;
    }
    if count == 0 {
        return Some(Vec::new());
    }
    let bytes = count.checked_mul(12)?;
    let raw = read(offset.checked_add(2)?, bytes)?;
    if raw.len() < bytes {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    for chunk in raw.as_chunks::<12>().0 {
        entries.push(Entry {
            tag: u16_at(little, chunk, 0)?,
            typ: u16_at(little, chunk, 2)?,
            count: u32_at(little, chunk, 4)?,
            inline: [chunk[8], chunk[9], chunk[10], chunk[11]],
        });
    }
    Some(entries)
}

fn entry_bytes<R: FnMut(u32, usize) -> Option<Vec<u8>>>(
    little: bool,
    read: &mut R,
    entry: &Entry,
) -> Option<Vec<u8>> {
    let unit = type_size(entry.typ)?;
    let total = (entry.count as usize).checked_mul(unit)?;
    if total == 0 || total > 1_048_576 {
        return None;
    }
    if total <= 4 {
        Some(entry.inline[..total].to_vec())
    } else {
        let offset = u32_at(little, &entry.inline, 0)?;
        read(offset, total)
    }
}

fn entry_string<R: FnMut(u32, usize) -> Option<Vec<u8>>>(
    little: bool,
    read: &mut R,
    entry: &Entry,
) -> Option<String> {
    let bytes = entry_bytes(little, read, entry)?;
    let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn entry_u32<R: FnMut(u32, usize) -> Option<Vec<u8>>>(
    little: bool,
    read: &mut R,
    entry: &Entry,
) -> Option<u32> {
    let bytes = entry_bytes(little, read, entry)?;
    match entry.typ {
        1 | 7 => bytes.first().map(|v| u32::from(*v)),
        3 | 8 => u16_at(little, &bytes, 0).map(u32::from),
        4 | 9 => u32_at(little, &bytes, 0),
        5 | 10 => rational_at(little, &bytes, 0).map(|v| v.round().max(0.) as u32),
        _ => None,
    }
}

fn rational_at(little: bool, bytes: &[u8], offset: usize) -> Option<f64> {
    let numerator = u32_at(little, bytes, offset)?;
    let denominator = u32_at(little, bytes, offset + 4)?;
    if denominator == 0 {
        return None;
    }
    Some(f64::from(numerator) / f64::from(denominator))
}

fn entry_rational<R: FnMut(u32, usize) -> Option<Vec<u8>>>(
    little: bool,
    read: &mut R,
    entry: &Entry,
) -> Option<f64> {
    let bytes = entry_bytes(little, read, entry)?;
    match entry.typ {
        5 | 10 => rational_at(little, &bytes, 0),
        3 => u16_at(little, &bytes, 0).map(f64::from),
        4 => u32_at(little, &bytes, 0).map(f64::from),
        _ => None,
    }
}

fn entry_rationals<R: FnMut(u32, usize) -> Option<Vec<u8>>>(
    little: bool,
    read: &mut R,
    entry: &Entry,
) -> Option<Vec<f64>> {
    if entry.typ != 5 && entry.typ != 10 {
        return None;
    }
    let bytes = entry_bytes(little, read, entry)?;
    let count = (entry.count as usize).min(8);
    let mut values = Vec::with_capacity(count);
    for index in 0..count {
        values.push(rational_at(little, &bytes, index * 8)?);
    }
    Some(values)
}

fn dms_to_degrees(values: &[f64]) -> Option<f64> {
    let degrees = *values.first()?;
    let minutes = values.get(1).copied().unwrap_or(0.);
    let seconds = values.get(2).copied().unwrap_or(0.);
    let result = degrees + minutes / 60. + seconds / 3600.;
    result.is_finite().then_some(result)
}

fn parse_tiff<R: FnMut(u32, usize) -> Option<Vec<u8>>>(mut read: R) -> Option<ExifData> {
    let header = read(0, 8)?;
    let little = match header.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if u16_at(little, &header, 2)? != 42 {
        return None;
    }
    let ifd0_offset = u32_at(little, &header, 4)?;
    let ifd0 = parse_ifd(little, &mut read, ifd0_offset)?;
    let exif_offset = ifd0
        .iter()
        .find(|e| e.tag == TAG_EXIF_IFD)
        .and_then(|e| entry_u32(little, &mut read, e));
    let gps_offset = ifd0
        .iter()
        .find(|e| e.tag == TAG_GPS_IFD)
        .and_then(|e| entry_u32(little, &mut read, e));
    let exif_ifd = exif_offset
        .and_then(|offset| parse_ifd(little, &mut read, offset))
        .unwrap_or_default();
    let gps_ifd = gps_offset
        .and_then(|offset| parse_ifd(little, &mut read, offset))
        .unwrap_or_default();

    let find = |tag: u16| ifd0.iter().chain(exif_ifd.iter()).find(|e| e.tag == tag);
    let mut data = ExifData {
        make: find(TAG_MAKE).and_then(|e| entry_string(little, &mut read, e)),
        model: find(TAG_MODEL).and_then(|e| entry_string(little, &mut read, e)),
        lens: find(TAG_LENS_MODEL).and_then(|e| entry_string(little, &mut read, e)),
        artist: find(TAG_ARTIST).and_then(|e| entry_string(little, &mut read, e)),
        date_original: find(TAG_DATETIME_ORIGINAL).and_then(|e| entry_string(little, &mut read, e)),
        datetime: find(TAG_DATETIME).and_then(|e| entry_string(little, &mut read, e)),
        orientation: find(TAG_ORIENTATION)
            .and_then(|e| entry_u32(little, &mut read, e))
            .and_then(|v| u16::try_from(v).ok()),
        exposure: find(TAG_EXPOSURE_TIME).and_then(|e| entry_rational(little, &mut read, e)),
        f_number: find(TAG_F_NUMBER).and_then(|e| entry_rational(little, &mut read, e)),
        iso: find(TAG_ISO).and_then(|e| entry_u32(little, &mut read, e)),
        focal: find(TAG_FOCAL_LENGTH).and_then(|e| entry_rational(little, &mut read, e)),
        focal_35: find(TAG_FOCAL_LENGTH_35)
            .and_then(|e| entry_u32(little, &mut read, e))
            .filter(|v| *v > 0)
            .map(f64::from),
        pixel_x: find(TAG_PIXEL_X).and_then(|e| entry_u32(little, &mut read, e)),
        pixel_y: find(TAG_PIXEL_Y).and_then(|e| entry_u32(little, &mut read, e)),
        focal_plane_x: find(TAG_FOCAL_PLANE_X_RES)
            .and_then(|e| entry_rational(little, &mut read, e)),
        focal_plane_unit: find(TAG_FOCAL_PLANE_UNIT)
            .and_then(|e| entry_u32(little, &mut read, e))
            .and_then(|v| u16::try_from(v).ok()),
        ..Default::default()
    };

    let gps_find = |tag: u16| gps_ifd.iter().find(|e| e.tag == tag);
    let lat_ref = gps_find(1).and_then(|e| entry_string(little, &mut read, e));
    let lat_values = gps_find(2).and_then(|e| entry_rationals(little, &mut read, e));
    let lng_ref = gps_find(3).and_then(|e| entry_string(little, &mut read, e));
    let lng_values = gps_find(4).and_then(|e| entry_rationals(little, &mut read, e));
    if let (Some(lat_values), Some(lng_values)) = (lat_values, lng_values) {
        if let (Some(mut lat), Some(mut lng)) =
            (dms_to_degrees(&lat_values), dms_to_degrees(&lng_values))
        {
            if lat_ref
                .as_deref()
                .is_some_and(|r| r.trim().eq_ignore_ascii_case("S"))
            {
                lat = -lat;
            }
            if lng_ref
                .as_deref()
                .is_some_and(|r| r.trim().eq_ignore_ascii_case("W"))
            {
                lng = -lng;
            }
            if is_usable_gps(lat, lng) {
                data.latitude = Some(lat);
                data.longitude = Some(lng);
            }
        }
    }
    let altitude_ref = gps_find(5)
        .and_then(|e| entry_u32(little, &mut read, e))
        .unwrap_or(0);
    if let Some(altitude) = gps_find(6).and_then(|e| entry_rational(little, &mut read, e)) {
        let signed = if altitude_ref == 1 {
            -altitude
        } else {
            altitude
        };
        if signed.is_finite() && signed != 0. {
            data.altitude = Some(signed);
        }
    }
    Some(data)
}

fn parse_tiff_slice(data: &[u8]) -> Option<ExifData> {
    parse_tiff(|offset, len| {
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(len)?;
        data.get(start..end).map(|slice| slice.to_vec())
    })
}

fn read_at(file: &mut File, offset: u64, len: usize) -> Option<Vec<u8>> {
    if len > 1_048_576 {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buffer = vec![0u8; len];
    file.read_exact(&mut buffer).ok()?;
    Some(buffer)
}

fn read_exif(path: &Path) -> Option<ExifData> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 12];
    let read = file.read(&mut head).ok()?;
    let head = &head[..read];
    if head.len() >= 2 && head[0] == 0xFF && head[1] == 0xD8 {
        return read_jpeg_exif(&mut file);
    }
    if head.len() >= 4 && (head.starts_with(b"II*\0") || head.starts_with(b"MM\0*")) {
        return parse_tiff(|offset, len| read_at(&mut file, u64::from(offset), len));
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return read_webp_exif(&mut file);
    }
    if head.starts_with(&PNG_MAGIC) {
        return read_png_exif(&mut file);
    }
    None
}

fn read_jpeg_exif(file: &mut File) -> Option<ExifData> {
    file.seek(SeekFrom::Start(2)).ok()?;
    for _ in 0..512 {
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).ok()?;
        if byte[0] != 0xFF {
            return None;
        }
        loop {
            file.read_exact(&mut byte).ok()?;
            if byte[0] != 0xFF {
                break;
            }
        }
        let marker = byte[0];
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        let mut length_bytes = [0u8; 2];
        file.read_exact(&mut length_bytes).ok()?;
        let length = u16::from_be_bytes(length_bytes) as usize;
        if length < 2 {
            return None;
        }
        if marker == 0xE1 {
            let mut data = vec![0u8; length - 2];
            file.read_exact(&mut data).ok()?;
            if let Some(tiff) = data.strip_prefix(b"Exif\0\0") {
                if let Some(exif) = parse_tiff_slice(tiff) {
                    return Some(exif);
                }
            }
        } else {
            file.seek(SeekFrom::Current((length - 2) as i64)).ok()?;
        }
    }
    None
}

fn read_png_exif(file: &mut File) -> Option<ExifData> {
    file.seek(SeekFrom::Start(8)).ok()?;
    for _ in 0..256 {
        let mut header = [0u8; 8];
        file.read_exact(&mut header).ok()?;
        let length = u32::from_be_bytes(header[0..4].try_into().ok()?) as usize;
        let kind = &header[4..8];
        if kind == b"IEND" {
            return None;
        }
        if length > 16 * 1024 * 1024 {
            return None;
        }
        if kind == b"eXIf" {
            let mut data = vec![0u8; length];
            file.read_exact(&mut data).ok()?;
            return parse_tiff_slice(&data);
        }
        file.seek(SeekFrom::Current((length + 4) as i64)).ok()?;
    }
    None
}

fn read_webp_exif(file: &mut File) -> Option<ExifData> {
    file.seek(SeekFrom::Start(12)).ok()?;
    for _ in 0..256 {
        let mut header = [0u8; 8];
        file.read_exact(&mut header).ok()?;
        let kind = &header[0..4];
        let length = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
        if length > 16 * 1024 * 1024 {
            return None;
        }
        if kind == b"EXIF" {
            let mut data = vec![0u8; length];
            file.read_exact(&mut data).ok()?;
            let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(&data);
            return parse_tiff_slice(tiff);
        }
        let padded = length + (length & 1);
        file.seek(SeekFrom::Current(padded as i64)).ok()?;
    }
    None
}

// ---------------------------------------------------------------------------
// Background worker and session cache
// ---------------------------------------------------------------------------

pub struct Request {
    pub id: u64,
    pub path: PathBuf,
}

pub enum Reply {
    Info(u64, Option<Arc<ImageInfo>>),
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

pub struct InfoReader {
    pub replies: Receiver<Reply>,
    jobs: Sender<Request>,
    latest: Arc<Latest>,
}

impl InfoReader {
    pub fn send(&self, request: Request) -> bool {
        self.latest.set(request.id);
        self.jobs.send(request).is_ok()
    }
}

fn collapse<T>(mut current: T, rx: &Receiver<T>) -> T {
    while let Ok(newer) = rx.try_recv() {
        current = newer;
    }
    current
}

struct CachedInfo {
    stamp: FileStamp,
    info: Arc<ImageInfo>,
    used: u64,
}

struct InfoCache {
    entries: HashMap<PathBuf, CachedInfo>,
    clock: u64,
    limit: usize,
}

impl InfoCache {
    fn new(limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            limit,
        }
    }
    fn get(&mut self, path: &Path, stamp: Option<&FileStamp>) -> Option<Arc<ImageInfo>> {
        let Some(stamp) = stamp else {
            self.entries.remove(path);
            return None;
        };
        let fresh = self
            .entries
            .get(path)
            .is_some_and(|entry| entry.stamp == *stamp);
        if !fresh {
            self.entries.remove(path);
            return None;
        }
        self.clock += 1;
        let entry = self.entries.get_mut(path)?;
        entry.used = self.clock;
        Some(entry.info.clone())
    }
    fn insert(&mut self, path: PathBuf, stamp: FileStamp, info: Arc<ImageInfo>) {
        if self.limit == 0 {
            return;
        }
        self.clock += 1;
        self.entries.insert(
            path,
            CachedInfo {
                stamp,
                info,
                used: self.clock,
            },
        );
        while self.entries.len() > self.limit {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(path, _)| path.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}

pub fn worker(hwnd: HWND) -> InfoReader {
    let (jobs, job_rx) = channel::<Request>();
    let (results, replies) = channel::<Reply>();
    let latest = Arc::new(Latest::default());
    let worker_latest = latest.clone();
    let handle = hwnd.0 as usize;
    thread::spawn(move || {
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let mut cache = InfoCache::new(CACHE_LIMIT);
        while let Ok(job) = job_rx.recv() {
            let job = collapse(job, &job_rx);
            if !worker_latest.is_current(job.id) {
                continue;
            }
            let stamp = FileStamp::of(&job.path).ok();
            let cached = cache.get(&job.path, stamp.as_ref());
            let info = match cached {
                Some(info) => Some(info),
                None => {
                    let read = read_image_info(&job.path).map(Arc::new);
                    if let (Some(info), Some(stamp)) = (&read, stamp) {
                        cache.insert(job.path.clone(), stamp, info.clone());
                    }
                    read
                }
            };
            if !worker_latest.is_current(job.id) {
                continue;
            }
            let sent = results.send(Reply::Info(job.id, info)).is_ok()
                && unsafe {
                    PostMessageW(Some(HWND(handle as _)), READY, WPARAM(0), LPARAM(0)).is_ok()
                };
            if !sent {
                break;
            }
        }
        if initialized {
            unsafe { CoUninitialize() };
        }
    });
    InfoReader {
        replies,
        jobs,
        latest,
    }
}

// ---------------------------------------------------------------------------
// Document layout (pure logic)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub label: &'static str,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub cells: Vec<Cell>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

fn single(label: &'static str, value: String) -> Row {
    Row {
        cells: vec![Cell { label, value }],
    }
}

fn video_section(video: &crate::motion::VideoInfo, lang: usize) -> Option<Section> {
    let mut cells = Vec::new();
    if let Some((w, h)) = video.size {
        cells.push(Cell {
            label: EDITOR_RESOLUTION[lang],
            value: format!("{w} × {h}"),
        });
    }
    if let Some(seconds) = video.seconds {
        let cs = (seconds * 100.).round() as u64;
        cells.push(Cell {
            label: EDITOR_DURATION[lang],
            value: format!("{}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100),
        });
    }
    if let Some(codec) = &video.codec {
        cells.push(Cell {
            label: GALLERY_INFO_VIDEO_CODEC[lang],
            value: codec.clone(),
        });
    }
    if let Some(rate) = video.fps {
        let rate = format!("{rate:.2}");
        cells.push(Cell {
            label: LIVE_AVERAGE_FRAME_RATE[lang],
            value: format!("{} fps", rate.trim_end_matches('0').trim_end_matches('.')),
        });
    }
    (!cells.is_empty()).then(|| Section {
        title: LIVE_VIDEO[lang],
        rows: cells
            .chunks(2)
            .map(|pair| Row {
                cells: pair.to_vec(),
            })
            .collect(),
    })
}

pub fn build_doc(info: &ImageInfo, lang: usize, loading: bool) -> Vec<Section> {
    let mut sections = Vec::new();

    let mut basic = Vec::new();
    if !info.name.is_empty() {
        basic.push(single(GALLERY_SORT_NAME[lang], info.name.clone()));
    }
    if !info.path.is_empty() {
        basic.push(single(GALLERY_SORT_PATH[lang], info.path.clone()));
    }
    basic.push(Row {
        cells: vec![
            Cell {
                label: GALLERY_SORT_SIZE[lang],
                value: format_size(info.size),
            },
            Cell {
                label: GALLERY_INFO_TYPE[lang],
                value: info.kind.label(lang),
            },
        ],
    });
    if info.width > 0 && info.height > 0 {
        basic.push(single(
            EDITOR_RESOLUTION[lang],
            format_resolution(info.width, info.height),
        ));
    } else if !loading {
        basic.push(single(
            EDITOR_RESOLUTION[lang],
            STATE_UNKNOWN[lang].to_string(),
        ));
    }
    sections.push(Section {
        title: GALLERY_INFO_BASIC[lang],
        rows: basic,
    });

    let mut time_rows = Vec::new();
    if info.captured_at.is_some() || info.modified_at.is_some() {
        let mut cells = Vec::new();
        if let Some(value) = &info.captured_at {
            cells.push(Cell {
                label: GALLERY_SORT_DATE_TAKEN[lang],
                value: value.clone(),
            });
        }
        if let Some(value) = &info.modified_at {
            cells.push(Cell {
                label: GALLERY_SORT_DATE_MODIFIED[lang],
                value: value.clone(),
            });
        }
        time_rows.push(Row { cells });
    }
    if let Some(added) = &info.added_at {
        if Some(added) != info.modified_at.as_ref() && Some(added) != info.captured_at.as_ref() {
            time_rows.push(single(GALLERY_INFO_DATE_ADDED[lang], added.clone()));
        }
    }
    if !time_rows.is_empty() {
        sections.push(Section {
            title: GALLERY_INFO_TIME[lang],
            rows: time_rows,
        });
    }

    let mut capture = Vec::new();
    if info.camera.is_some() || info.lens.is_some() {
        let mut cells = Vec::new();
        if let Some(value) = &info.camera {
            cells.push(Cell {
                label: GALLERY_INFO_CAMERA[lang],
                value: value.clone(),
            });
        }
        if let Some(value) = &info.lens {
            cells.push(Cell {
                label: GALLERY_INFO_LENS[lang],
                value: value.clone(),
            });
        }
        capture.push(Row { cells });
    }
    if let Some(value) = &info.author {
        capture.push(single(GALLERY_INFO_AUTHOR[lang], value.clone()));
    }
    let mut exif_cells = Vec::new();
    if let Some(value) = &info.iso {
        exif_cells.push(Cell {
            label: GALLERY_EXIF_ISO[lang],
            value: value.clone(),
        });
    }
    if let Some(value) = &info.shutter {
        exif_cells.push(Cell {
            label: GALLERY_EXIF_SHUTTER[lang],
            value: value.clone(),
        });
    }
    if let Some(value) = &info.aperture {
        exif_cells.push(Cell {
            label: GALLERY_EXIF_APERTURE[lang],
            value: value.clone(),
        });
    }
    if let Some(value) = &info.equiv_focal {
        exif_cells.push(Cell {
            label: GALLERY_EXIF_EQUIV_FOCAL[lang],
            value: value.clone(),
        });
    } else if let Some(value) = &info.physical_focal {
        exif_cells.push(Cell {
            label: GALLERY_EXIF_FOCAL[lang],
            value: value.clone(),
        });
    }
    for chunk in exif_cells.chunks(2) {
        capture.push(Row {
            cells: chunk.to_vec(),
        });
    }
    if !capture.is_empty() {
        sections.push(Section {
            title: GALLERY_INFO_CAPTURE[lang],
            rows: capture,
        });
    }

    let mut location = Vec::new();
    if let (Some(lat), Some(lng)) = (info.latitude, info.longitude) {
        if is_usable_gps(lat, lng) {
            location.push(single(
                GALLERY_INFO_POSITION[lang],
                format!("{lat:.5}, {lng:.5}"),
            ));
        }
    }
    if let Some(altitude) = info.altitude {
        if altitude.is_finite() && altitude != 0. {
            location.push(single(
                GALLERY_INFO_ALTITUDE[lang],
                format!("{altitude:.1}m"),
            ));
        }
    }
    if !location.is_empty() {
        sections.push(Section {
            title: GALLERY_INFO_LOCATION[lang],
            rows: location,
        });
    }
    sections
}

fn char_width(c: char, size: f32) -> f32 {
    if c == '\t' {
        size * 1.5
    } else if c.is_whitespace() {
        size * 0.32
    } else if c as u32 >= 0x2E80 {
        size
    } else if c.is_ascii_uppercase() {
        size * 0.66
    } else {
        size * 0.58
    }
}

fn estimate_width(text: &str, size: f32) -> f32 {
    text.chars().map(|c| char_width(c, size)).sum()
}

pub fn wrap_lines(text: &str, width: f32, size: f32) -> Vec<String> {
    let width = width.max(1.);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut current = String::new();
        let mut current_width = 0.;
        for ch in paragraph.chars() {
            let w = char_width(ch, size);
            if current_width + w > width && !current.is_empty() {
                // Keep path components together. Hard-wrap a component only
                // when it cannot fit on a line of its own.
                if let Some(end) = current.rfind(['\\', '/']) {
                    let tail = current.split_off(end + 1);
                    lines.push(std::mem::replace(&mut current, tail));
                    current_width = estimate_width(&current, size);
                } else {
                    lines.push(std::mem::take(&mut current));
                    current_width = 0.;
                }
            }
            current.push(ch);
            current_width += w;
        }
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Section {
        x: f32,
        y: f32,
        width: f32,
        text: &'static str,
    },
    Label {
        x: f32,
        y: f32,
        width: f32,
        text: &'static str,
    },
    Value {
        x: f32,
        y: f32,
        width: f32,
        text: String,
    },
    Status {
        x: f32,
        y: f32,
        width: f32,
        text: &'static str,
        loading: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DocLayout {
    pub items: Vec<Item>,
    pub height: f32,
}

pub fn layout_doc(doc: &[Section], width: f32, status: Option<(&'static str, bool)>) -> DocLayout {
    let width = width.max(1.);
    let mut items = Vec::new();
    let mut y = 0.;
    for (index, section) in doc.iter().enumerate() {
        if index > 0 {
            y += SECTION_GAP;
        }
        items.push(Item::Section {
            x: 0.,
            y,
            width,
            text: section.title,
        });
        y += SECTION_HEIGHT + SECTION_AFTER;
        for row in &section.rows {
            let count = row.cells.len().max(1);
            let col_width = if count == 1 {
                width
            } else {
                ((width - COL_GAP) / 2.).max(1.)
            };
            let mut row_height: f32 = 0.;
            for (column, cell) in row.cells.iter().enumerate() {
                let x = if count == 1 {
                    0.
                } else {
                    column as f32 * (col_width + COL_GAP)
                };
                let lines = wrap_lines(&cell.value, col_width, VALUE_FONT_SIZE);
                items.push(Item::Label {
                    x,
                    y,
                    width: col_width,
                    text: cell.label,
                });
                let mut line_y = y + LABEL_HEIGHT;
                for line in lines {
                    items.push(Item::Value {
                        x,
                        y: line_y,
                        width: col_width,
                        text: line,
                    });
                    line_y += VALUE_LINE_HEIGHT;
                }
                row_height = row_height.max(LABEL_HEIGHT + line_y - (y + LABEL_HEIGHT));
            }
            y += row_height + ROW_GAP;
        }
        if !section.rows.is_empty() {
            y -= ROW_GAP;
        }
    }
    if let Some((text, loading)) = status {
        if !doc.is_empty() {
            y += 14.;
        } else {
            y += 4.;
        }
        items.push(Item::Status {
            x: 0.,
            y,
            width,
            text,
            loading,
        });
        y += STATUS_HEIGHT;
    }
    DocLayout {
        items,
        height: y.max(0.),
    }
}

fn status_for(state: &InfoState, lang: usize) -> Option<(&'static str, bool)> {
    if state.loading {
        Some((GALLERY_READING_MEDIA_INFO[lang], true))
    } else if state.failed {
        Some((GALLERY_READ_MEDIA_FAILED[lang], false))
    } else {
        None
    }
}

pub fn max_scroll(state: &InfoState, l: Layout) -> f32 {
    let panel = state.resting_rect(l);
    let viewport = content_viewport(panel, state.has_map());
    (state.layout.height - viewport.height).max(0.)
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

fn d2d_rect(rect: Rect) -> windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
    windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
        left: rect.left,
        top: rect.top,
        right: rect.right(),
        bottom: rect.bottom(),
    }
}

pub(crate) unsafe fn draw(painter: &mut Painter, m: &Model, l: Layout, palette: &Palette) {
    let state = &m.info;
    if !state.is_visual() || m.files.is_empty() {
        return;
    }
    let progress = state.progress();
    if progress <= 0.001 {
        return;
    }
    let panel = state.panel_rect(l);
    if panel.width <= 1. || panel.height <= 1. {
        return;
    }
    let base_alpha = painter.alpha();
    painter.set_alpha(base_alpha * progress);
    let dark = m.theme.dark();
    // Docked sidebar surface: beside the canvas, so no backdrop sampling is
    // needed. A near-opaque themed card keeps the reading surface steady and
    // cheap while the sidebar pushes the image area on open/close.
    if m.high_contrast {
        painter.fill_alpha(d2d_rect(panel), PANEL_RADIUS, palette.canvas, 1.);
    } else {
        let (tint, _) = paint::frosted_tint(dark);
        painter.fill_alpha(
            d2d_rect(panel),
            PANEL_RADIUS,
            tint,
            if dark { 0.92 } else { 0.96 },
        );
    }
    painter.stroke_alpha(d2d_rect(panel), PANEL_RADIUS, palette.divider, 0.9, 1.);

    let lang = m.lang;
    let close = close_rect(panel);
    let close_hover = close.contains(m.mouse);
    let title_left = panel.left + PAD_X;
    let title_top = panel.top + PAD_TOP;
    let title = GALLERY_INFO_IMAGE[lang];
    let mut tags: Vec<&'static str> = Vec::new();
    if state.live.is_some() {
        tags.push("Live");
    }
    if state.info.as_deref().is_some_and(|info| info.gif) {
        tags.push("GIF");
    }
    let tag_widths: Vec<f32> = tags
        .iter()
        .map(|tag| (estimate_width(tag, TAG_FONT_SIZE) * 1.08 + 18.).max(TAG_MIN_WIDTH))
        .collect();
    let tags_total: f32 = tag_widths.iter().sum::<f32>()
        + if tag_widths.is_empty() {
            0.
        } else {
            TAG_GAP * (tag_widths.len() - 1) as f32
        };
    let title_available =
        (panel.left + panel.width - CLOSE_RIGHT - CLOSE_SIZE - 8. - title_left).max(1.);
    let tags_space = if tags.is_empty() { 0. } else { tags_total + 8. };
    let title_width = (estimate_width(title, TITLE_FONT_SIZE) * 1.08 + 2.)
        .min((title_available - tags_space).max(1.));
    painter.info_text(
        title,
        title_left,
        title_top,
        title_width,
        HEADER_HEIGHT,
        paint::INFO_TITLE_FONT,
        palette.ink,
    );
    if !tags.is_empty() {
        let mut x = title_left + title_width + 8.;
        let tag_top = title_top + (HEADER_HEIGHT - TAG_HEIGHT) / 2.;
        for (tag, width) in tags.iter().zip(tag_widths.iter().copied()) {
            let rect = Rect {
                left: x,
                top: tag_top,
                width,
                height: TAG_HEIGHT,
            };
            painter.fill_alpha(d2d_rect(rect), 6., palette.accent, 0.14);
            painter.stroke_alpha(d2d_rect(rect), 6., palette.accent, 0.36, 1.);
            painter.info_text(
                tag,
                rect.left,
                rect.top,
                rect.width,
                rect.height,
                paint::INFO_TAG_FONT,
                palette.accent,
            );
            x += width + TAG_GAP;
        }
    }
    if close_hover {
        painter.fill_alpha(
            d2d_rect(close),
            8.,
            palette.hover,
            if dark { 0.55 } else { 0.7 },
        );
    }
    let close_center = close.center();
    let color = if close_hover {
        palette.ink
    } else {
        palette.muted
    };
    let half = 4.2;
    painter.line(
        close_center.0 - half,
        close_center.1 - half,
        close_center.0 + half,
        close_center.1 + half,
        color,
        0.95,
        1.4,
    );
    painter.line(
        close_center.0 + half,
        close_center.1 - half,
        close_center.0 - half,
        close_center.1 + half,
        color,
        0.95,
        1.4,
    );
    let ready = state.file_actions_ready() && m.image_ready();
    for (button, label) in
        file_buttons(panel)
            .into_iter()
            .zip([NAME_BUTTON, PATH_BUTTON, LOCATE_BUTTON])
    {
        let hover = ready && button.contains(m.mouse);
        if hover {
            painter.fill_alpha(
                d2d_rect(Rect {
                    left: button.x - button.width / 2. + 1.,
                    top: button.y - button.height / 2. + 2.,
                    width: button.width - 2.,
                    height: button.height - 4.,
                }),
                7.,
                palette.accent,
                0.10,
            );
        }
        painter.text_scaled_in(
            label[lang],
            button.x,
            button.y,
            button.width,
            button.height,
            paint::TIP_FONT,
            if m.error {
                palette.disabled
            } else {
                palette.accent
            },
            m.dpi,
            m.press_scale(button.action),
        );
    }
    let divider = divider_y(panel);
    painter.line(
        panel.left + PAD_X,
        divider,
        panel.right() - PAD_X,
        divider,
        palette.divider,
        0.75,
        1.,
    );

    let viewport = content_viewport(panel, state.has_map());
    let layout = &state.layout;
    let max_scroll = (layout.height - viewport.height).max(0.);
    let scroll = state.scroll.clamp(0., max_scroll);
    let base_x = viewport.left;
    let base_y = viewport.top - scroll;
    painter.push_clip(d2d_rect(Rect {
        left: viewport.left,
        top: viewport.top,
        width: viewport.width,
        height: viewport.height,
    }));
    let tau = std::f32::consts::TAU;
    for item in &layout.items {
        match item {
            Item::Section { x, y, width, text } => painter.info_text(
                text,
                base_x + x,
                base_y + y,
                *width,
                SECTION_HEIGHT,
                paint::INFO_SECTION_FONT,
                palette.accent,
            ),
            Item::Label { x, y, width, text } => painter.info_text(
                text,
                base_x + x,
                base_y + y,
                *width,
                LABEL_HEIGHT,
                paint::INFO_LABEL_FONT,
                palette.muted,
            ),
            Item::Value { x, y, width, text } => painter.info_text(
                text,
                base_x + x,
                base_y + y,
                *width,
                VALUE_LINE_HEIGHT,
                paint::INFO_VALUE_FONT,
                palette.ink,
            ),
            Item::Status {
                x,
                y,
                width,
                text,
                loading,
            } => {
                let mut text_x = *x;
                if *loading {
                    let center_x = base_x + *x + 5.;
                    let center_y = base_y + *y + STATUS_HEIGHT / 2.;
                    for k in 0..3 {
                        let angle = state.spin + k as f32 * tau / 3.;
                        let px = center_x + angle.cos() * 3.4;
                        let py = center_y + angle.sin() * 3.4;
                        painter.fill_alpha(
                            d2d_rect(Rect {
                                left: px - 1.5,
                                top: py - 1.5,
                                width: 3.,
                                height: 3.,
                            }),
                            1.5,
                            palette.accent,
                            0.45 + 0.18 * k as f32,
                        );
                    }
                    text_x = *x + 18.;
                }
                painter.info_text(
                    text,
                    base_x + text_x,
                    base_y + *y,
                    (*width - text_x).max(1.),
                    STATUS_HEIGHT,
                    paint::INFO_HINT_FONT,
                    palette.muted,
                );
            }
        }
    }
    painter.pop_clip();

    if max_scroll > 0.5 {
        let track_top = viewport.top + 2.;
        let track_bottom = (viewport.top + viewport.height - 2.).max(track_top);
        let track_height = (track_bottom - track_top).max(1.);
        let thumb_height =
            (viewport.height / layout.height.max(1.) * track_height).clamp(24., track_height);
        let thumb_top = track_top + (scroll / max_scroll) * (track_height - thumb_height);
        let x = panel.right() - 12.;
        painter.fill_alpha(
            d2d_rect(Rect {
                left: x - 1.5,
                top: track_top,
                width: 3.,
                height: track_height,
            }),
            1.5,
            palette.divider,
            0.35,
        );
        painter.fill_alpha(
            d2d_rect(Rect {
                left: x - 1.5,
                top: thumb_top,
                width: 3.,
                height: thumb_height,
            }),
            1.5,
            palette.muted,
            0.6,
        );
    }
    // Subtle resize grip on the sidebar divider; the full right-edge strip is
    // the drag target.
    let grip_x = panel.right() - 5.;
    let grip_top = panel.top + CONTENT_TOP + (panel.height - CONTENT_TOP) / 2. - 16.;
    painter.fill_alpha(
        d2d_rect(Rect {
            left: grip_x,
            top: grip_top,
            width: 3.,
            height: 32.,
        }),
        1.5,
        palette.muted,
        0.55,
    );
    if state.map_coordinates().is_some() {
        let bar = map_rect(panel);
        let bar_center = bar.center();
        painter.line(
            panel.left + PAD_X,
            bar.top - 6.,
            panel.right() - PAD_X,
            bar.top - 6.,
            palette.divider,
            0.8,
            1.,
        );
        let map_hover = state.is_open() && bar.contains(m.mouse);
        if m.high_contrast {
            painter.fill_alpha(d2d_rect(bar), 8., palette.canvas, 1.);
        } else {
            painter.fill_alpha(
                d2d_rect(bar),
                8.,
                palette.accent,
                if map_hover { 0.18 } else { 0.10 },
            );
        }
        painter.stroke_alpha(d2d_rect(bar), 8., palette.accent, 0.55, 1.);
        painter.text_scaled_in(
            OPEN_IN_MAP[lang],
            bar_center.0,
            bar_center.1,
            bar.width - 12.,
            bar.height,
            paint::TIP_FONT,
            palette.accent,
            m.dpi,
            1.,
        );
    }
    if let Some(fb) = m.focused_button().filter(|fb| {
        matches!(
            fb.action,
            Action::CloseInfo
                | Action::CopyName
                | Action::CopyPath
                | Action::RevealFile
                | Action::OpenMap
        )
    }) {
        let ring = Rect {
            left: fb.x - fb.width / 2. - 2.,
            top: fb.y - fb.height / 2. - 2.,
            width: fb.width + 4.,
            height: fb.height + 4.,
        };
        painter.stroke_alpha(d2d_rect(ring), 9., palette.accent, 1., 2.);
    }
    painter.set_alpha(base_alpha);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn layout_at(w: f32, h: f32, full: bool) -> Layout {
        Layout {
            w,
            h,
            full,
            empty: false,
            multiple: false,
            left: 0.,
        }
    }

    fn sample_info() -> ImageInfo {
        ImageInfo {
            name: "IMG_2026.jpg".into(),
            path: r"D:\Pictures\Trip\IMG_2026.jpg".into(),
            size: 3_456_789,
            kind: ImageKind::Jpeg,
            width: 4032,
            height: 3024,
            captured_at: Some("2026-05-01 12:34".into()),
            modified_at: Some("2026-05-02 08:00".into()),
            added_at: Some("2026-05-03 09:15".into()),
            camera: Some("Apple iPhone 15 Pro".into()),
            lens: Some("iPhone 15 Pro back triple camera 6.765mm f/1.78".into()),
            author: Some("Alice".into()),
            iso: Some("100".into()),
            shutter: Some("1/125s".into()),
            aperture: Some("f/1.8".into()),
            equiv_focal: Some("24mm".into()),
            physical_focal: None,
            latitude: Some(39.90421),
            longitude: Some(116.40739),
            altitude: Some(43.21),
            gif: false,
        }
    }

    #[test]
    fn panel_docks_on_left_without_overlapping_content_column() {
        for (w, h, full) in [
            (560., 400., false),
            (1000., 760., false),
            (1366., 900., true),
            (430., 345., false),
        ] {
            let l = layout_at(w, h, full);
            let panel = panel_rect(l, 1.);
            assert!((panel.left - PANEL_MARGIN).abs() < 0.001);
            assert!((panel.bottom() - (h - PANEL_MARGIN)).abs() < 0.001);
            assert!((panel.top - (l.caption_height() + PANEL_MARGIN)).abs() < 0.001);
            assert!(panel.width <= PANEL_MAX_WIDTH);
            assert!(panel.width <= w - 2. * PANEL_MARGIN + 0.001);
            assert!(panel.height > 1.);
            // Default docked width leaves the minimum content column beside it.
            assert!(w - panel.right() >= MIN_CONTENT_WIDTH.min(w - 2. * PANEL_MARGIN) - 0.001);
            let close = close_rect(panel);
            assert!(close.left >= panel.left && close.right() <= panel.right());
            assert!(close.top >= panel.top && close.bottom() <= panel.top + CONTENT_TOP);
            let viewport = content_viewport(panel, false);
            assert!(viewport.top > panel.top && viewport.bottom() <= panel.bottom());
            let with_map = content_viewport(panel, true);
            assert!((viewport.bottom() - with_map.bottom() - MAP_BAR_HEIGHT).abs() < 0.001);
            let resize = resize_rect(panel);
            assert!(resize.left < panel.right() && resize.right() > panel.right());
            assert!(resize.top >= panel.top + CONTENT_TOP);
            assert_eq!(
                hit_test(panel, Point(resize.left + 1., resize.top + 10.), false),
                Some(PanelHit::Resize)
            );
            assert_eq!(
                hit_test(panel, close.center(), false),
                Some(PanelHit::Close)
            );
            assert_eq!(
                hit_test(panel, Point(panel.left + 30., panel.top + 90.), false),
                Some(PanelHit::Body)
            );
            // Slide-in starts fully off the left edge and pushes content only
            // after the card: the panel never enters the content column.
            let hidden = panel_rect(l, 0.);
            assert!(hidden.right() <= 0.001);
            let half = panel_rect(l, 0.5);
            assert!(half.left > hidden.left && half.left < panel.left);
            let inset_half = 0.5 * (panel.width + PANEL_MARGIN * 2.);
            assert!(half.right() < inset_half);
            assert!(panel.right() < panel.width + PANEL_MARGIN * 2.);
        }
    }

    #[test]
    fn sidebar_actions_fit_and_wait_for_the_current_document() {
        let mut state = InfoState::default();
        state.set_open(true, Instant::now());
        state.begin_loading(1, Path::new("a.jpg"), None);
        assert!(state.file_actions_ready());
        state.begin_refresh(2, Path::new("b.jpg"));
        assert!(!state.file_actions_ready());
        assert!(state.on_reply(2, Some(Arc::new(sample_info()))));
        assert!(state.file_actions_ready());
        let l = layout_at(1000., 680., false);
        for width in [MIN_PANEL_WIDTH, PANEL_MAX_WIDTH, 640.] {
            state.set_preferred_width(width);
            let panel = state.resting_rect(l);
            for b in file_buttons(panel) {
                assert!(b.x - b.width / 2. >= panel.left);
                assert!(b.x + b.width / 2. <= panel.right());
                assert!(b.y - b.height / 2. >= close_rect(panel).bottom());
                assert!(b.y + b.height / 2. < divider_y(panel));
                assert_eq!(file_action_at(panel, Point(b.x, b.y)), Some(b.action));
            }
        }
        assert!(state.sidebar_width(layout_at(560., 400., false)) < 640.);
        state.set_preferred_width(f32::NAN);
        state.set_preferred_width(-1.);
        assert_eq!(state.sidebar_width(l), 640.);
    }

    #[test]
    fn sidebar_width_drag_clamps_and_reflows() {
        let l = layout_at(1000., 760., false);
        let mut state = InfoState::default();
        assert_eq!(state.sidebar_width(l), PANEL_MAX_WIDTH);
        let max_width = sidebar_max_width(1000.);
        assert_eq!(max_width, 1000. - 24. - MIN_CONTENT_WIDTH);
        assert_eq!(state.inset(1000.), 0.);
        state.set_open(true, Instant::now());
        state.reveal.value = 1.;
        assert_eq!(state.inset(1000.), PANEL_MAX_WIDTH + PANEL_MARGIN * 2.);
        state.start_resize(360., l);
        assert!(state.is_resizing());
        assert!(state.resize_to(400., l, 0));
        assert_eq!(state.sidebar_width(l), 388.);
        assert!(state.resize_to(5000., l, 0));
        assert_eq!(state.sidebar_width(l), max_width);
        assert!(state.resize_to(0., l, 0));
        assert_eq!(state.sidebar_width(l), MIN_PANEL_WIDTH);
        assert!(state.finish_resize());
        assert!(!state.is_resizing());
        // Narrow windows clamp the preferred width down to protect content.
        let narrow = layout_at(560., 400., false);
        assert_eq!(
            state.sidebar_width(narrow),
            sidebar_width_for(560., MIN_PANEL_WIDTH)
        );
        assert!(state.sidebar_width(narrow) <= sidebar_max_width(560.) + 0.001);
    }

    #[test]
    fn sidebar_drag_rewraps_and_clamps_scroll_before_release() {
        let l = layout_at(1000., 420., false);
        let mut state = InfoState::default();
        let mut info = sample_info();
        info.path = format!("D:/{}IMG_2026.jpg", "旅行照片/Photos/".repeat(12));
        state.info = Some(Arc::new(info));
        state.sync_layout(l, 0);
        let initial_height = state.layout.height;
        state.start_resize(360., l);

        assert!(state.resize_to(232., l, 0));
        assert!(state.layout.height > initial_height);
        state.scroll = max_scroll(&state, l);
        let narrow_scroll = state.scroll;

        assert!(state.resize_to(660., l, 0));
        assert!(state.layout.height < initial_height);
        assert!(state.scroll < narrow_scroll);
        assert_eq!(state.scroll, max_scroll(&state, l));
        assert!(state.is_resizing());
        let wide = state.layout.clone();
        assert!(!state.resize_to(660., l, 0));
        state.finish_resize();
        state.sync_layout(l, 0);
        assert_eq!(state.layout, wide);
    }

    #[test]
    fn refresh_keeps_previous_document_until_reply_or_timeout() {
        let l = layout_at(1000., 760., false);
        let mut state = InfoState::default();
        let first = Arc::new(sample_info());
        state.begin_loading(1, Path::new(r"D:\Pictures\a.jpg"), None);
        assert!(state.on_reply(1, Some(first.clone())));
        state.sync_layout(l, 0);
        let first_height = state.layout.height;
        let first_rev = state.content_rev;

        // Fast switch: keep showing the old document, no loading layout.
        state.begin_refresh(2, Path::new(r"D:\Pictures\plain.jpg"));
        assert!(!state.loading && state.has_info());
        assert_eq!(state.content_rev, first_rev);
        state.sync_layout(l, 0);
        assert_eq!(state.layout.height, first_height);
        let plain = Arc::new(ImageInfo {
            name: "plain.jpg".into(),
            path: r"D:\Pictures\plain.jpg".into(),
            kind: ImageKind::Png,
            width: 100,
            height: 100,
            ..Default::default()
        });
        assert!(state.on_reply(2, Some(plain)));
        assert!(state.content_rev > first_rev);
        state.sync_layout(l, 0);
        assert!(state.layout.height < first_height);

        // Slow switch: timeout promotes to the basic loading layout.
        state.begin_refresh(3, Path::new(r"D:\Pictures\slow.jpg"));
        assert!(state.promote_pending());
        assert!(state.loading);
        assert!(state.info.as_ref().unwrap().name == "slow.jpg");
        assert!(!state.promote_pending());

        // Closing cancels pending refresh / loading state.
        state.begin_refresh(4, Path::new(r"D:\Pictures\late.jpg"));
        state.set_open(false, Instant::now());
        assert!(!state.loading);
        assert!(!state.on_reply(4, Some(first)));
    }

    #[test]
    fn reveal_animates_reversibly_and_stops() {
        let t0 = Instant::now();
        let mut state = InfoState::default();
        assert!(!state.is_open() && !state.is_visual() && !state.is_animating());
        state.set_open(true, t0);
        assert!(state.is_open() && state.is_visual() && state.is_animating());
        assert_eq!(state.progress(), 0.);
        let mid = t0 + Duration::from_millis(110);
        assert!(state.step_reveal(mid));
        let p = state.progress();
        assert!(p > 0. && p < 1.);
        state.set_open(false, mid);
        assert!(!state.is_open());
        assert!(state.step_reveal(mid + Duration::from_millis(40)));
        assert!(state.progress() < p);
        let end = mid + Duration::from_millis(REVEAL_MS as u64 + 10);
        assert!(!state.step_reveal(end));
        assert_eq!(state.progress(), 0.);
        assert!(!state.is_visual());
        state.set_open(true, end);
        let end2 = end + Duration::from_millis(REVEAL_MS as u64 + 10);
        assert!(!state.step_reveal(end2));
        assert_eq!(state.progress(), 1.);
        assert!(!state.is_animating());
    }

    #[test]
    fn state_accepts_only_current_reply_and_clamps_scroll() {
        let t0 = Instant::now();
        let info = Arc::new(sample_info());
        let mut state = InfoState::default();
        state.begin_loading(7, Path::new(r"D:\Pictures\a.jpg"), None);
        assert!(state.loading && !state.failed && state.info.is_some());
        assert!(!state.on_reply(6, Some(info.clone())));
        assert!(state.loading);
        assert!(state.on_reply(7, Some(info)));
        assert!(!state.loading && !state.failed && !state.is_animating());
        assert!(!state.on_reply(7, None));
        state.begin_loading(8, Path::new(r"D:\Pictures\b.jpg"), None);
        assert!(state.on_reply(8, None));
        assert!(state.failed && !state.loading);
        assert_eq!(state.info.as_ref().unwrap().name, "b.jpg");
        state.scroll = 0.;
        assert!(!state.scroll_by(-10., 100.));
        assert!(state.scroll_by(40., 100.));
        assert_eq!(state.scroll, 40.);
        assert!(state.scroll_by(500., 100.));
        assert_eq!(state.scroll, 100.);
        assert!(!state.advance_spinner(t0));
    }

    #[test]
    fn capture_order_keeps_seconds_and_falls_back_to_modified_time() {
        assert!(exif_sort_key("2026:11:30 09:30:10") < exif_sort_key("2026:11:30 09:30:11"));
        assert_eq!(exif_sort_key("0000:00:00 00:00:00"), None);
        assert_eq!(exif_sort_key("bad"), None);
        let path = Path::new("tests/fixtures/pattern.jpg");
        assert!(capture_sort_key(path).is_some());
    }

    #[test]
    fn formats_fields_like_mobile_info() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.0 GB");
        assert_eq!(format_resolution(4032, 3024), "4032 × 3024 · 12.2 MP");
        assert_eq!(format_shutter(0.008).as_deref(), Some("1/125s"));
        assert_eq!(format_shutter(2.).as_deref(), Some("2s"));
        assert_eq!(format_shutter(1.5).as_deref(), Some("1.5s"));
        assert_eq!(format_decimal1(1.78), "1.8");
        assert_eq!(format_decimal1(2.0), "2");
        assert_eq!(format_decimal1(4.25), "4.3");
        assert_eq!(
            format_exif_date("2026:05:01 12:34:56").as_deref(),
            Some("2026-05-01 12:34")
        );
        assert_eq!(format_exif_date("   "), None);
        assert_eq!(
            equivalent_focal(6.765, 4032., 4032. * 25.4 / 6.765, Some(2)).map(|v| v.round()),
            Some(36.)
        );
        assert_eq!(
            equivalent_focal(6.765, 4032., 4032. * 25.4 / (6.765 * 2.), Some(2)).map(|v| v.round()),
            Some(18.)
        );
        assert_eq!(equivalent_focal(6.765, 4032., 430.0, None), None);
        assert!(is_usable_gps(39.9, 116.4));
        assert!(!is_usable_gps(0., 0.));
        assert!(!is_usable_gps(91., 10.));
        assert!(!is_usable_gps(f64::NAN, 10.));
    }

    #[test]
    fn live_details_follow_the_visible_document_not_the_pending_request() {
        let mut state = InfoState::default();
        let photo = Arc::new(sample_info());
        let video = crate::motion::VideoInfo {
            size: Some((640, 360)),
            codec: Some("H.264".into()),
            seconds: Some(2.),
            fps: Some(29.97),
        };
        state.set_live(1, video.clone());
        state.begin_loading(1, Path::new("live.jpg"), None);
        assert!(state.on_reply(1, Some(photo.clone())));
        assert_eq!(state.live.as_ref(), Some(&video));
        state.begin_refresh(2, Path::new("still.jpg"));
        assert_eq!(state.live.as_ref(), Some(&video));
        assert!(state.on_reply(2, Some(photo.clone())));
        assert!(state.live.is_none());
        state.begin_refresh(3, Path::new("next.jpg"));
        state.set_live(3, video.clone());
        assert!(state.live.is_none());
        assert!(state.on_reply(3, Some(photo)));
        assert_eq!(state.live.as_ref(), Some(&video));
        state.begin_refresh(4, Path::new("slow.jpg"));
        assert!(state.promote_pending());
        assert!(state.live.is_none());
        for lang in 0..2 {
            let section = video_section(&video, lang).unwrap();
            assert_eq!(section.rows.len(), 2);
            assert_eq!(section.rows[0].cells[1].value, "0:02.00");
            assert_eq!(section.rows[1].cells[1].value, "29.97 fps");
            assert!(video_section(&Default::default(), lang).is_none());
        }
    }

    #[test]
    fn build_doc_hides_empty_sections_and_keeps_two_column_rows() {
        let mut info = sample_info();
        let doc = build_doc(&info, 0, false);
        let titles: Vec<_> = doc.iter().map(|s| s.title).collect();
        assert_eq!(titles, vec!["基本信息", "时间信息", "拍摄信息", "位置信息"]);
        let basic = &doc[0];
        assert_eq!(basic.rows[0].cells[0].value, "IMG_2026.jpg");
        assert_eq!(
            basic.rows[1].cells[0].value,
            r"D:\Pictures\Trip\IMG_2026.jpg"
        );
        let pair = &basic.rows[2];
        assert_eq!(pair.cells.len(), 2);
        assert_eq!(pair.cells[0].value, "3.3 MB");
        assert_eq!(pair.cells[1].value, "JPEG 图片");
        assert_eq!(basic.rows[3].cells[0].value, "4032 × 3024 · 12.2 MP");
        // Modified matches added? Here added is different, so time has two rows.
        let time = &doc[1];
        assert_eq!(time.rows[0].cells.len(), 2);
        assert_eq!(time.rows[1].cells[0].value, "2026-05-03 09:15");
        // EXIF items wrap in pairs; odd item stays single.
        let capture = &doc[2];
        assert_eq!(capture.rows.len(), 4); // camera|lens, author, ISO|shutter, aperture|equiv
        assert_eq!(capture.rows[2].cells.len(), 2);
        assert_eq!(capture.rows[3].cells.len(), 2);
        assert_eq!(doc[3].rows[0].cells[0].value, "39.90421, 116.40739");
        assert_eq!(doc[3].rows[1].cells[0].value, "43.2m");

        info.added_at = info.modified_at.clone();
        info.captured_at = None;
        info.latitude = None;
        info.longitude = None;
        info.altitude = Some(0.);
        info.camera = None;
        info.lens = None;
        info.author = None;
        info.iso = None;
        info.shutter = None;
        info.aperture = None;
        info.equiv_focal = None;
        info.physical_focal = Some("4.2mm".into());
        info.gif = true;
        let doc = build_doc(&info, 1, false);
        let titles: Vec<_> = doc.iter().map(|s| s.title).collect();
        assert_eq!(titles, vec!["Basic info", "Time", "Capture"]);
        assert_eq!(doc[1].rows.len(), 1);
        assert_eq!(doc[1].rows[0].cells[0].label, "Date modified");
        // Only one focal cell in the final odd row.
        let last = doc[2].rows.last().unwrap();
        assert_eq!(last.cells.len(), 1);
        assert_eq!(last.cells[0].label, "Focal length");
        assert_eq!(doc[0].rows[2].cells[1].value, "JPEG image");

        let loading = ImageInfo {
            name: "a.png".into(),
            path: "a.png".into(),
            size: 10,
            kind: ImageKind::Png,
            added_at: Some("2026-01-01 00:00".into()),
            modified_at: Some("2026-01-01 00:00".into()),
            ..Default::default()
        };
        let doc = build_doc(&loading, 0, true);
        assert_eq!(doc[0].rows.len(), 3); // no resolution row yet while loading
        let doc = build_doc(&loading, 0, false);
        assert_eq!(doc[0].rows[3].cells[0].value, "未知");
    }

    #[test]
    fn wrapping_and_layout_measure_long_paths_and_columns() {
        let path = r"D:\Photos\旅行\abcdefghijklmnopqrstuvwxyz.jpg";
        let wrapped = wrap_lines(path, 82., 13.);
        assert_eq!(wrapped.concat(), path);
        assert!(wrapped[0].ends_with('\\'));
        assert!(wrapped.iter().all(|s| estimate_width(s, 13.) <= 82.));
        let lines = wrap_lines("abcdefghijklmnopqrstuvwxyz", 30., 13.);
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|line| !line.is_empty()));
        let cjk = wrap_lines("中文路径很长需要折行显示", 40., 13.);
        assert!(cjk.len() >= 2);
        assert_eq!(wrap_lines("", 100., 13.), vec![String::new()]);

        let doc = build_doc(&sample_info(), 0, false);
        let layout = layout_doc(&doc, 300., None);
        assert!(layout.height > 200.);
        assert!(layout
            .items
            .iter()
            .any(|i| matches!(i, Item::Section { .. })));
        let narrow = layout_doc(&doc, 140., None);
        assert!(narrow.height > layout.height);
        // Two-column rows share width with a fixed gap and stay inside the column.
        let values: Vec<(f32, f32)> = narrow
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Value { x, width, .. } | Item::Label { x, width, .. } => Some((*x, *width)),
                _ => None,
            })
            .collect();
        assert!(values.iter().any(|(x, _)| *x > 0.));
        assert!(values
            .iter()
            .all(|(x, w)| *x >= 0. && *x + *w <= 140. + 0.001));
        // Status sits below content and loading adds a spinner row.
        let with_status = layout_doc(&doc, 300., Some(("Reading media info…", true)));
        assert!(with_status.height > layout.height);
        assert!(matches!(
            with_status.items.last(),
            Some(Item::Status { loading: true, .. })
        ));
        let empty = layout_doc(&[], 300., Some(("x", false)));
        assert_eq!(empty.height, STATUS_HEIGHT + 4.);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn max_scroll_tracks_content_and_viewport_height() {
        let l = layout_at(800., 500., false);
        let mut state = InfoState::default();
        state.info = Some(Arc::new(sample_info()));
        state.sync_layout(l, 0);
        let tall = max_scroll(&state, l);
        assert!(tall > 0.);
        let full = layout_at(800., 1400., false);
        assert_eq!(max_scroll(&state, full), 0.);
        state.scroll = tall;
        state.sync_layout(full, 0);
        assert_eq!(state.scroll, 0.);
        // Wider window keeps the panel at fixed width, so max scroll is unchanged.
        let wide = layout_at(1600., 500., false);
        assert_eq!(max_scroll(&state, wide), tall);
        // Narrow window clamps the sidebar width and increases scroll range.
        let narrow = layout_at(480., 500., false);
        assert!(max_scroll(&state, narrow) >= tall);
    }

    fn push16(out: &mut Vec<u8>, little: bool, v: u16) {
        out.extend_from_slice(&if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        });
    }
    fn push32(out: &mut Vec<u8>, little: bool, v: u32) {
        out.extend_from_slice(&if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        });
    }
    fn rational(out: &mut Vec<u8>, little: bool, numerator: u32, denominator: u32) -> u32 {
        let at = out.len() as u32;
        push32(out, little, numerator);
        push32(out, little, denominator);
        at
    }
    fn inline_u16(little: bool, value: u16) -> [u8; 4] {
        let bytes = if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        [bytes[0], bytes[1], 0, 0]
    }
    fn inline_ascii2(bytes: &[u8]) -> [u8; 4] {
        let mut out = [0u8; 4];
        for (index, byte) in bytes.iter().take(3).enumerate() {
            out[index] = *byte;
        }
        out
    }
    fn patch_entry(
        out: &mut [u8],
        pos: usize,
        little: bool,
        tag: u16,
        typ: u16,
        count: u32,
        value: u32,
    ) {
        let mut block = Vec::new();
        push16(&mut block, little, tag);
        push16(&mut block, little, typ);
        push32(&mut block, little, count);
        push32(&mut block, little, value);
        out[pos..pos + 12].copy_from_slice(&block);
    }
    fn patch_inline(
        out: &mut [u8],
        pos: usize,
        little: bool,
        tag: u16,
        typ: u16,
        count: u32,
        raw: [u8; 4],
    ) {
        let mut block = Vec::new();
        push16(&mut block, little, tag);
        push16(&mut block, little, typ);
        push32(&mut block, little, count);
        block.extend_from_slice(&raw);
        out[pos..pos + 12].copy_from_slice(&block);
    }

    fn build_minimal_tiff(little: bool) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(if little { b"II" } else { b"MM" });
        push16(&mut out, little, 42);
        push32(&mut out, little, 8);

        // IFD0: Make, Model, ExifIFD pointer, GPSIFD pointer.
        let ifd0_entries = out.len() + 2;
        push16(&mut out, little, 4);
        out.extend_from_slice(&[0u8; 4 * 12]);
        push32(&mut out, little, 0);

        let make_at = out.len() as u32;
        out.extend_from_slice(b"NeoLens\0");
        let model_at = out.len() as u32;
        out.extend_from_slice(b"X100\0");

        // Exif IFD: ExposureTime, FNumber, ISO, FocalLength, 35mm, LensModel.
        let exif_at = out.len() as u32;
        let exif_entries = out.len() + 2;
        push16(&mut out, little, 6);
        out.extend_from_slice(&[0u8; 6 * 12]);
        push32(&mut out, little, 0);

        let lens_at = out.len() as u32;
        out.extend_from_slice(b"Lens 35mm f/2\0");
        let exposure_at = rational(&mut out, little, 1, 100);
        let fnumber_at = rational(&mut out, little, 2, 1);
        let focal_at = rational(&mut out, little, 35, 1);

        // GPS IFD: refs, DMS triples and altitude.
        let gps_at = out.len() as u32;
        let gps_entries = out.len() + 2;
        push16(&mut out, little, 6);
        out.extend_from_slice(&[0u8; 6 * 12]);
        push32(&mut out, little, 0);

        let lat_at = out.len() as u32;
        for (n, d) in [(39u32, 1u32), (54, 1), (1516, 100)] {
            rational(&mut out, little, n, d);
        }
        let lng_at = out.len() as u32;
        for (n, d) in [(116u32, 1u32), (24, 1), (2660, 100)] {
            rational(&mut out, little, n, d);
        }
        let alt_at = rational(&mut out, little, 4321, 100);

        patch_entry(&mut out, ifd0_entries, little, TAG_MAKE, 2, 8, make_at);
        patch_entry(
            &mut out,
            ifd0_entries + 12,
            little,
            TAG_MODEL,
            2,
            5,
            model_at,
        );
        patch_entry(
            &mut out,
            ifd0_entries + 24,
            little,
            TAG_EXIF_IFD,
            4,
            1,
            exif_at,
        );
        patch_entry(
            &mut out,
            ifd0_entries + 36,
            little,
            TAG_GPS_IFD,
            4,
            1,
            gps_at,
        );

        patch_entry(
            &mut out,
            exif_entries,
            little,
            TAG_EXPOSURE_TIME,
            5,
            1,
            exposure_at,
        );
        patch_entry(
            &mut out,
            exif_entries + 12,
            little,
            TAG_F_NUMBER,
            5,
            1,
            fnumber_at,
        );
        patch_inline(
            &mut out,
            exif_entries + 24,
            little,
            TAG_ISO,
            3,
            1,
            inline_u16(little, 200),
        );
        patch_entry(
            &mut out,
            exif_entries + 36,
            little,
            TAG_FOCAL_LENGTH,
            5,
            1,
            focal_at,
        );
        patch_inline(
            &mut out,
            exif_entries + 48,
            little,
            TAG_FOCAL_LENGTH_35,
            3,
            1,
            inline_u16(little, 35),
        );
        patch_entry(
            &mut out,
            exif_entries + 60,
            little,
            TAG_LENS_MODEL,
            2,
            14,
            lens_at,
        );

        patch_inline(
            &mut out,
            gps_entries,
            little,
            1,
            2,
            2,
            inline_ascii2(b"N\0"),
        );
        patch_entry(&mut out, gps_entries + 12, little, 2, 5, 3, lat_at);
        patch_inline(
            &mut out,
            gps_entries + 24,
            little,
            3,
            2,
            2,
            inline_ascii2(b"E\0"),
        );
        patch_entry(&mut out, gps_entries + 36, little, 4, 5, 3, lng_at);
        patch_inline(&mut out, gps_entries + 48, little, 5, 1, 1, [0, 0, 0, 0]);
        patch_entry(&mut out, gps_entries + 60, little, 6, 5, 1, alt_at);
        out
    }

    #[test]
    fn map_button_geometry_url_and_activation_are_strictly_opt_in() {
        let panel = panel_rect(layout_at(1100., 760., false), 1.);
        let bar = map_rect(panel);
        assert!(panel.contains(bar.center()));
        assert!((bar.bottom() - (panel.bottom() - PAD_BOTTOM)).abs() < 0.001);
        assert_eq!(hit_test(panel, bar.center(), true), Some(PanelHit::Map));
        assert_eq!(hit_test(panel, bar.center(), false), Some(PanelHit::Body));

        let mut state = InfoState::default();
        assert!(!state.has_map());
        assert_eq!(state.map_coordinates(), None);
        state.info = Some(Arc::new(sample_info()));
        assert_eq!(state.map_coordinates(), Some((39.90421, 116.40739)));
        let url = map_url(39.90421, 116.40739);
        assert_eq!(
            url,
            "https://www.openstreetmap.org/?mlat=39.90421&mlon=116.40739#map=15/39.90421/116.40739"
        );

        // Out-of-range or null-island coordinates never produce a map action.
        let mut bad = sample_info();
        bad.latitude = Some(0.);
        bad.longitude = Some(0.);
        state.info = Some(Arc::new(bad));
        assert!(!state.has_map());

        // Reduced motion settles reveal immediately at the target.
        let now = Instant::now();
        state.set_open(true, now);
        assert!(state.is_animating());
        state.settle_reveal();
        assert!(!state.is_animating());
        assert_eq!(state.progress(), 1.);
        state.set_open(false, now);
        state.settle_reveal();
        assert!(!state.is_animating());
        assert_eq!(state.progress(), 0.);
    }

    #[test]
    fn exif_and_gps_parse_from_little_and_big_endian_tiff() {
        for little in [true, false] {
            let tiff = build_minimal_tiff(little);
            let parsed = parse_tiff_slice(&tiff).expect("parse tiff");
            assert_eq!(parsed.make.as_deref(), Some("NeoLens"));
            assert_eq!(parsed.model.as_deref(), Some("X100"));
            assert_eq!(parsed.lens.as_deref(), Some("Lens 35mm f/2"));
            assert_eq!(parsed.date_original, None);
            assert_eq!(parsed.iso, Some(200));
            assert_eq!(parsed.focal_35, Some(35.));
            assert!((parsed.focal.unwrap() - 35.).abs() < 1e-6);
            assert!((parsed.exposure.unwrap() - 0.01).abs() < 1e-9);
            assert!((parsed.f_number.unwrap() - 2.).abs() < 1e-9);
            let lat = parsed.latitude.unwrap();
            let lng = parsed.longitude.unwrap();
            assert!((lat - 39.904211).abs() < 1e-4, "lat={lat}");
            assert!((lng - 116.407389).abs() < 1e-4, "lng={lng}");
            assert!((parsed.altitude.unwrap() - 43.21).abs() < 1e-4);
        }
        assert!(parse_tiff_slice(&[0, 1, 2, 3]).is_none());
        assert!(parse_tiff_slice(b"II*\0\x08\0\0\0\xff").is_none());
    }

    #[test]
    fn jpeg_app1_exif_is_read_from_file() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let dir = std::env::temp_dir().join(format!("neolinks-info-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tiff = build_minimal_tiff(true);
        let app1_len = (2 + 6 + tiff.len()) as u16;
        let base = include_bytes!("../tests/fixtures/pattern.jpg");
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&app1_len.to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&base[2..]);
        let path = dir.join("with-exif.jpg");
        std::fs::write(&path, &jpeg).unwrap();
        let exif = read_exif(&path).expect("read exif");
        assert_eq!(exif.make.as_deref(), Some("NeoLens"));
        assert_eq!(exif.model.as_deref(), Some("X100"));
        assert_eq!(exif.iso, Some(200));
        assert_eq!(exif.focal_35, Some(35.));
        let info = read_image_info(&path).expect("read info");
        assert_eq!((info.width, info.height), (1024, 968));
        assert_eq!(info.camera.as_deref(), Some("NeoLens X100"));
        assert_eq!(info.lens.as_deref(), Some("Lens 35mm f/2"));
        assert_eq!(info.iso.as_deref(), Some("200"));
        assert_eq!(info.shutter.as_deref(), Some("1/100s"));
        assert_eq!(info.aperture.as_deref(), Some("f/2"));
        assert_eq!(info.equiv_focal.as_deref(), Some("35mm"));
        assert!((info.latitude.unwrap() - 39.904211).abs() < 1e-4);
        assert!((info.longitude.unwrap() - 116.407389).abs() < 1e-4);
        assert!((info.altitude.unwrap() - 43.21).abs() < 1e-4);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn cache_reuses_by_path_and_stamp_and_evicts_oldest() {
        let dir = std::env::temp_dir().join(format!("neolinks-info-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.gif");
        std::fs::write(&file, b"GIF89a").unwrap();
        let info = Arc::new(basic_info(&file, None));
        let mut cache = InfoCache::new(2);
        let stamp = FileStamp::of(&file).unwrap();
        assert!(cache.get(&file, Some(&stamp)).is_none());
        cache.insert(file.clone(), stamp.clone(), info.clone());
        assert!(cache.get(&file, Some(&stamp)).is_some());
        // A changed stamp invalidates and drops the entry.
        std::fs::write(&file, b"GIF89a-longer").unwrap();
        let changed = FileStamp::of(&file).unwrap();
        assert_ne!(stamp, changed);
        assert!(cache.get(&file, Some(&changed)).is_none());
        assert!(cache.get(&file, Some(&stamp)).is_none());
        cache.insert(PathBuf::from("a"), stamp.clone(), info.clone());
        cache.insert(PathBuf::from("b"), changed.clone(), info.clone());
        cache.insert(PathBuf::from("c"), changed.clone(), info.clone());
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.get(Path::new("a"), Some(&stamp)).is_none());
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn info_reads_real_jpeg_dimensions_and_basic_fields() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let path = Path::new("tests/fixtures/pattern.jpg");
        let info = read_image_info(path).expect("read image info");
        assert_eq!(info.name, "pattern.jpg");
        assert!(info.path.ends_with("pattern.jpg"));
        assert_eq!(info.kind, ImageKind::Jpeg);
        assert_eq!((info.width, info.height), (1024, 968));
        assert!(info.size > 0);
        assert!(info.modified_at.is_some());
        assert!(info.added_at.is_some());
        assert!(!info.gif);
    }
}
