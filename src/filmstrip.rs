//! Collapsible bottom thumbnail filmstrip.
//!
//! Layout, hit testing, per-path caching and the reveal transition live here as
//! pure logic. The viewer only shows cells intersecting the strip viewport, and
//! all image decoding stays on the background `photos::thumbnails` worker.

use crate::{
    anim::fast_out_slow_in,
    paint::{self, Painter, Palette},
    photos::{
        self,
        thumbnails::{Reply, Worker},
    },
    view::{Action, Button, Layout, Point},
    Model,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use windows::Win32::{Foundation::HWND, Graphics::Direct2D::Common::D2D_RECT_F};

pub const CELL: f32 = 54.;
pub const GAP: f32 = 6.;
pub const PADDING: f32 = 10.;
pub const STRIP_HEIGHT: f32 = CELL + PADDING * 2.;
pub const STRIP_GAP: f32 = 8.;
pub const STRIP_MARGIN: f32 = 12.;
pub const MAX_STRIP_WIDTH: f32 = 760.;
const SORT_SPACE: f32 = 42.;
pub const STRIP_RADIUS: f32 = 18.;
pub const CELL_RADIUS: f32 = 11.;
pub const REVEAL_MS: f32 = 220.;
pub const SCROLL_STEP: f32 = CELL + GAP;
pub const WHEEL_STEP: f32 = SCROLL_STEP;

const SELECTION_RING_REACH: f32 = 3.;
const CACHE_BUDGET: usize = 32 * 1024 * 1024;
const CACHE_ENTRIES: usize = 512;

pub const LIVE_DOTS: usize = 14;
pub const LIVE_BADGE: f32 = 18.;
const LIVE_INSET: f32 = 5.;
const LIVE_RING_RADIUS: f32 = 2.3;
const LIVE_ORBIT_RADIUS: f32 = 5.0;
const LIVE_DOT_RADIUS: f32 = 0.62;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Follow {
    /// Center the current photo (clamped at the first/last page).
    Center,
    /// Keep the strip in place unless the clicked cell is clipped.
    Ensure,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripLayout {
    pub strip: Rect,
    pub viewport: Rect,
    pub scroll: f32,
    pub max_scroll: f32,
    pub count: usize,
    pub columns: usize,
}

impl StripLayout {
    pub fn sort_button(&self) -> Button {
        Button {
            id: Action::Sort.into(),
            action: Action::Sort,
            x: self.strip.right() - PADDING - 16.,
            y: self.strip.top + STRIP_HEIGHT / 2.,
            width: 34.,
            height: 38.,
        }
    }
}

fn columns_for_width(width: f32) -> usize {
    let usable = (width - PADDING * 2.).max(CELL);
    (((usable + GAP) / (CELL + GAP)).floor() as usize).max(1)
}

pub fn layout(l: Layout, count: usize, scroll: f32) -> StripLayout {
    let area_left = l.left;
    let area_width = (l.w - area_left).max(0.);
    let max_width = (area_width - STRIP_MARGIN * 2.).clamp(PADDING * 2. + CELL, MAX_STRIP_WIDTH);
    let max_columns = columns_for_width(max_width - SORT_SPACE);
    let columns = max_columns.min(count);
    let inner_width = if columns == 0 {
        0.
    } else {
        columns as f32 * CELL + (columns - 1) as f32 * GAP
    };
    let width = PADDING * 2. + inner_width + SORT_SPACE;
    let toolbar = l.toolbar();
    let bottom = toolbar.top - STRIP_GAP;
    let top = bottom - STRIP_HEIGHT;
    let strip = Rect {
        left: area_left + (area_width - width) / 2.,
        top,
        width,
        height: STRIP_HEIGHT,
    };
    let viewport = Rect {
        left: strip.left + PADDING,
        top: strip.top + PADDING,
        width: inner_width.max(1.),
        height: CELL,
    };
    let max_scroll = count.saturating_sub(columns) as f32 * SCROLL_STEP;
    StripLayout {
        strip,
        viewport,
        scroll: if scroll.is_finite() {
            scroll.clamp(0., max_scroll)
        } else {
            0.
        },
        max_scroll,
        count,
        columns,
    }
}

pub fn cell_rect(strip: &StripLayout, index: usize) -> Option<Rect> {
    if index >= strip.count {
        return None;
    }
    Some(Rect {
        left: strip.viewport.left + index as f32 * SCROLL_STEP - strip.scroll,
        top: strip.viewport.top,
        width: CELL,
        height: CELL,
    })
}

/// Indices of cells that overlap the strip viewport. Off-screen cells are never
/// rendered, even in large folders.
pub fn visible_indices(strip: &StripLayout) -> std::ops::Range<usize> {
    if strip.count == 0 || strip.viewport.width <= 0. || strip.viewport.height <= 0. {
        return 0..0;
    }
    let mut start = if strip.scroll <= 0. {
        0
    } else {
        ((strip.scroll / SCROLL_STEP).floor().max(0.) as usize).min(strip.count)
    };
    while start < strip.count {
        let Some(rect) = cell_rect(strip, start) else {
            break;
        };
        if rect.right() > strip.viewport.left + 0.001 {
            break;
        }
        start += 1;
    }
    let mut end = start;
    while end < strip.count {
        let Some(rect) = cell_rect(strip, end) else {
            break;
        };
        if rect.left >= strip.viewport.right() - 0.001 {
            break;
        }
        end += 1;
    }
    start..end
}

pub fn cell_at(strip: &StripLayout, p: Point) -> Option<usize> {
    if !strip.viewport.contains(p) {
        return None;
    }
    visible_indices(strip)
        .find(|&index| cell_rect(strip, index).is_some_and(|rect| rect.contains(p)))
}

/// Scroll offset that centers `index` in whole-cell grid steps, clamped so the
/// first and last cells sit against the uniform strip padding.
pub fn center_scroll(strip: &StripLayout, index: usize) -> f32 {
    if strip.count == 0 || strip.columns == 0 {
        return 0.;
    }
    let before = strip.columns.saturating_sub(1) / 2;
    let max_start = strip.count.saturating_sub(strip.columns);
    let start = index
        .min(strip.count - 1)
        .saturating_sub(before)
        .min(max_start);
    start as f32 * SCROLL_STEP
}

/// Grid-aligned scroll that brings `index` fully into view with minimal motion.
pub fn ensure_visible(strip: &StripLayout, scroll: f32, index: usize) -> f32 {
    if strip.count == 0 || strip.columns == 0 {
        return 0.;
    }
    let columns = strip.columns;
    let max_start = strip.count.saturating_sub(columns);
    let current = if scroll.is_finite() {
        (scroll / SCROLL_STEP).round().clamp(0., max_start as f32) as usize
    } else {
        0
    };
    let index = index.min(strip.count - 1);
    let start = if index < current {
        index
    } else if index >= current + columns {
        index + 1 - columns
    } else {
        current
    };
    start.min(max_start) as f32 * SCROLL_STEP
}

/// Vertical wheel steps to horizontal grid-aligned scroll delta. Wheel down
/// (negative steps) advances one cell toward later photos; wheel up returns.
pub fn wheel_scroll(steps: f32) -> f32 {
    -steps * WHEEL_STEP
}

/// Center square crop in source pixels. Used with a square cell destination so
/// thumbnails are never stretched.
pub fn center_crop(w: u32, h: u32) -> Option<(f32, f32, f32, f32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h) as f32;
    let left = (w as f32 - side) / 2.;
    let top = (h as f32 - side) / 2.;
    Some((left, top, left + side, top + side))
}

pub fn live_badge_rect(cell: Rect) -> Rect {
    Rect {
        left: cell.right() - LIVE_INSET - LIVE_BADGE,
        top: cell.bottom() - LIVE_INSET - LIVE_BADGE,
        width: LIVE_BADGE,
        height: LIVE_BADGE,
    }
}

pub fn live_dot_positions(center: Point) -> [(f32, f32); LIVE_DOTS] {
    std::array::from_fn(|index| {
        let angle = std::f32::consts::TAU * index as f32 / LIVE_DOTS as f32;
        (
            center.0 + angle.cos() * LIVE_ORBIT_RADIUS,
            center.1 + angle.sin() * LIVE_ORBIT_RADIUS,
        )
    })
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

#[derive(Clone)]
struct CachedThumb {
    pixels: Option<Arc<photos::Pixels>>,
    live: bool,
    live_checked: bool,
    bytes: usize,
    tick: u64,
}

fn pixel_bytes(pixels: &photos::Pixels) -> usize {
    (pixels.w as usize)
        .saturating_mul(pixels.h as usize)
        .saturating_mul(4)
}

#[derive(Default)]
struct ThumbCache {
    entries: HashMap<PathBuf, CachedThumb>,
    bytes: usize,
    tick: u64,
    budget: usize,
    limit: usize,
}

impl ThumbCache {
    fn new() -> Self {
        Self::with_limits(CACHE_BUDGET, CACHE_ENTRIES)
    }

    fn with_limits(budget: usize, limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            tick: 0,
            budget,
            limit,
        }
    }

    fn get(&self, path: &Path) -> Option<&CachedThumb> {
        self.entries.get(path)
    }

    /// Reuse covers by path across photo switches and generations. Cover
    /// replies preserve a previously confirmed LIVE state while the same Arc
    /// returns; explicit probe-complete replies (`live_checked`) update both
    /// positive and negative results, so removing a paired MOV clears the badge
    /// without repeated redraw flicker.
    fn apply(&mut self, reply: Reply) -> bool {
        let path = reply.path;
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let checked = reply.live || reply.live_checked;
        let changed = if checked {
            let live = reply.live;
            if let Some(pixels) = reply.pixels {
                let bytes = pixel_bytes(&pixels);
                let mut changed = false;
                if let Some(entry) = self.entries.get_mut(&path) {
                    let same = entry
                        .pixels
                        .as_ref()
                        .is_some_and(|old| Arc::ptr_eq(old, &pixels));
                    entry.tick = tick;
                    if same {
                        if entry.live != live || !entry.live_checked {
                            changed = entry.live != live;
                            entry.live = live;
                            entry.live_checked = true;
                        }
                    } else {
                        let old = entry.bytes;
                        entry.pixels = Some(pixels);
                        entry.bytes = bytes;
                        entry.live = live;
                        entry.live_checked = true;
                        self.bytes = self.bytes.saturating_sub(old) + bytes;
                        changed = true;
                    }
                } else {
                    self.entries.insert(
                        path.clone(),
                        CachedThumb {
                            pixels: Some(pixels),
                            live,
                            live_checked: true,
                            bytes,
                            tick,
                        },
                    );
                    self.bytes += bytes;
                    changed = true;
                }
                changed
            } else if let Some(entry) = self.entries.get_mut(&path) {
                entry.tick = tick;
                let changed = entry.live != live;
                entry.live = live;
                entry.live_checked = true;
                changed
            } else {
                false
            }
        } else {
            match reply.pixels {
                Some(pixels) => {
                    let bytes = pixel_bytes(&pixels);
                    let mut changed = false;
                    if let Some(entry) = self.entries.get_mut(&path) {
                        let same = entry
                            .pixels
                            .as_ref()
                            .is_some_and(|old| Arc::ptr_eq(old, &pixels));
                        entry.tick = tick;
                        if !same {
                            let old = entry.bytes;
                            entry.pixels = Some(pixels);
                            entry.bytes = bytes;
                            entry.live = false;
                            entry.live_checked = false;
                            self.bytes = self.bytes.saturating_sub(old) + bytes;
                            changed = true;
                        }
                    } else {
                        self.entries.insert(
                            path.clone(),
                            CachedThumb {
                                pixels: Some(pixels),
                                live: false,
                                live_checked: false,
                                bytes,
                                tick,
                            },
                        );
                        self.bytes += bytes;
                        changed = true;
                    }
                    changed
                }
                None => {
                    let mut changed = false;
                    if let Some(entry) = self.entries.get_mut(&path) {
                        entry.tick = tick;
                        if entry.pixels.is_some() {
                            let old = entry.bytes;
                            entry.pixels = None;
                            entry.bytes = 0;
                            entry.live = false;
                            entry.live_checked = false;
                            self.bytes = self.bytes.saturating_sub(old);
                            changed = true;
                        }
                    } else {
                        self.entries.insert(
                            path.clone(),
                            CachedThumb {
                                pixels: None,
                                live: false,
                                live_checked: false,
                                bytes: 0,
                                tick,
                            },
                        );
                        changed = true;
                    }
                    changed
                }
            }
        };
        if changed {
            self.evict(Some(&path));
        }
        changed
    }

    fn evict(&mut self, protect: Option<&Path>) {
        while self.entries.len() > self.limit || self.bytes > self.budget {
            let victim = self
                .entries
                .iter()
                .filter(|(path, _)| Some(path.as_path()) != protect)
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(path, _)| path.clone());
            let Some(victim) = victim else {
                break;
            };
            if let Some(entry) = self.entries.remove(&victim) {
                self.bytes = self.bytes.saturating_sub(entry.bytes);
            }
        }
    }
}

pub struct Filmstrip {
    open: bool,
    reveal: Reveal,
    scroll: f32,
    pressed: Option<usize>,
    capturing: bool,
    worker: Option<Worker>,
    cache: ThumbCache,
    request_id: u64,
    requested: Vec<PathBuf>,
}

impl Default for Filmstrip {
    fn default() -> Self {
        Self {
            open: false,
            reveal: Reveal::default(),
            scroll: 0.,
            pressed: None,
            capturing: false,
            worker: None,
            cache: ThumbCache::new(),
            request_id: 0,
            requested: Vec::new(),
        }
    }
}

impl Filmstrip {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            worker: Some(Worker::new(hwnd)),
            ..Default::default()
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_visual(&self) -> bool {
        self.open || self.reveal.value > 0.001
    }

    pub fn progress(&self) -> f32 {
        self.reveal.value.clamp(0., 1.)
    }

    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    pub fn is_animating(&self) -> bool {
        self.reveal.start.is_some()
    }

    pub fn is_capturing(&self) -> bool {
        self.capturing
    }

    pub fn pressed(&self) -> Option<usize> {
        self.pressed
    }

    pub fn set_open(&mut self, open: bool, now: Instant) {
        if self.open != open {
            self.open = open;
            self.reveal.animate_to(if open { 1. } else { 0. }, now);
        }
    }

    pub fn toggle(&mut self, now: Instant) -> bool {
        self.set_open(!self.open, now);
        self.open
    }

    pub fn step(&mut self, now: Instant) -> bool {
        self.reveal.step(now)
    }

    pub fn settle_reveal(&mut self) {
        self.reveal.settle();
    }

    pub fn begin_press(&mut self, cell: Option<usize>) {
        self.capturing = true;
        self.pressed = cell;
    }

    pub fn drag_press(&mut self, cell: Option<usize>) -> bool {
        if !self.capturing {
            return false;
        }
        if let Some(pressed) = self.pressed {
            if cell != Some(pressed) {
                self.pressed = None;
                return true;
            }
        }
        false
    }

    pub fn cancel_press(&mut self) {
        self.pressed = None;
    }

    pub fn finish_press(&mut self) -> Option<usize> {
        self.capturing = false;
        self.pressed.take()
    }

    /// Manual wheel scrolling: snap to whole-cell grid steps and clamp at both
    /// ends. It never follows the selected photo back into view.
    pub fn scroll_by(&mut self, delta: f32, l: Layout, count: usize) -> bool {
        if count == 0 || !delta.is_finite() {
            return false;
        }
        let strip = layout(l, count, self.scroll);
        let target = (self.scroll + delta).clamp(0., strip.max_scroll);
        let snapped = ((target / SCROLL_STEP).round() * SCROLL_STEP).clamp(0., strip.max_scroll);
        if (snapped - self.scroll).abs() > 0.001 {
            self.scroll = snapped;
            true
        } else {
            false
        }
    }

    fn request_visible(&mut self, l: Layout, files: &[PathBuf]) {
        let strip = layout(l, files.len(), self.scroll);
        self.scroll = strip.scroll;
        let paths: Vec<PathBuf> = files[visible_indices(&strip)].to_vec();
        if paths != self.requested {
            self.requested = paths.clone();
            self.request_id = self.request_id.wrapping_add(1).max(1);
            if let Some(worker) = &self.worker {
                worker.request(self.request_id, paths);
            }
        }
    }

    /// Update the visible request set without moving the scroll position. Used
    /// after async replies, redraws, resizing and manual wheel scrolling so the
    /// selected cell can stay scrolled off screen.
    pub fn refresh(&mut self, l: Layout, files: &[PathBuf]) {
        if !self.open || files.len() <= 1 {
            self.cancel_requests();
            return;
        }
        self.request_visible(l, files);
    }

    /// Follow the main viewer selection. `Center` is used when first expanding,
    /// paging or jumping; `Ensure` is used after clicking a filmstrip cell and
    /// only adjusts when the clicked cell is clipped.
    pub fn follow(&mut self, l: Layout, files: &[PathBuf], index: usize, follow: Follow) {
        if !self.open || files.len() <= 1 {
            self.cancel_requests();
            return;
        }
        let strip = layout(l, files.len(), self.scroll);
        self.scroll = match follow {
            Follow::Center => center_scroll(&strip, index),
            Follow::Ensure => ensure_visible(&strip, self.scroll, index),
        };
        self.request_visible(l, files);
    }

    fn cancel_requests(&mut self) {
        if self.requested.is_empty() {
            return;
        }
        self.requested.clear();
        self.request_id = self.request_id.wrapping_add(1).max(1);
        if let Some(worker) = &self.worker {
            worker.request(self.request_id, Vec::new());
        }
    }

    pub fn drain_replies(&self) -> Vec<Reply> {
        self.worker.as_ref().map(Worker::drain).unwrap_or_default()
    }

    pub fn on_reply(&mut self, reply: Reply) -> bool {
        if reply.id != self.request_id {
            return false;
        }
        self.cache.apply(reply)
    }
}

fn d2d_rect(rect: Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.left,
        top: rect.top,
        right: rect.right(),
        bottom: rect.bottom(),
    }
}

unsafe fn draw_selection(painter: &Painter, cell: Rect, palette: &Palette) {
    let outer = Rect {
        left: cell.left - 2.2,
        top: cell.top - 2.2,
        width: cell.width + 4.4,
        height: cell.height + 4.4,
    };
    painter.stroke_alpha(
        d2d_rect(outer),
        CELL_RADIUS + 2.2,
        palette.accent,
        0.95,
        1.8,
    );
    let inner = Rect {
        left: cell.left + 0.9,
        top: cell.top + 0.9,
        width: cell.width - 1.8,
        height: cell.height - 1.8,
    };
    painter.stroke_alpha(
        d2d_rect(inner),
        (CELL_RADIUS - 0.9).max(0.),
        palette.accent,
        0.72,
        1.2,
    );
}

unsafe fn draw_live_badge(painter: &Painter, cell: Rect) {
    let badge = live_badge_rect(cell);
    painter.fill_alpha(d2d_rect(badge), LIVE_BADGE / 2., 0x111821, 0.72);
    painter.stroke_alpha(d2d_rect(badge), LIVE_BADGE / 2., 0xffffff, 0.18, 0.8);
    let center = badge.center();
    let ring = Rect {
        left: center.0 - LIVE_RING_RADIUS,
        top: center.1 - LIVE_RING_RADIUS,
        width: LIVE_RING_RADIUS * 2.,
        height: LIVE_RING_RADIUS * 2.,
    };
    painter.stroke_alpha(d2d_rect(ring), LIVE_RING_RADIUS, 0xffffff, 0.92, 1.1);
    for (x, y) in live_dot_positions(center) {
        let dot = Rect {
            left: x - LIVE_DOT_RADIUS,
            top: y - LIVE_DOT_RADIUS,
            width: LIVE_DOT_RADIUS * 2.,
            height: LIVE_DOT_RADIUS * 2.,
        };
        painter.fill_alpha(d2d_rect(dot), LIVE_DOT_RADIUS, 0xffffff, 0.95);
    }
}

pub(crate) unsafe fn draw(painter: &mut Painter, m: &Model, l: Layout, palette: &Palette) {
    let count = m.files.len();
    if count <= 1 || !m.film.is_visual() {
        return;
    }
    let progress = m.film.progress();
    if progress <= 0.001 {
        return;
    }
    let strip = layout(l, count, m.film.scroll());
    if strip.strip.width <= 1. || strip.strip.height <= 1. {
        return;
    }
    let base_alpha = painter.alpha();
    painter.set_alpha(base_alpha * progress);
    let reveal_top = strip.strip.bottom() - strip.strip.height * progress;
    let outer_clip = D2D_RECT_F {
        left: strip.strip.left,
        top: reveal_top,
        right: strip.strip.right(),
        bottom: strip.strip.bottom(),
    };
    painter.push_clip(outer_clip);
    let (tint, tint_alpha) = paint::frosted_tint(m.theme.dark());
    painter.draw_frosted(
        paint::G_FILMSTRIP,
        m,
        l,
        palette,
        d2d_rect(strip.strip),
        STRIP_RADIUS,
        tint,
        tint_alpha,
        None,
    );
    let content_clip = D2D_RECT_F {
        left: (strip.viewport.left - SELECTION_RING_REACH).max(strip.strip.left),
        top: (strip.viewport.top - SELECTION_RING_REACH).max(strip.strip.top),
        right: (strip.viewport.right() + SELECTION_RING_REACH).min(strip.strip.right()),
        bottom: (strip.viewport.bottom() + SELECTION_RING_REACH).min(strip.strip.bottom()),
    };
    painter.push_clip(content_clip);
    let dark = m.theme.dark();
    let slide = (1. - progress) * 6.;
    let hovered = if m.chrome_interactive() && !m.photo.active {
        cell_at(&strip, m.mouse)
    } else {
        None
    };
    for index in visible_indices(&strip) {
        let Some(base_cell) = cell_rect(&strip, index) else {
            continue;
        };
        let cell = Rect {
            left: base_cell.left,
            top: base_cell.top + slide,
            width: CELL,
            height: CELL,
        };
        let dest = d2d_rect(cell);
        let selected = index == m.index;
        let hover = hovered == Some(index);
        let pressed = m.film.pressed() == Some(index);
        let path = &m.files[index];
        painter.fill_alpha(
            dest,
            CELL_RADIUS,
            palette.divider,
            if dark { 0.42 } else { 0.62 },
        );
        if let Some(entry) = m.film.cache.get(path) {
            if let Some(pixels) = &entry.pixels {
                if let Some((left, top, right, bottom)) = center_crop(pixels.w, pixels.h) {
                    painter.draw_film_thumb(
                        path,
                        pixels,
                        dest,
                        D2D_RECT_F {
                            left,
                            top,
                            right,
                            bottom,
                        },
                        CELL_RADIUS,
                    );
                }
            } else {
                let center = cell.center();
                let reach = CELL * 0.14;
                painter.line(
                    center.0 - reach,
                    center.1 - reach,
                    center.0 + reach,
                    center.1 + reach,
                    palette.muted,
                    0.75,
                    1.4,
                );
                painter.line(
                    center.0 + reach,
                    center.1 - reach,
                    center.0 - reach,
                    center.1 + reach,
                    palette.muted,
                    0.75,
                    1.4,
                );
            }
        }
        if pressed {
            painter.fill_alpha(dest, CELL_RADIUS, 0x000000, 0.14);
        } else if hover && !selected {
            painter.fill_alpha(
                dest,
                CELL_RADIUS,
                palette.accent,
                if dark { 0.14 } else { 0.08 },
            );
        }
        if m.film.cache.get(path).is_some_and(|entry| entry.live) {
            draw_live_badge(painter, cell);
        }
        if selected {
            draw_selection(painter, cell, palette);
        }
    }
    painter.pop_clip();
    let b = strip.sort_button();
    let hover = m.hover() == Some(b.action);
    let color = if hover { palette.accent } else { palette.ink };
    let s = m.press_scale(b.action);
    painter.line(
        b.x - 21.,
        b.y - 13.,
        b.x - 21.,
        b.y + 13.,
        palette.divider,
        0.7,
        1.,
    );
    if hover {
        painter.fill_alpha(
            d2d_rect(Rect {
                left: b.x - 16.,
                top: b.y - 17.,
                width: 32.,
                height: 34.,
            }),
            9.,
            palette.accent,
            0.12,
        );
    }
    for (i, width) in [10., 7., 4.].into_iter().enumerate() {
        let y = b.y + (i as f32 - 1.) * 5. * s;
        painter.line(b.x - 9. * s, y, b.x + (width - 9.) * s, y, color, 1., 1.5);
    }
    let dir = if m.order.is_some_and(|o| o.descending) {
        1.
    } else {
        -1.
    };
    let x = b.x + 6. * s;
    let y = b.y + dir * 6. * s;
    painter.line(x, b.y - 6. * s, x, b.y + 6. * s, color, 1., 1.5);
    for dx in [-3., 3.] {
        painter.line(x, y, x + dx * s, y - dir * 3. * s, color, 1., 1.5);
    }
    painter.pop_clip();
    if hover && m.tip.visible() {
        painter.tooltip(
            l,
            palette,
            b.x,
            b.y - 54.,
            &b.action.label(m.lang, l.full, dark),
        );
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
            multiple: true,
            left: 0.,
        }
    }

    fn pixels(w: u32, h: u32) -> Arc<photos::Pixels> {
        Arc::new(photos::Pixels {
            w,
            h,
            data: vec![128; (w * h * 4) as usize],
        })
    }

    fn cover(id: u64, path: &str, pixels: Option<Arc<photos::Pixels>>) -> Reply {
        Reply {
            id,
            path: PathBuf::from(path),
            pixels,
            live: false,
            live_checked: false,
        }
    }

    fn probe(id: u64, path: &str, pixels: Option<Arc<photos::Pixels>>, live: bool) -> Reply {
        Reply {
            id,
            path: PathBuf::from(path),
            pixels,
            live,
            live_checked: true,
        }
    }

    fn assert_whole_grid(strip: &StripLayout, count: usize) {
        let visible = visible_indices(strip);
        assert_eq!(visible.end - visible.start, strip.columns.min(count));
        let first = cell_rect(strip, visible.start).unwrap();
        let last = cell_rect(strip, visible.end - 1).unwrap();
        assert!(first.left >= strip.viewport.left - 0.001);
        assert!(first.right() <= strip.viewport.right() + 0.001);
        assert!(last.left >= strip.viewport.left - 0.001);
        assert!(last.right() <= strip.viewport.right() + 0.001);
        assert!((first.left - strip.viewport.left).abs() < 0.001 || strip.scroll > 0.);
        assert!(
            (last.right() - strip.viewport.right()).abs() < 0.001
                || strip.scroll < strip.max_scroll
        );
    }

    #[test]
    fn strip_sits_above_toolbar_with_integer_cells_and_uniform_padding() {
        for (w, h, full) in [
            (560., 400., false),
            (430., 400., false),
            (430., 345., false),
            (1366., 900., true),
        ] {
            let l = layout_at(w, h, full);
            let strip = layout(l, 50, 0.);
            let toolbar = l.toolbar();
            assert!(strip.strip.left >= 0.);
            assert!(strip.strip.right() <= w + 0.001);
            assert!(strip.strip.top >= 0.);
            assert_eq!(strip.strip.height, STRIP_HEIGHT);
            assert!(strip.strip.bottom() <= toolbar.top);
            assert!((toolbar.top - strip.strip.bottom() - STRIP_GAP).abs() < 0.001);
            assert!(toolbar.left >= 0. && toolbar.left + toolbar.width <= w);
            assert!(strip.columns >= 1);
            let expected_width =
                PADDING * 2. + strip.columns as f32 * CELL + (strip.columns - 1) as f32 * GAP;
            assert!((strip.strip.width - expected_width - SORT_SPACE).abs() < 0.001);
            let b = strip.sort_button();
            assert!(b.x - b.width / 2. > strip.viewport.right());
            assert!(cell_at(&strip, Point(b.x, b.y)).is_none());
            assert!((strip.viewport.width - (expected_width - PADDING * 2.)).abs() < 0.001);
            assert!((strip.viewport.left - strip.strip.left - PADDING).abs() < 0.001);
            let visible = visible_indices(&strip);
            assert_eq!(visible.end - visible.start, strip.columns);
            assert!(
                visible.end - visible.start < 50,
                "only visible cells render"
            );
            let cell = cell_rect(&strip, 0).unwrap();
            assert_eq!((cell.width, cell.height), (CELL, CELL));
            assert_eq!(cell.top - strip.strip.top, PADDING);

            // Every grid-aligned rest position shows whole cells only.
            for start in 0..=50 - strip.columns {
                let scrolled = layout(l, 50, start as f32 * SCROLL_STEP);
                assert_eq!(visible_indices(&scrolled), start..start + strip.columns);
                assert_whole_grid(&scrolled, 50);
            }
            let end = layout(l, 50, 1_000_000.);
            assert_eq!(end.scroll, end.max_scroll);
            assert_eq!(visible_indices(&end).end, 50);
            assert_whole_grid(&end, 50);
            let start = layout(l, 50, -1_000_000.);
            assert_eq!(start.scroll, 0.);
            assert_eq!(visible_indices(&start), 0..strip.columns);
            assert_whole_grid(&start, 50);
        }
        // Fewer photos than columns shrink the strip to whole cells.
        let l = layout_at(800., 600., false);
        let two = layout(l, 2, 0.);
        assert_eq!(two.columns, 2);
        let expected_width = PADDING * 2. + 2. * CELL + GAP + SORT_SPACE;
        assert!((two.strip.width - expected_width).abs() < 0.001);
        assert_eq!(two.max_scroll, 0.);
        assert_whole_grid(&two, 2);
        let narrow = Layout { left: 600., ..l };
        let strip = layout(narrow, 12, 0.);
        assert!(strip.strip.left >= narrow.left && strip.strip.right() <= narrow.w);
        assert_eq!(strip.columns, 2);
        assert_whole_grid(&strip, 12);
    }

    #[test]
    fn content_clip_inside_rounded_corners_and_selection_hit_unchanged() {
        // The expanded clip for the selection ring must stay inside the rounded
        // glass corners at every DPI-independent logical size.
        let inset = PADDING - SELECTION_RING_REACH;
        assert!(inset >= STRIP_RADIUS * (1. - std::f32::consts::FRAC_1_SQRT_2));
        let l = layout_at(560., 400., false);
        let strip = layout(l, 12, 0.);
        for index in visible_indices(&strip) {
            let cell = cell_rect(&strip, index).unwrap();
            assert_eq!(cell_at(&strip, cell.center()), Some(index));
            assert!(cell.left >= strip.viewport.left - 0.001);
            assert!(cell.right() <= strip.viewport.right() + 0.001);
        }
        assert_eq!(cell_rect(&strip, 12), None);
        assert_eq!(cell_at(&strip, Point(1., 1.)), None);
    }

    #[test]
    fn only_visible_cells_render_and_hit_test_matches_cells() {
        let l = layout_at(430., 400., false);
        let strip = layout(l, 50, 0.);
        let visible = visible_indices(&strip);
        assert_eq!(visible, 0..strip.columns);
        for index in visible.clone() {
            let cell = cell_rect(&strip, index).unwrap();
            assert_eq!(cell_at(&strip, cell.center()), Some(index));
        }
        assert_eq!(
            cell_at(
                &strip,
                Point(strip.viewport.left - 1., strip.viewport.top + 1.)
            ),
            None
        );
        let end = layout(l, 50, 100_000.);
        let range = visible_indices(&end);
        assert_eq!(range.end, 50);
        assert_eq!(range.start, 50 - strip.columns);
        let last = cell_rect(&end, 49).unwrap();
        assert_eq!(cell_at(&end, last.center()), Some(49));
    }

    #[test]
    fn center_follow_clamps_at_ends_and_wheel_reaches_first_and_last() {
        let l = layout_at(430., 400., false);
        let files: Vec<PathBuf> = (0..31).map(|i| PathBuf::from(format!("{i}.jpg"))).collect();
        let base = layout(l, 31, 0.);
        let step = SCROLL_STEP;
        // Middle selection is centered on a whole-cell grid position.
        let middle = center_scroll(&base, 15);
        assert_eq!((middle / step).fract(), 0.);
        let middle_strip = layout(l, 31, middle);
        let selected = cell_rect(&middle_strip, 15).unwrap();
        let viewport_center = middle_strip.viewport.center().0;
        assert!((selected.center().0 - viewport_center).abs() <= SCROLL_STEP / 2. + 0.001);
        assert_eq!(center_scroll(&base, 0), 0.);
        assert_eq!(center_scroll(&base, 30), base.max_scroll);
        assert_eq!(center_scroll(&base, 999), base.max_scroll);

        let mut film = Filmstrip::default();
        let t0 = Instant::now();
        film.toggle(t0);
        film.follow(l, &files, 15, Follow::Center);
        let opened = film.scroll();
        assert_eq!(opened, middle);
        // Manual wheel scrolling is grid aligned and can move the selection out
        // of view all the way to either end.
        while film.scroll() < layout(l, 31, film.scroll()).max_scroll {
            assert!(film.scroll_by(wheel_scroll(-1.), l, 31));
            assert_eq!((film.scroll() / step).fract(), 0.);
        }
        let end = layout(l, 31, film.scroll());
        assert_eq!(film.scroll(), end.max_scroll);
        assert_eq!(visible_indices(&end).end, 31);
        assert!(cell_rect(&end, 30).unwrap().right() <= end.viewport.right() + 0.001);
        assert!(!visible_indices(&end).contains(&15));
        // Replies and refreshes must not pull the selection back.
        let id = film.request_id;
        assert!(film.on_reply(cover(id, "30.jpg", Some(pixels(4, 4)))));
        film.refresh(l, &files);
        assert_eq!(film.scroll(), end.max_scroll);
        assert!(!visible_indices(&layout(l, 31, film.scroll())).contains(&15));
        while film.scroll() > 0. {
            assert!(film.scroll_by(wheel_scroll(1.), l, 31));
            assert_eq!((film.scroll() / step).fract(), 0.);
        }
        let first = layout(l, 31, film.scroll());
        assert_eq!(visible_indices(&first), 0..first.columns);
        assert_eq!(cell_rect(&first, 0).unwrap().left, first.viewport.left);
        film.refresh(l, &files);
        assert_eq!(film.scroll(), 0.);

        // Clicking a visible cell keeps the strip in place (no large jump).
        film.follow(l, &files, 15, Follow::Center);
        let before_click = film.scroll();
        film.follow(l, &files, 15, Follow::Ensure);
        assert_eq!(film.scroll(), before_click);
        film.follow(l, &files, 0, Follow::Center);
        assert_eq!(film.scroll(), 0.);
        film.follow(l, &files, 0, Follow::Ensure);
        assert_eq!(film.scroll(), 0.);
    }

    #[test]
    fn grid_aligned_ensure_visible_and_wheel_snapping() {
        let l = layout_at(430., 400., false);
        let base = layout(l, 40, 0.);
        let columns = base.columns;
        for start in 0..=40 - columns {
            let scroll = start as f32 * SCROLL_STEP;
            let strip = layout(l, 40, scroll);
            for index in start..start + columns {
                let ensured = ensure_visible(&strip, scroll, index);
                assert_eq!(ensured, scroll, "visible cell must keep scroll at {index}");
                assert_eq!((ensured / SCROLL_STEP).fract(), 0.);
            }
        }
        // A cell just outside scrolls minimally in whole cells.
        let strip = layout(l, 40, 0.);
        let next = ensure_visible(&strip, 0., columns);
        assert_eq!(next, SCROLL_STEP);
        let back = ensure_visible(&strip, 5. * SCROLL_STEP, 0);
        assert_eq!(back, 0.);
        assert_eq!(ensure_visible(&strip, 0., 39), strip.max_scroll);

        assert!(wheel_scroll(1.) < 0.);
        assert!(wheel_scroll(-1.) > 0.);
        assert_eq!(wheel_scroll(0.), 0.);
        assert_eq!(wheel_scroll(-1.), WHEEL_STEP);
        let mut film = Filmstrip::default();
        assert!(film.scroll_by(wheel_scroll(-1.), l, 40));
        assert_eq!(film.scroll(), SCROLL_STEP);
        // Off-grid deltas snap to the nearest whole-cell position.
        assert!(!film.scroll_by(25., l, 40));
        assert!(film.scroll_by(35., l, 40));
        assert_eq!(film.scroll(), 2. * SCROLL_STEP);
        assert!(film.scroll_by(1_000_000., l, 40));
        let max = layout(l, 40, film.scroll()).max_scroll;
        assert_eq!(film.scroll(), max);
        assert_eq!((film.scroll() / SCROLL_STEP).fract(), 0.);
        assert!(film.scroll_by(-1_000_000., l, 40));
        assert_eq!(film.scroll(), 0.);
        assert!(!film.scroll_by(-10., l, 40));
    }

    #[test]
    fn center_crop_is_square_and_centered_without_stretching() {
        for (w, h, side) in [
            (192u32, 182u32, 182.),
            (182, 192, 182.),
            (100, 100, 100.),
            (1, 9, 1.),
        ] {
            let (left, top, right, bottom) = center_crop(w, h).unwrap();
            assert!((right - left - side).abs() < 0.001);
            assert!((bottom - top - side).abs() < 0.001);
            assert!((left - (w as f32 - right)).abs() < 0.001);
            assert!((top - (h as f32 - bottom)).abs() < 0.001);
            assert!((right - left) / (bottom - top) == 1.);
        }
        assert_eq!(center_crop(0, 10), None);
        assert_eq!(center_crop(10, 0), None);
    }

    #[test]
    fn reveal_transition_is_soft_reversible_and_stops_animating() {
        let t0 = Instant::now();
        let mut film = Filmstrip::default();
        assert!(!film.is_open() && !film.is_visual() && !film.is_animating());
        assert!(!film.step(t0));
        film.toggle(t0);
        assert!(film.is_open() && film.is_visual() && film.is_animating());
        assert_eq!(film.progress(), 0.);
        let mid = t0 + Duration::from_millis((REVEAL_MS / 2.) as u64);
        assert!(film.step(mid));
        let progress = film.progress();
        assert!(progress > 0. && progress < 1.);
        // Mid-transition reversal starts from the visible value, no jump.
        film.toggle(mid);
        assert!(!film.is_open() && film.is_visual());
        let mid2 = mid + Duration::from_millis(40);
        assert!(film.step(mid2));
        assert!(film.progress() > 0. && film.progress() < progress);
        let end = mid + Duration::from_millis((REVEAL_MS as u64) + 10);
        assert!(!film.step(end));
        assert_eq!(film.progress(), 0.);
        assert!(!film.is_visual());
        film.toggle(end);
        let end2 = end + Duration::from_millis((REVEAL_MS as u64) + 10);
        assert!(!film.step(end2));
        assert_eq!(film.progress(), 1.);
        assert!(!film.is_animating());
    }

    #[test]
    fn cache_reuses_by_path_and_updates_confirmed_live_status_both_ways() {
        let mut cache = ThumbCache::with_limits(1024 * 1024, 32);
        let a = PathBuf::from("a.jpg");
        let b = PathBuf::from("broken.jpg");
        let first = pixels(4, 4);
        assert!(cache.apply(cover(1, "a.jpg", Some(first.clone()))));
        assert!(!cache.get(&a).unwrap().live_checked);
        assert!(!cache.apply(cover(1, "a.jpg", Some(first.clone()))));
        // Positive probe marks the existing cover live and complete.
        assert!(cache.apply(probe(1, "a.jpg", Some(first.clone()), true)));
        let entry = cache.get(&a).unwrap();
        assert!(entry.live && entry.live_checked);
        // A later cover re-delivery of the same Arc must not clear the badge,
        // and repeating the positive probe must not request a redraw.
        assert!(!cache.apply(cover(1, "a.jpg", Some(first.clone()))));
        assert!(cache.get(&a).unwrap().live);
        assert!(!cache.apply(probe(1, "a.jpg", Some(first.clone()), true)));
        // Removing the paired MOV keeps the same cover Arc but delivers a
        // confirmed negative probe: the badge must clear exactly once.
        assert!(cache.apply(probe(1, "a.jpg", Some(first.clone()), false)));
        let entry = cache.get(&a).unwrap();
        assert!(!entry.live && entry.live_checked);
        assert!(!cache.apply(cover(1, "a.jpg", Some(first.clone()))));
        assert!(!cache.get(&a).unwrap().live);
        assert!(!cache.apply(probe(1, "a.jpg", Some(first.clone()), false)));
        // Adding the MOV back flips the same cover back on once.
        assert!(cache.apply(probe(1, "a.jpg", Some(first.clone()), true)));
        assert!(cache.get(&a).unwrap().live);
        // Different pixels reset live until the new file is probed again.
        let replacement = pixels(4, 4);
        assert!(cache.apply(cover(1, "a.jpg", Some(replacement.clone()))));
        assert!(!cache.get(&a).unwrap().live);
        assert!(!cache.get(&a).unwrap().live_checked);
        assert!(!cache.apply(probe(1, "a.jpg", Some(replacement), false)));
        assert!(cache.get(&a).unwrap().live_checked);
        assert!(cache.apply(cover(1, "broken.jpg", None)));
        let failed = cache.get(&b).unwrap();
        assert!(failed.pixels.is_none());
        assert_eq!(failed.bytes, 0);
        assert!(!cache.apply(cover(1, "broken.jpg", None)));
        assert_eq!(cache.entries.len(), 2);
    }

    #[test]
    fn cache_eviction_is_bounded_by_bytes_and_entries() {
        let p = pixels(4, 4);
        let bytes = pixel_bytes(&p);
        let mut cache = ThumbCache::with_limits(bytes * 2, 10);
        for index in 0..3 {
            assert!(cache.apply(cover(1, &format!("{index}.jpg"), Some(p.clone()))));
        }
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.bytes <= bytes * 2);
        assert!(cache.get(Path::new("0.jpg")).is_none());
        assert!(cache.get(Path::new("2.jpg")).is_some());
        let mut entries = ThumbCache::with_limits(1024, 2);
        for index in 0..4 {
            entries.apply(cover(1, &format!("f{index}.jpg"), None));
        }
        assert_eq!(entries.entries.len(), 2);
        assert_eq!(entries.bytes, 0);
    }

    #[test]
    fn follow_requests_only_visible_paths_and_keeps_cache_across_collapse() {
        let l = layout_at(430., 400., false);
        let files: Vec<PathBuf> = (0..40).map(|i| PathBuf::from(format!("{i}.jpg"))).collect();
        let t0 = Instant::now();
        let mut film = Filmstrip::default();
        film.refresh(l, &files);
        assert!(film.requested.is_empty());
        film.toggle(t0);
        film.follow(l, &files, 0, Follow::Center);
        assert!(!film.requested.is_empty());
        assert_eq!(film.requested, files[0..film.requested.len()].to_vec());
        let first_id = film.request_id;
        assert!(film.on_reply(cover(first_id, "0.jpg", Some(pixels(4, 4)))));
        assert!(!film.on_reply(cover(first_id - 1, "0.jpg", None)));

        // Paging centers the last photo and asks for the new visible window.
        film.follow(l, &files, 39, Follow::Center);
        assert!(film.scroll() > 0.);
        assert!(film.requested.contains(&files[39]));
        assert_ne!(film.request_id, first_id);
        assert!(!film.on_reply(cover(first_id, "0.jpg", None)));

        // Collapsing cancels pending work and bumps the generation, but cached
        // thumbnails stay available by path when reopening.
        film.toggle(t0);
        film.refresh(l, &files);
        assert!(film.requested.is_empty());
        let closed_id = film.request_id;
        assert!(!film.on_reply(cover(first_id, "0.jpg", None)));
        assert!(film.cache.get(Path::new("0.jpg")).is_some());
        film.toggle(t0);
        film.follow(l, &files, 39, Follow::Center);
        assert!(film.request_id > closed_id);
        assert!(film.cache.get(Path::new("0.jpg")).is_some());
    }

    #[test]
    fn press_cancels_when_dragged_off_cell_and_finish_consumes_capture() {
        let mut film = Filmstrip::default();
        film.begin_press(Some(2));
        assert!(film.is_capturing());
        assert_eq!(film.pressed(), Some(2));
        assert!(!film.drag_press(Some(2)));
        assert_eq!(film.pressed(), Some(2));
        assert!(film.drag_press(Some(3)));
        assert_eq!(film.pressed(), None);
        assert!(film.is_capturing());
        assert_eq!(film.finish_press(), None);
        assert!(!film.is_capturing());
        film.begin_press(None);
        assert_eq!(film.finish_press(), None);
        assert!(!film.is_capturing());
    }

    #[test]
    fn live_badge_is_bottom_right_with_fourteen_dots_inside_cell() {
        let l = layout_at(800., 600., false);
        let strip = layout(l, 4, 0.);
        let cell = cell_rect(&strip, 2).unwrap();
        let badge = live_badge_rect(cell);
        assert!(badge.left >= cell.left && badge.right() <= cell.right());
        assert!(badge.top >= cell.top && badge.bottom() <= cell.bottom());
        assert!(badge.right() > cell.right() - 10.);
        assert!(badge.bottom() > cell.bottom() - 10.);
        let center = badge.center();
        let dots = live_dot_positions(center);
        assert_eq!(dots.len(), 14);
        for (index, (x, y)) in dots.iter().enumerate() {
            let distance = (x - center.0).hypot(y - center.1);
            assert!((distance - LIVE_ORBIT_RADIUS).abs() < 0.001);
            assert!(x - LIVE_DOT_RADIUS >= badge.left);
            assert!(x + LIVE_DOT_RADIUS <= badge.right());
            assert!(y - LIVE_DOT_RADIUS >= badge.top);
            assert!(y + LIVE_DOT_RADIUS <= badge.bottom());
            let angle = std::f32::consts::TAU * index as f32 / 14.;
            let expected = (
                center.0 + angle.cos() * LIVE_ORBIT_RADIUS,
                center.1 + angle.sin() * LIVE_ORBIT_RADIUS,
            );
            assert!((x - expected.0).abs() < 0.001 && (y - expected.1).abs() < 0.001);
        }
        #[allow(clippy::assertions_on_constants)]
        const _: () = assert!(LIVE_RING_RADIUS + 1. < LIVE_BADGE / 2.);
    }
}
