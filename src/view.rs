use crate::{caption, strings::*};
use std::time::Instant;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Point(pub f32, pub f32);

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

impl Theme {
    pub fn toggled(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }
    pub fn dark(self) -> bool {
        self == Self::Dark
    }
}

#[derive(Clone, Default, Debug)]
pub struct View {
    pub viewport: Point,
    pub size: Point,
    pub pan: Point,
    pub turns: u8,
    pub full_screen: bool,
    fit_small: bool,
    manual: Option<f32>,
}

impl View {
    fn oriented(&self) -> Point {
        if self.turns % 2 == 1 {
            Point(self.size.1, self.size.0)
        } else {
            self.size
        }
    }

    pub fn scale(&self) -> f32 {
        let Point(w, h) = self.oriented();
        if w == 0. || h == 0. {
            return 1.;
        }
        let limit = if self.full_screen || self.fit_small {
            32.
        } else {
            1.
        };
        self.manual
            .unwrap_or_else(|| (self.viewport.0 / w).min(self.viewport.1 / h).min(limit))
    }

    pub fn center(&self) -> Point {
        Point(self.viewport.0 / 2., self.viewport.1 / 2.)
    }

    pub fn on_image(&self, Point(x, y): Point) -> bool {
        let Point(w, h) = self.oriented();
        let Point(cx, cy) = self.center();
        (x - cx - self.pan.0).abs() <= w * self.scale() / 2.
            && (y - cy - self.pan.1).abs() <= h * self.scale() / 2.
    }

    pub fn reset(&mut self) {
        self.manual = None;
        self.pan = Point::default();
    }

    pub fn fit(&mut self) {
        self.fit_small = true;
        self.reset();
    }

    pub fn rotate(&mut self) {
        self.turns = (self.turns + 1) % 4;
        self.reset();
    }

    pub fn zoom(&mut self, scale: f32, Point(x, y): Point) {
        if self.size.0 == 0. {
            return;
        }
        let next = scale.clamp(0.01, 32.);
        let ratio = next / self.scale();
        let Point(cx, cy) = self.center();
        self.pan = Point(
            x - cx - (x - cx - self.pan.0) * ratio,
            y - cy - (y - cy - self.pan.1) * ratio,
        );
        self.manual = Some(next);
        self.constrain();
    }

    pub fn constrain(&mut self) {
        let Point(w, h) = self.oriented();
        let dx = ((w * self.scale() - self.viewport.0) / 2.).max(0.);
        let dy = ((h * self.scale() - self.viewport.1) / 2.).max(0.);
        self.pan.0 = self.pan.0.clamp(-dx, dx);
        self.pan.1 = self.pan.1.clamp(-dy, dy);
    }
}

/// Continuous wheel motion in log-scale space. Each notch changes the target by
/// the same ratio; retargeting starts from the actually displayed transform.
#[derive(Default, Debug)]
pub struct ZoomMotion {
    motion: Option<ZoomSegment>,
}
#[derive(Clone, Copy, Debug)]
struct ZoomSegment {
    from: f32,
    target: f32,
    anchor: Point,
    started: Instant,
    reset_at_end: bool,
}
impl ZoomMotion {
    const DURATION_MS: f32 = 145.;
    pub fn active(&self) -> bool {
        self.motion.is_some()
    }
    pub fn cancel(&mut self) {
        self.motion = None;
    }
    /// Jump straight to the pending target (used when reduced motion is on).
    pub fn finish_now(&mut self, view: &mut View) -> bool {
        let Some(m) = self.motion.take() else {
            return false;
        };
        view.zoom(m.target, m.anchor);
        if m.reset_at_end {
            view.reset();
        }
        true
    }
    pub fn wheel(&mut self, view: &mut View, steps: f32, anchor: Point, now: Instant) {
        if view.size.0 <= 0. || !steps.is_finite() || steps == 0. {
            return;
        }
        self.step(view, now);
        let from = view.scale();
        let base = self.motion.map_or(from, |m| m.target);
        let target = (base * 1.2_f32.powf(steps)).clamp(0.01, 32.);
        if (target / from - 1.).abs() < 0.00001 {
            self.cancel();
            return;
        }
        self.motion = Some(ZoomSegment {
            from,
            target,
            anchor,
            started: now,
            reset_at_end: false,
        });
    }
    pub fn double_click(&mut self, view: &mut View, anchor: Point, now: Instant) {
        if view.size.0 <= 0. {
            return;
        }
        self.step(view, now);
        let from = view.scale();
        let intended = self.motion.map_or(from, |m| m.target);
        let mut fitted = view.clone();
        fitted.reset();
        let fit = fitted.scale();
        let reset_at_end = intended > fit * 1.01;
        let target = if reset_at_end {
            fit
        } else {
            (fit * 2.5).clamp(0.01, 32.)
        };
        if (target / from - 1.).abs() < 0.00001 {
            if reset_at_end {
                view.reset();
            }
            self.cancel();
            return;
        }
        self.motion = Some(ZoomSegment {
            from,
            target,
            anchor,
            started: now,
            reset_at_end,
        });
    }
    pub fn step(&mut self, view: &mut View, now: Instant) -> bool {
        let Some(m) = self.motion else { return false };
        let t = (now.saturating_duration_since(m.started).as_secs_f32() * 1000.
            / Self::DURATION_MS)
            .clamp(0., 1.);
        if t >= 1. {
            view.zoom(m.target, m.anchor);
            if m.reset_at_end {
                view.reset();
            }
            self.cancel();
        } else if t > 0. {
            // Ease out without overshoot and interpolate multiplicative scale.
            let progress = 1. - (1. - t).powi(3);
            view.zoom(
                (m.from.ln() + (m.target.ln() - m.from.ln()) * progress).exp(),
                m.anchor,
            );
        }
        self.active()
    }
}

pub const BAR: f32 = 60.;
/// Clear space between the fitted photo and the window frame in windowed
/// mode, wide enough for the full soft shadow to show.
pub const IMAGE_MARGIN: f32 = 12.;
pub const TOOLBAR_HEIGHT: f32 = 48.;
pub const CONTROLS_FADE_MS: f32 = 300.;
pub const PRESSED_ICON_SCALE: f32 = 0.84;
pub const LIVE_BADGE_MS: f32 = 1000.;
pub const DRAG_SLOP: f32 = 4.;

/// Independent state for `WM_GESTURE` pan and pinch streams, since Windows can
/// interleave `GID_PAN` and `GID_ZOOM` messages for the same two-finger motion.
/// Returns physical-pixel pan delta and an optional multiplicative zoom ratio.
#[derive(Default, Debug)]
pub struct TrackpadGesture {
    pan_last: Option<Point>,
    pinch_dist: Option<f32>,
}

impl TrackpadGesture {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn handle(
        &mut self,
        id: u32,
        flags: u32,
        screen: Point,
        distance: u64,
    ) -> (Point, Option<f32>) {
        use windows::Win32::UI::{
            Input::Touch::{GID_PAN, GID_ZOOM},
            WindowsAndMessaging::{GF_BEGIN, GF_END},
        };
        let end = flags & GF_END != 0;
        if id == GID_PAN.0 {
            let prev = if flags & GF_BEGIN != 0 {
                None
            } else {
                self.pan_last
            };
            self.pan_last = if end { None } else { Some(screen) };
            if let Some(prev) = prev {
                return (Point(screen.0 - prev.0, screen.1 - prev.1), None);
            }
        } else if id == GID_ZOOM.0 {
            let dist = distance as f32;
            if dist.is_finite() && dist >= 1. {
                let prev = if flags & GF_BEGIN != 0 {
                    None
                } else {
                    self.pinch_dist
                };
                self.pinch_dist = if end { None } else { Some(dist) };
                if let Some(prev) = prev {
                    let ratio = dist / prev;
                    if ratio.is_finite() && ratio > 0. {
                        return (Point(0., 0.), Some(ratio));
                    }
                }
            }
        }
        (Point(0., 0.), None)
    }
}
const BUTTON_HEIGHT: f32 = 36.;
const COMPACT_BUTTON_HEIGHT: f32 = 34.;
const EDGE_MARGIN: f32 = 10.;
const EDGE_SIZE: f32 = 40.;
const EDGE_TOP_GUARD: f32 = 44.;
const EDGE_BOTTOM_GUARD: f32 = 104.;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum ChromeMode {
    #[default]
    Visible,
    AutoHidden,
}

impl ChromeMode {
    pub fn interactive(self) -> bool {
        matches!(self, Self::Visible)
    }
    pub fn target(self) -> f32 {
        if self.interactive() {
            1.
        } else {
            0.
        }
    }
}

pub fn fade_progress(elapsed_ms: f32) -> f32 {
    let t = (elapsed_ms / CONTROLS_FADE_MS).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

pub fn fade_alpha(from: f32, to: f32, elapsed_ms: f32) -> f32 {
    from + (to - from) * fade_progress(elapsed_ms)
}

pub fn chrome_after_move(mode: ChromeMode, reveal: bool) -> ChromeMode {
    match mode {
        ChromeMode::Visible => ChromeMode::Visible,
        ChromeMode::AutoHidden if reveal => ChromeMode::Visible,
        ChromeMode::AutoHidden => mode,
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PhotoGesture {
    pub active: bool,
    pub origin: Point,
    pub last: Point,
    pub slop: f32,
    pub moved: bool,
    pub long_press: bool,
}

impl PhotoGesture {
    pub fn begin(origin: Point, slop: f32) -> Self {
        Self {
            active: true,
            origin,
            last: origin,
            slop,
            moved: false,
            long_press: false,
        }
    }
    pub fn move_to(&mut self, p: Point) -> Point {
        if !self.active || self.long_press {
            return Point(0., 0.);
        }
        if !self.moved {
            let dx = p.0 - self.origin.0;
            let dy = p.1 - self.origin.1;
            let dist = dx.hypot(dy);
            self.last = p;
            if dist > self.slop {
                self.moved = true;
                let beyond = (dist - self.slop) / dist;
                return Point(dx * beyond, dy * beyond);
            }
            return Point(0., 0.);
        }
        let delta = Point(p.0 - self.last.0, p.1 - self.last.1);
        self.last = p;
        delta
    }
    pub fn begin_long_press(&mut self) {
        if self.active {
            self.long_press = true;
        }
    }
    pub fn clean_click(&self) -> bool {
        self.active && !self.moved && !self.long_press
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveBadgePose {
    pub open: f32,
    pub dots: f32,
    pub spin: f32,
    pub fill: f32,
}

fn smooth_step(value: f32) -> f32 {
    let v = value.clamp(0., 1.);
    v * v * (3. - 2. * v)
}

pub fn live_badge_pose(elapsed_ms: f32) -> LiveBadgePose {
    let p = (elapsed_ms / LIVE_BADGE_MS).clamp(0., 1.);
    LiveBadgePose {
        open: smooth_step(p / 0.26),
        dots: smooth_step((p - 0.22) / 0.40),
        spin: smooth_step((p - 0.62) / 0.38) * (2. * std::f32::consts::PI),
        fill: 1. - smooth_step(p / 0.26),
    }
}

pub fn live_badge_running(elapsed_ms: f32) -> bool {
    elapsed_ms < LIVE_BADGE_MS
}

pub fn window_title(file: &str, dims: Option<(u32, u32)>, index: usize, total: usize) -> String {
    if total == 0 {
        return "NeoLinks".into();
    }
    let mut name = file.to_owned();
    if let Some((w, h)) = dims {
        name.push_str(&format!("    {w} × {h}"));
    }
    format!(
        "{name}    {} / {total}    —    NeoLinks",
        index.min(total - 1) + 1
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Live,
    Gif,
    Mute,
    Open,
    Film,
    Prev,
    Next,
    Out,
    Actual,
    In,
    Fit,
    Rotate,
    Full,
    Theme,
    Info,
    More,
    CopyImage,
    CopyName,
    CopyPath,
    RevealFile,
    OpenFolder,
    Sort,
    Back,
    Forward,
    Slideshow,
    Delete,
    Rename,
    CloseInfo,
    OpenMap,
    Retry,
}
use Action::*;

impl Action {
    pub const COUNT: usize = Retry as usize + 1;
    pub const ALL: [Action; Self::COUNT] = [
        Live, Gif, Mute, Open, Film, Prev, Next, Out, Actual, In, Fit, Rotate, Full, Theme, Info,
        More, CopyImage, CopyName, CopyPath, RevealFile, OpenFolder, Sort, Back, Forward,
        Slideshow, Delete, Rename, CloseInfo, OpenMap, Retry,
    ];
    pub fn index(self) -> usize {
        self as usize
    }
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
    pub fn caption(self, lang: usize, full: bool, dark: bool) -> (&'static str, &'static str) {
        let (name, key) = match self {
            Live => (LIVE_PLAY, "L"),
            Gif => (GIF_PLAY, "P"),
            Mute => (LIVE_MUTE, "M"),
            Open => (OPEN, "Ctrl+O"),
            Film => (FILMSTRIP, "G"),
            Prev => (PREV, "←"),
            Next => (NEXT, "→"),
            Out => (ZOOM_OUT, "−"),
            In => (ZOOM_IN, "+"),
            Actual => (ACTUAL, "1"),
            Fit => (FIT, "0"),
            Rotate => (ROTATE, "R"),
            Full if full => (EXIT, "F11"),
            Full => (FULLSCREEN, "F11"),
            Theme if dark => (THEME_LIGHT, "T"),
            Theme => (THEME_DARK, "T"),
            Info => (GALLERY_INFO_IMAGE, "I"),
            More => (MORE, ""),
            CopyImage => (COPY_IMAGE, "Ctrl+C"),
            CopyName => (COPY_NAME, ""),
            CopyPath => (COPY_PATH, "Ctrl+Shift+C"),
            RevealFile => (REVEAL_FILE, "Ctrl+Shift+E"),
            OpenFolder => (OPEN_FOLDER, "Ctrl+Shift+O"),
            Sort => (SORT_PHOTOS, "S"),
            Back => (HISTORY_BACK, "Alt+←"),
            Forward => (HISTORY_FORWARD, "Alt+→"),
            Slideshow => (SLIDESHOW, "F5"),
            Delete => (DELETE_PHOTO, "Del"),
            Rename => (RENAME_PHOTO, "F2"),
            CloseInfo => (CLOSE_INFO, ""),
            OpenMap => (OPEN_IN_MAP, ""),
            Retry => (RETRY_ACTION, ""),
        };
        (name[lang], key)
    }
    pub fn label(self, lang: usize, full: bool, dark: bool) -> String {
        let (name, key) = self.caption(lang, full, dark);
        if key.is_empty() {
            name.into()
        } else {
            format!("{name}   {key}")
        }
    }
}

/// Stable identity of a focusable control. Most controls are unique by action,
/// while the error page owns its own Retry/Next slots so they can never alias a
/// toolbar action in keyboard focus or UI Automation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlId {
    Action(Action),
    ErrorRetry,
    ErrorNext,
}

impl From<Action> for ControlId {
    fn from(action: Action) -> Self {
        Self::Action(action)
    }
}

impl ControlId {
    pub fn index(self) -> usize {
        match self {
            Self::Action(action) => action.index(),
            Self::ErrorRetry => Action::COUNT,
            Self::ErrorNext => Action::COUNT + 1,
        }
    }

    pub fn from_index(index: usize) -> Option<Self> {
        if let Some(action) = Action::from_index(index) {
            Some(Self::Action(action))
        } else {
            match index.checked_sub(Action::COUNT)? {
                0 => Some(Self::ErrorRetry),
                1 => Some(Self::ErrorNext),
                _ => None,
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Button {
    pub id: ControlId,
    pub action: Action,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Button {
    pub fn contains(self, Point(x, y): Point) -> bool {
        (self.x - x).abs() < self.width / 2. && (self.y - y).abs() < self.height / 2.
    }
}

pub struct Toolbar {
    pub buttons: Vec<Button>,
    pub dividers: Vec<f32>,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl Toolbar {
    pub fn contains(&self, Point(x, y): Point) -> bool {
        x >= self.left
            && x <= self.left + self.width
            && y >= self.top
            && y <= self.top + self.height
    }
}

#[derive(Clone, Copy)]
pub struct Layout {
    pub w: f32,
    pub h: f32,
    pub full: bool,
    pub empty: bool,
    pub multiple: bool,
    /// Logical left inset reserved by the docked info sidebar. Image, chrome
    /// and caption helpers keep full-window coordinates while centering the
    /// interactive content inside `[left, w]`.
    pub left: f32,
}

impl Layout {
    pub fn caption_height(self) -> f32 {
        if self.full {
            0.
        } else {
            caption::HEIGHT
        }
    }
    /// Windowed photographs live above a separate bottom dock, not underneath
    /// its controls. Fullscreen retains every pixel of the available canvas.
    pub fn photo_bottom(self, film_progress: f32) -> f32 {
        if self.full || self.empty {
            return self.h;
        }
        let film = if self.multiple && film_progress > 0. {
            crate::filmstrip::STRIP_GAP
                + crate::filmstrip::STRIP_HEIGHT * film_progress.clamp(0., 1.)
        } else {
            0.
        };
        (self.h - BAR - film).max(self.caption_height() + 1.)
    }
    pub fn bottom_chrome_near(self, p: Point, film_open: bool) -> bool {
        !self.full
            || (p.0 >= self.left
                && p.0 <= self.w
                && p.1 <= self.h
                && p.1
                    >= self.h
                        - BAR
                        - if film_open {
                            crate::filmstrip::STRIP_HEIGHT + crate::filmstrip::STRIP_GAP + 12.
                        } else {
                            12.
                        })
    }
    pub fn content_width(self) -> f32 {
        (self.w - self.left).max(0.)
    }
    pub fn content_center(self) -> Point {
        Point(
            self.left + self.content_width() / 2.,
            (self.h + self.caption_height()) / 2.,
        )
    }
    pub fn start(self) -> Button {
        Button {
            id: ControlId::Action(Open),
            action: Open,
            x: self.content_center().0,
            y: self.content_center().1 + 58.,
            width: 184.,
            height: 48.,
        }
    }
    pub fn folder(self) -> Button {
        let start = self.start();
        Button {
            id: ControlId::Action(OpenFolder),
            action: OpenFolder,
            y: start.y + 48.,
            height: 34.,
            ..start
        }
    }
    /// Primary recovery action on the manual decode-error page. The secondary
    /// Next button is laid out symmetrically only when the collection has more
    /// than one member.
    pub fn retry(self) -> Button {
        let center = self.content_center();
        Button {
            id: ControlId::ErrorRetry,
            action: Retry,
            x: if self.multiple {
                center.0 - 80.
            } else {
                center.0
            },
            y: center.1 + 58.,
            width: 144.,
            height: 44.,
        }
    }
    pub fn error_next(self) -> Button {
        let retry = self.retry();
        Button {
            id: ControlId::ErrorNext,
            action: Next,
            x: retry.x + 160.,
            y: retry.y,
            width: 144.,
            height: 44.,
        }
    }
    pub fn live(self) -> Button {
        Button {
            id: ControlId::Action(Live),
            action: Live,
            x: self.left + 14. + 44.,
            y: self.caption_height() + 14. + 16.,
            width: 88.,
            height: 32.,
        }
    }
    pub fn toolbar(self) -> Toolbar {
        // Button width, scale slot, gap, divider margin, padding and height.
        let regular = (36., 60., 4., 8., 6., BUTTON_HEIGHT);
        let compact = (29., 54., 1., 1.5, 2., COMPACT_BUTTON_HEIGHT);
        let reduced = (29., 54., 2., 0., 6., COMPACT_BUTTON_HEIGHT);
        let normal: &[&[Action]] = &[
            &[Open, Film, Prev, Next],
            &[Out, Actual, In],
            &[Fit, Rotate],
            &[Theme, Info, Full],
        ];
        let minimal: &[&[Action]] = &[&[Prev, Next, Actual, Fit, More]];
        let total_for = |groups: &[&[Action]], (small, slot, gap, margin, pad, _)| -> f32 {
            let width_of = |a: Action| if a == Actual { slot } else { small };
            let mut total = pad * 2.;
            for (gi, group) in groups.iter().enumerate() {
                if gi > 0 {
                    total += 1. + margin * 2.;
                }
                for (bi, action) in group.iter().enumerate() {
                    if bi > 0 {
                        total += gap;
                    }
                    total += width_of(*action);
                }
            }
            total
        };
        let content_width = self.content_width();
        let noncompact_total = total_for(normal, regular);
        let compact_total = total_for(normal, compact);
        let (groups, total, metrics) = if noncompact_total <= content_width {
            (normal, noncompact_total, regular)
        } else if compact_total <= content_width {
            (normal, compact_total, compact)
        } else {
            (minimal, total_for(minimal, reduced), reduced)
        };
        let (small, slot, gap, margin, pad, tall) = metrics;
        let width_of = |a: Action| if a == Actual { slot } else { small };
        let left = self.left + (content_width - total) / 2.;
        let mut x = left + pad;
        let center_y = self.h - BAR / 2.;
        let mut buttons = Vec::with_capacity(13);
        let mut dividers = Vec::with_capacity(3);
        for (gi, group) in groups.iter().enumerate() {
            if gi > 0 {
                dividers.push(x + margin + 0.5);
                x += margin * 2. + 1.;
            }
            for (bi, action) in group.iter().enumerate() {
                if bi > 0 {
                    x += gap;
                }
                let width = width_of(*action);
                buttons.push(Button {
                    id: ControlId::Action(*action),
                    action: *action,
                    x: x + width / 2.,
                    y: center_y,
                    width,
                    height: tall,
                });
                x += width;
            }
        }
        Toolbar {
            buttons,
            dividers,
            left,
            top: center_y - TOOLBAR_HEIGHT / 2.,
            width: total,
            height: TOOLBAR_HEIGHT,
        }
    }
    pub fn edge_center_y(self) -> f32 {
        (self.h + self.caption_height()) / 2.
    }
    pub fn edge_near(self, Point(x, y): Point) -> bool {
        let width = (self.content_width() * 0.16)
            .clamp(90., 140.)
            .min(self.content_width() * 0.25);
        self.multiple
            && !self.empty
            && y >= self.caption_height() + EDGE_TOP_GUARD
            && y <= self.h - EDGE_BOTTOM_GUARD
            && ((x >= self.left && x <= self.left + width) || (x >= self.w - width && x <= self.w))
    }
    pub fn edge(self, Point(x, y): Point) -> Option<Button> {
        if !self.edge_near(Point(x, y)) {
            return None;
        }
        let cy = self.edge_center_y();
        let (action, cx) = if x < self.left + self.content_width() / 2. {
            (Prev, self.left + EDGE_MARGIN + EDGE_SIZE / 2.)
        } else {
            (Next, self.w - EDGE_MARGIN - EDGE_SIZE / 2.)
        };
        Some(Button {
            id: ControlId::Action(action),
            action,
            x: cx,
            y: cy,
            width: EDGE_SIZE,
            height: EDGE_SIZE,
        })
    }
    pub fn edge_hit(self, p: Point) -> Option<Action> {
        self.edge(p).map(|b| b.action)
    }
    pub fn fullscreen_exit(self, Point(x, y): Point) -> Option<Button> {
        (self.full && !self.empty && x >= self.w - 100. && x <= self.w && (0. ..=96.).contains(&y))
            .then_some(Button {
                id: ControlId::Action(Full),
                action: Full,
                x: self.w - 30.,
                y: 30.,
                width: 40.,
                height: 40.,
            })
    }

    pub fn hit(self, p: Point) -> Option<Action> {
        if p.1 < self.caption_height() {
            return None;
        }
        if self.empty {
            return [self.start(), self.folder()]
                .into_iter()
                .find(|b| b.contains(p))
                .map(|b| b.action);
        }
        if self.fullscreen_exit(p).is_some_and(|b| b.contains(p)) {
            return Some(Full);
        }
        if let Some(action) = self.edge_hit(p) {
            return Some(action);
        }
        self.toolbar()
            .buttons
            .into_iter()
            .find(|b| b.contains(p) && (self.multiple || !matches!(b.action, Prev | Next | Film)))
            .map(|b| b.action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn action_from_index_round_trips_every_variant() {
        for i in 0..Action::COUNT {
            let action = Action::from_index(i).expect("in-bounds action index");
            assert_eq!(action.index(), i);
        }
        assert_eq!(Action::from_index(Action::COUNT), None);
        assert_eq!(Action::from_index(usize::MAX), None);
    }
    #[test]
    fn controls_fade_between_visible_and_idle_hidden() {
        assert_eq!(CONTROLS_FADE_MS, 300.);
        assert_eq!(fade_progress(0.), 0.);
        assert_eq!(fade_progress(300.), 1.);
        assert_eq!(fade_progress(600.), 1.);
        assert_eq!(fade_alpha(1., 0., 150.), 0.5);
        assert!(fade_progress(80.) < fade_progress(180.));
        assert_eq!(ChromeMode::Visible.target(), 1.);
        assert_eq!(ChromeMode::AutoHidden.target(), 0.);
        assert!(ChromeMode::Visible.interactive());
        assert!(!ChromeMode::AutoHidden.interactive());
        assert_eq!(
            chrome_after_move(ChromeMode::Visible, false),
            ChromeMode::Visible
        );
        assert_eq!(
            chrome_after_move(ChromeMode::AutoHidden, false),
            ChromeMode::AutoHidden
        );
        assert_eq!(
            chrome_after_move(ChromeMode::AutoHidden, true),
            ChromeMode::Visible
        );
    }
    #[test]
    fn pressed_icon_scale_is_084_without_changing_hit_geometry() {
        assert_eq!(PRESSED_ICON_SCALE, 0.84);
        let l = Layout {
            w: 800.,
            h: 600.,
            full: false,
            empty: false,
            multiple: true,

            left: 0.,
        };
        for b in l.toolbar().buttons {
            assert_eq!(l.hit(Point(b.x, b.y)), Some(b.action));
            assert_eq!(l.hit(Point(b.x + b.width * 0.49, b.y)), Some(b.action));
        }
    }
    #[test]
    fn trackpad_pinch_and_pan_track_interleaved_streams() {
        use windows::Win32::UI::{
            Input::Touch::{GID_PAN, GID_ZOOM},
            WindowsAndMessaging::{GF_BEGIN, GF_END},
        };
        let mut g = TrackpadGesture::default();
        let (d, z) = g.handle(GID_ZOOM.0, GF_BEGIN, Point(100., 100.), 200);
        assert_eq!(d, Point(0., 0.));
        assert_eq!(z, None);
        // Pan arrives in the middle of a pinch without resetting pinch distance.
        g.handle(GID_PAN.0, GF_BEGIN, Point(100., 100.), 0);
        let (d, _) = g.handle(GID_PAN.0, 0, Point(130., 120.), 0);
        assert_eq!(d, Point(30., 20.));
        let (_, z) = g.handle(GID_ZOOM.0, 0, Point(130., 120.), 300);
        assert!((z.unwrap() - 1.5).abs() < 1e-6);
        g.handle(GID_ZOOM.0, GF_END, Point(130., 120.), 300);
        g.handle(GID_PAN.0, GF_END, Point(130., 120.), 0);
        // After ending, a fresh pinch of the same distance starts from baseline.
        let (_, z) = g.handle(GID_ZOOM.0, 0, Point(130., 120.), 300);
        assert_eq!(z, None);
    }

    #[test]
    fn gesture_distinguishes_click_drag_and_long_press() {
        let mut click = PhotoGesture::begin(Point(100., 100.), DRAG_SLOP);
        assert!(click.clean_click());
        assert_eq!(click.move_to(Point(102., 101.)), Point(0., 0.));
        assert!(click.clean_click());
        let before = Point(100., 100.);
        let p = Point(110., 100.);
        let mut drag = PhotoGesture::begin(before, DRAG_SLOP);
        let first = drag.move_to(p);
        assert!(drag.moved && !drag.clean_click());
        assert_eq!(first, Point(6., 0.));
        assert_eq!(drag.move_to(Point(115., 100.)), Point(5., 0.));
        let mut hold = PhotoGesture::begin(Point(50., 50.), DRAG_SLOP);
        hold.begin_long_press();
        assert!(!hold.clean_click());
        assert_eq!(hold.move_to(Point(150., 150.)), Point(0., 0.));
        let mut cancelled = PhotoGesture::begin(Point(10., 10.), DRAG_SLOP);
        cancelled.active = false;
        assert!(!cancelled.clean_click());
    }
    #[test]
    fn live_badge_plays_mobile_timeline_once_and_stops() {
        let start = live_badge_pose(0.);
        assert_eq!(
            (start.open, start.dots, start.spin, start.fill),
            (0., 0., 0., 1.)
        );
        let ring = live_badge_pose(260.);
        assert_eq!(ring.open, 1.);
        assert_eq!(ring.fill, 0.);
        assert!(ring.dots > 0. && ring.dots < 0.1);
        assert_eq!(ring.spin, 0.);
        let dots = live_badge_pose(620.);
        assert_eq!(dots.dots, 1.);
        assert_eq!(dots.spin, 0.);
        let half = live_badge_pose(810.);
        assert!((half.spin - std::f32::consts::PI).abs() < 1e-4);
        let end = live_badge_pose(1000.);
        assert_eq!((end.open, end.dots, end.fill), (1., 1., 0.));
        assert!((end.spin - 2. * std::f32::consts::PI).abs() < 1e-4);
        let still = live_badge_pose(1800.);
        assert_eq!(still, end);
        assert!(live_badge_running(999.));
        assert!(!live_badge_running(1000.));
        assert!(!live_badge_running(1800.));
    }
    #[test]
    fn wheel_zoom_interpolates_and_accumulates_exact_notches() {
        use std::time::Duration;
        let mut v = View {
            viewport: Point(800., 600.),
            size: Point(2400., 1800.),
            ..Default::default()
        };
        v.zoom(1., v.center());
        let mut z = ZoomMotion::default();
        let start = Instant::now();
        let anchor = Point(600., 230.);
        let initial = v.scale();
        z.wheel(&mut v, 1., anchor, start);
        assert_eq!(v.scale(), initial);
        let mut prev = initial;
        for ms in [10, 20, 30, 40, 60, 80, 100, 120] {
            assert!(z.step(&mut v, start + Duration::from_millis(ms)));
            assert!(v.scale() > prev && v.scale() < 1.2);
            let local_x = (anchor.0 - v.center().0 - v.pan.0) / v.scale();
            assert!((local_x - 200.).abs() < 0.001);
            prev = v.scale();
        }
        assert!(!z.step(&mut v, start + Duration::from_millis(150)));
        assert!((v.scale() - 1.2).abs() < 0.00001);
        let t = start + Duration::from_millis(200);
        z.wheel(&mut v, 1., anchor, t);
        let rt = t + Duration::from_millis(30);
        z.step(&mut v, rt);
        let before = v.scale();
        z.wheel(&mut v, 1., anchor, rt);
        assert!((v.scale() - before).abs() < 0.000001);
        z.step(&mut v, rt + Duration::from_millis(160));
        assert!((v.scale() - 1.728).abs() < 0.0001);
        z.wheel(&mut v, -1., anchor, rt + Duration::from_millis(180));
        z.step(&mut v, rt + Duration::from_millis(210));
        assert!(v.scale() < 1.728 && v.scale() > 1.44);
        z.cancel();
        v.fit();
        let fitted = v.scale();
        assert!(!z.step(&mut v, rt + Duration::from_millis(400)));
        assert_eq!(v.scale(), fitted);
    }
    #[test]
    fn double_click_zoom_returns_to_fit_even_after_wheel() {
        use std::time::Duration;
        let mut v = View {
            viewport: Point(800., 600.),
            size: Point(2400., 1800.),
            ..Default::default()
        };
        let fit = v.scale();
        let mut z = ZoomMotion::default();
        let a = Point(570., 290.);
        let now = Instant::now();
        z.double_click(&mut v, a, now);
        assert!(z.step(&mut v, now + Duration::from_millis(50)));
        assert!(v.scale() > fit && v.scale() < fit * 2.5);
        z.step(&mut v, now + Duration::from_millis(160));
        assert!((v.scale() - fit * 2.5).abs() < 0.0001);
        z.double_click(&mut v, a, now + Duration::from_millis(170));
        z.step(&mut v, now + Duration::from_millis(330));
        assert_eq!(v.scale(), fit);
        assert_eq!(v.pan, Point(0., 0.));
        v.viewport = Point(600., 450.);
        assert!(v.scale() < fit);
        z.wheel(&mut v, 1., a, now + Duration::from_millis(340));
        z.double_click(&mut v, a, now + Duration::from_millis(360));
        z.step(&mut v, now + Duration::from_millis(520));
        assert_eq!(v.scale(), 0.25);
    }
    #[test]
    fn zoom_keeps_anchor_and_limits_drag() {
        let mut v = View {
            viewport: Point(800., 600.),
            size: Point(1600., 1200.),
            ..Default::default()
        };
        assert_eq!(v.scale(), 0.5);
        v.zoom(1., Point(600., 200.));
        assert_eq!(v.pan, Point(-200., 100.));
        v.pan = Point(900., -999.);
        v.constrain();
        assert_eq!(v.pan, Point(400., -300.));
        v.rotate();
        assert_eq!(v.pan, Point(0., 0.));
        assert_eq!(v.scale(), 0.375);
    }
    #[test]
    fn desktop_explicit_zoom_and_fit_keep_pointer_anchor() {
        let mut v = View {
            viewport: Point(800., 600.),
            size: Point(1600., 800.),
            ..Default::default()
        };
        assert_eq!((v.scale(), v.pan), (0.5, Point(0., 0.)));
        v.zoom(1., Point(600., 200.));
        assert_eq!((v.scale(), v.pan), (1., Point(-200., 100.)));
        let local = Point((600. - 400. + 200.) / 1., (200. - 300. - 100.) / 1.);
        let screen = Point(
            400. + v.pan.0 + local.0 * v.scale(),
            300. + v.pan.1 + local.1 * v.scale(),
        );
        assert!((screen.0 - 600.).abs() < 1e-3 && (screen.1 - 200.).abs() < 1e-3);
        v.fit();
        assert_eq!((v.scale(), v.pan), (0.5, Point(0., 0.)));
        let mut small = View {
            viewport: Point(800., 600.),
            size: Point(200., 200.),
            ..Default::default()
        };
        assert_eq!(small.scale(), 1.);
        small.fit();
        assert_eq!(small.scale(), 3.);
    }
    #[test]
    fn small_images_fit_only_on_request() {
        let mut v = View {
            viewport: Point(800., 600.),
            size: Point(200., 200.),
            ..Default::default()
        };
        assert_eq!(v.scale(), 1.);
        v.full_screen = true;
        assert_eq!(v.scale(), 3.);
        v.full_screen = false;
        v.fit();
        assert_eq!(v.scale(), 3.);
        v.zoom(1., v.center());
        assert_eq!(v.scale(), 1.);
    }
    #[test]
    fn title_keeps_filename_dimensions_and_directory_position() {
        assert_eq!(
            window_title("lake.jpg", Some((1024, 968)), 1, 5),
            "lake.jpg    1024 × 968    2 / 5    —    NeoLinks"
        );
        assert_eq!(
            window_title("broken.jpg", None, 0, 1),
            "broken.jpg    1 / 1    —    NeoLinks"
        );
        assert_eq!(window_title("", None, 0, 0), "NeoLinks");
    }
    #[test]
    fn theme_toggles_and_action_labels_cover_both_languages() {
        assert_eq!(Theme::Light.toggled(), Theme::Dark);
        assert_eq!(Theme::Dark.toggled(), Theme::Light);
        assert!(Theme::Dark.dark() && !Theme::Light.dark());
        assert_ne!(Theme.label(0, false, false), Theme.label(0, false, true));
        for lang in [0, 1] {
            for dark in [false, true] {
                assert!(!Theme.label(lang, false, dark).is_empty());
            }
        }
    }
    #[test]
    fn toolbar_fits_narrow_window_and_hit_matches_display() {
        for (w, h, full, compact) in [
            (560., 345., false, false),
            (960., 700., false, false),
            (1366., 900., true, false),
            (430., 400., false, true),
        ] {
            let l = Layout {
                w,
                h,
                full,
                empty: false,
                multiple: true,

                left: 0.,
            };
            let tb = l.toolbar();
            assert!(tb.left >= 0. && tb.left + tb.width <= w);
            assert!(tb.top >= 0. && tb.top + tb.height <= h);
            let expected_height = if compact {
                COMPACT_BUTTON_HEIGHT
            } else {
                BUTTON_HEIGHT
            };
            let mut last_right = tb.left;
            for b in &tb.buttons {
                assert_eq!(b.height, expected_height);
                assert!(b.x - b.width / 2. >= tb.left);
                assert!(b.x + b.width / 2. <= tb.left + tb.width + 0.01);
                assert!(b.x - b.width / 2. >= last_right);
                last_right = b.x + b.width / 2.;
                let actual = tb.buttons.iter().find(|b| b.action == Actual).unwrap();
                assert_eq!(actual.width, if compact { 54. } else { 60. });
                assert_eq!(l.hit(Point(b.x, b.y)), Some(b.action));
                assert_ne!(l.hit(Point(b.x, b.y - b.height / 2. - 3.)), Some(b.action));
                for lang in [0, 1] {
                    assert!(!b.action.label(lang, false, false).is_empty());
                    assert!(!b.action.label(lang, true, true).is_empty());
                }
            }
            assert_eq!(tb.dividers.len(), 3);
            let info = tb.buttons.iter().find(|b| b.action == Info).unwrap();
            assert_eq!(l.hit(Point(info.x, info.y)), Some(Info));
            for lang in [0, 1] {
                let label = Info.label(lang, false, false);
                assert!(label.contains("I"));
                assert!(label.contains(crate::strings::GALLERY_INFO_IMAGE[lang]));
            }
        }
        let single = Layout {
            w: 640.,
            h: 480.,
            full: false,
            empty: false,
            multiple: false,

            left: 0.,
        };
        for b in single.toolbar().buttons {
            match b.action {
                Prev | Next | Film => assert_eq!(single.hit(Point(b.x, b.y)), None),
                _ => assert_eq!(single.hit(Point(b.x, b.y)), Some(b.action)),
            }
        }
    }
    #[test]
    fn filmstrip_button_follows_open_and_fits_narrow_windows() {
        for w in [400., 430., 560.] {
            let l = Layout {
                w,
                h: 400.,
                full: false,
                empty: false,
                multiple: true,

                left: 0.,
            };
            let tb = l.toolbar();
            assert_eq!(tb.buttons[0].action, Open);
            assert_eq!(tb.buttons[1].action, Film);
            assert!(tb.left >= 0. && tb.left + tb.width <= w + 0.001);
            let film = tb.buttons[1];
            assert_eq!(l.hit(Point(film.x, film.y)), Some(Film));
            for lang in [0, 1] {
                let label = Film.label(lang, false, false);
                assert!(label.contains("G"));
                assert!(label.contains(FILMSTRIP[lang]));
            }
            let single = Layout {
                multiple: false,
                ..l
            };
            assert_eq!(single.hit(Point(film.x, film.y)), None);
        }
    }

    #[test]
    fn toolbar_keeps_fixed_scale_slot_and_vertical_anchor() {
        let a = Layout {
            w: 800.,
            h: 500.,
            full: false,
            empty: false,
            multiple: true,

            left: 0.,
        };
        let b = Layout {
            w: 800.,
            h: 900.,
            full: true,
            empty: false,
            multiple: true,

            left: 0.,
        };
        let a_buttons = a.toolbar().buttons;
        let b_buttons = b.toolbar().buttons;
        for (x, y) in a_buttons.iter().zip(&b_buttons) {
            assert_eq!(x.action, y.action);
            assert_eq!(x.x, y.x);
            assert_eq!(x.width, y.width);
        }
        let actual = a_buttons.iter().find(|b| b.action == Actual).unwrap();
        assert_eq!(actual.width, 60.);
        assert_eq!(a.toolbar().buttons[0].y, a.h - BAR / 2.);
        assert_eq!(b.toolbar().buttons[0].y, b.h - BAR / 2.);
    }
    #[test]
    fn edge_arrows_keep_visual_size_but_have_broad_hit_zones() {
        let l = Layout {
            w: 800.,
            h: 600.,
            full: false,
            empty: false,
            multiple: true,

            left: 0.,
        };
        let cy = l.edge_center_y();
        assert_eq!(cy, (600. + caption::HEIGHT) / 2.);
        let left = l.edge(Point(30., cy)).unwrap();
        let right = l.edge(Point(770., cy)).unwrap();
        assert_eq!((left.action, right.action), (Prev, Next));
        assert_eq!(l.hit(Point(left.x, left.y)), Some(Prev));
        assert_eq!(l.hit(Point(right.x, right.y)), Some(Next));
        assert!(l.edge(Point(64., cy)).is_some());
        assert_eq!(l.hit(Point(64., cy)), Some(Prev));
        assert_eq!(l.hit(Point(100., cy - 120.)), Some(Prev));
        assert!(l.edge(Point(736., cy)).is_some());
        assert_eq!(l.hit(Point(736., cy)), Some(Next));
        assert_eq!(l.hit(Point(700., cy + 100.)), Some(Next));
        assert_eq!(l.hit(Point(30., 560.)), None);
        assert_eq!(l.hit(Point(400., cy)), None);
        assert!(l.edge(Point(400., cy)).is_none());
        assert!(l.edge(Point(30., 40.)).is_none());
        let one = Layout {
            multiple: false,
            ..l
        };
        assert!(one.edge(Point(30., cy)).is_none());
        let side = Layout { left: 220., ..l };
        assert_eq!(side.edge_hit(Point(100., cy)), None);
        assert_eq!(side.edge_hit(Point(270., cy)), Some(Prev));
        let full = Layout { full: true, ..l };
        assert!(full.fullscreen_exit(Point(400., 300.)).is_none());
        assert!(l.fullscreen_exit(Point(770., 30.)).is_none());
        assert_eq!(full.hit(Point(770., 30.)), Some(Full));
        assert_eq!(full.hit(Point(30., 300.)), Some(Prev));
        assert_eq!(full.hit(Point(770., 300.)), Some(Next));
    }
    #[test]
    fn caption_height_offsets_view_and_controls_in_windowed_mode_only() {
        let windowed = Layout {
            w: 800.,
            h: 600.,
            full: false,
            empty: false,
            multiple: true,

            left: 0.,
        };
        let full = Layout {
            full: true,
            ..windowed
        };
        assert_eq!(windowed.caption_height(), caption::HEIGHT);
        assert_eq!(full.caption_height(), 0.);
        assert_eq!(windowed.live().y, caption::HEIGHT + 30.);
        assert_eq!(full.live().y, 30.);
        assert_eq!(
            windowed.edge_center_y(),
            caption::HEIGHT + (600. - caption::HEIGHT) / 2.
        );
        assert_eq!(full.edge_center_y(), 300.);
        let start = windowed.start();
        assert!(start.y > 600. / 2. + 58.);
        assert_eq!(full.start().y, 300. + 58.);
        assert!(windowed
            .toolbar()
            .buttons
            .iter()
            .all(|b| b.y > caption::HEIGHT + 100.));
        // Nothing in the title strip belongs to the photo/toolbar controls.
        assert_eq!(
            windowed.hit(Point(windowed.live().x, caption::HEIGHT - 1.)),
            None
        );
        assert!(full.live().contains(Point(full.live().x, 30.)));
        assert_eq!(full.caption_height(), 0.);
    }
    #[test]
    fn docked_sidebar_keeps_switching_controls_inside_content_column() {
        let wide = Layout {
            w: 1000.,
            h: 760.,
            full: false,
            empty: false,
            multiple: true,
            left: 372.,
        };
        let toolbar = wide.toolbar();
        assert!(toolbar.left >= wide.left);
        assert!(toolbar.left + toolbar.width <= wide.w + 0.001);
        assert!((toolbar.width - 551.).abs() < 0.001);
        let prev = wide
            .edge(Point(wide.left + 20., wide.edge_center_y()))
            .unwrap();
        assert_eq!(prev.action, Prev);
        assert!(prev.x - prev.width / 2. >= wide.left);
        assert!(wide.edge(Point(100., wide.edge_center_y())).is_none());
        let next = wide
            .edge(Point(wide.w - 20., wide.edge_center_y()))
            .unwrap();
        assert_eq!(next.action, Next);
        assert_eq!(wide.live().x, wide.left + 58.);
        assert!(!wide.edge_near(Point(wide.left - 20., wide.edge_center_y())));
        assert!(wide.edge_near(Point(wide.left + 20., wide.edge_center_y())));

        // Medium width fits the compact toolbar inside the content column.
        let medium = Layout { w: 800., ..wide };
        let tb = medium.toolbar();
        assert!(tb.left >= medium.left);
        assert!(tb.left + tb.width <= medium.w + 0.001);
        assert!(tb.width < 551.);

        // Even at the minimum content width the toolbar stays off the sidebar.
        let narrow = Layout {
            w: 560.,
            h: 400.,
            full: false,
            empty: false,
            multiple: true,
            left: 360.,
        };
        let tb = narrow.toolbar();
        assert!(tb.left >= narrow.left);
        assert_eq!(
            tb.buttons.iter().map(|b| b.action).collect::<Vec<_>>(),
            [Prev, Next, Actual, Fit, More]
        );
        for width in [200., 396.9, 397., 550.9, 551., 800.] {
            let l = Layout {
                w: narrow.left + width,
                ..narrow
            };
            let bar = l.toolbar();
            assert!(bar.left >= l.left && bar.left + bar.width <= l.w);
            assert_eq!(
                bar.width,
                if width < 397. {
                    190.
                } else if width < 551. {
                    397.
                } else {
                    551.
                }
            );
            for b in bar.buttons {
                assert_eq!(l.hit(Point(b.x, b.y)), Some(b.action));
            }
        }
        assert!(tb.left + tb.width <= narrow.w + 0.001);
        assert!(tb.buttons.iter().any(|b| b.action == Prev));
        assert!(tb.buttons.iter().any(|b| b.action == Next));
        assert_eq!(narrow.start().x, narrow.left + narrow.content_width() / 2.);
    }

    #[test]
    fn start_and_live_buttons_are_fixed_and_inside_narrow_window() {
        for (w, h) in [(560., 400.), (430., 360.)] {
            let l = Layout {
                w,
                h,
                full: false,
                empty: true,
                multiple: false,

                left: 0.,
            };
            let start = l.start();
            assert_eq!(l.hit(Point(start.x, start.y)), Some(Open));
            assert!((start.x - w / 2.).abs() < 0.01);
            assert!(start.x - start.width / 2. >= 0.);
            assert!(start.x + start.width / 2. <= w);
            assert!(start.y + start.height / 2. <= h);
            let live = l.live();
            assert_eq!(live.action, Live);
            assert!(live.x - live.width / 2. >= 0.);
            assert!(live.y - live.height / 2. >= 0.);
            assert!(live.contains(Point(live.x, live.y)));
            assert_eq!(l.hit(Point(start.x - start.width / 2. - 2., start.y)), None);
        }
    }
}

#[cfg(test)]
mod dock_tests {
    use super::*;
    #[test]
    fn windowed_dock_never_covers_fitted_photo() {
        let l = Layout {
            w: 1200.,
            h: 800.,
            full: false,
            empty: false,
            multiple: true,
            left: 0.,
        };
        assert!(l.photo_bottom(0.) <= l.toolbar().top);
        let strip = crate::filmstrip::layout(l, 10, 0.);
        for progress in [0.1, 0.5, 0.9, 1.] {
            let visible_top = strip.strip.bottom() - strip.strip.height * progress;
            assert!(l.photo_bottom(progress) <= visible_top);
        }
        let full = Layout { full: true, ..l };
        assert_eq!(full.photo_bottom(1.), full.h);
        assert!(!full.bottom_chrome_near(Point(600., 400.), true));
        assert!(full.bottom_chrome_near(Point(600., 790.), true));
        assert!(full.bottom_chrome_near(Point(600., 660.), true));
        assert!(!full.bottom_chrome_near(Point(600., 660.), false));
    }
}
