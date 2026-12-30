#![cfg_attr(not(test), windows_subsystem = "windows")]

mod accessibility;
mod anim;
mod cache;
mod caption;
mod collection;
mod file_actions;
mod filmstrip;
mod gif;
mod glass;
mod hover_tip;
mod info;
mod mip;
mod motion;
mod paint;
mod photos;
mod playback;
mod settings;
mod shell_integration;
mod single_window;
mod uia;
mod update;
mod view;
mod viewer_menu;
mod watch;
mod strings {
    include!(concat!(env!("OUT_DIR"), "/strings.rs"));
}

use anim::PressFeedback;
use caption::CaptionAction;
use hover_tip::{HoverTip, TIP_DELAY_MS};
use paint::Painter;
use photos::{Photos, Reply, Request};
use std::{
    cell::RefCell,
    ffi::c_void,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use view::*;
use windows::{
    core::{w, Result, BOOL, HSTRING, PCWSTR},
    Win32::{
        Foundation::*,
        Globalization::GetUserDefaultUILanguage,
        Graphics::{
            Dwm::{
                DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
            },
            Gdi::*,
        },
        System::{
            Com::*,
            LibraryLoader::GetModuleHandleW,
            SystemServices::{
                GC_PAN, GC_PAN_WITH_SINGLE_FINGER_HORIZONTALLY,
                GC_PAN_WITH_SINGLE_FINGER_VERTICALLY, GC_ZOOM,
            },
        },
        UI::{
            Controls::WM_MOUSELEAVE,
            HiDpi::*,
            Input::{
                Ime::{ImmAssociateContext, HIMC},
                KeyboardAndMouse::*,
                Touch::{
                    CloseGestureInfoHandle, GetGestureInfo, SetGestureConfig, GESTURECONFIG,
                    GESTUREINFO, GID_PAN, GID_ZOOM, HGESTUREINFO,
                },
            },
            Shell::{DragAcceptFiles, HDROP},
            WindowsAndMessaging::*,
        },
    },
};

const PICK: u32 = WM_APP + 2;
const TOGGLE: u32 = WM_APP + 3;
const APP_MENU: u32 = WM_APP + 14;
const PHOTO_MENU: u32 = WM_APP + 15;
const SORT_MENU: u32 = WM_APP + 17;
const TIP: usize = 1;
const SLOW: usize = 2;
const HOLD: usize = 3;
const NOTICE: usize = 4;
const CHROME: usize = 5;
const FADE: usize = 6;
const LIVE_BADGE: usize = 7;
const ANIM: usize = 9;
const INFO_SLOW: usize = 10;
const FILE_NOTICE: usize = 11;
const SORT_SLOW: usize = 12;
const SLIDESHOW: usize = 15;
const SLIDESHOW_INTERVAL_MS: u32 = 4000;
const HISTORY_LIMIT: usize = 256;
const INFO_REFRESH_DELAY: u32 = 1200;
const HIDE_DELAY: u32 = 3000;
const WM_NCUAHDRAWCAPTION: u32 = 0x00AE;
const WM_NCUAHDRAWFRAME: u32 = 0x00AF;

#[derive(Clone, Copy, Debug)]
struct FadeAlpha {
    value: f32,
    from: f32,
    to: f32,
    started: Option<Instant>,
}

impl Default for FadeAlpha {
    fn default() -> Self {
        Self {
            value: 1.,
            from: 1.,
            to: 1.,
            started: None,
        }
    }
}

impl FadeAlpha {
    fn set_now(&mut self, target: f32) {
        self.value = target;
        self.from = target;
        self.to = target;
        self.started = None;
    }
    fn finish_now(&mut self) {
        let target = self.to;
        self.set_now(target);
    }
    fn animate_to(&mut self, target: f32, now: Instant) {
        if (self.to - target).abs() < 0.0001
            && (self.started.is_some() || (self.value - target).abs() < 0.0001)
        {
            return;
        }
        if (self.value - target).abs() < 0.0001 {
            self.value = target;
            self.from = target;
            self.to = target;
            self.started = None;
            return;
        }
        self.from = self.value;
        self.to = target;
        self.started = Some(now);
    }
    fn step(&mut self, now: Instant) -> bool {
        if let Some(start) = self.started {
            let elapsed = now.saturating_duration_since(start).as_secs_f32() * 1000.;
            self.value = fade_alpha(self.from, self.to, elapsed);
            if elapsed >= CONTROLS_FADE_MS {
                self.value = self.to;
                self.started = None;
            }
        }
        self.started.is_some()
    }
}

fn push_history(stack: &mut Vec<PathBuf>, path: PathBuf) {
    if stack.last() != Some(&path) {
        stack.push(path);
        if stack.len() > HISTORY_LIMIT {
            let excess = stack.len() - HISTORY_LIMIT;
            stack.drain(..excess);
        }
    }
}

struct GestureInfoGuard(HGESTUREINFO);

impl Drop for GestureInfoGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseGestureInfoHandle(self.0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshOutcome {
    Unchanged,
    Updated,
    Restored,
    CurrentMissing,
}

#[derive(Default)]
struct Model {
    lang: usize,
    window: Point,
    dpi: f32,
    view_margin: f32,
    view_left: f32,
    content_left: f32,
    view: View,
    zoom_motion: ZoomMotion,
    theme: Theme,
    theme_pref: settings::ThemePreference,
    system_dark: bool,
    high_contrast: bool,
    hc_palette: Option<paint::Palette>,
    reduce_motion: bool,
    focus: Option<Action>,
    files: Vec<PathBuf>,
    history_back: Vec<PathBuf>,
    history_forward: Vec<PathBuf>,
    pending_history_open: Option<PathBuf>,
    slideshow: bool,
    trackpad: TrackpadGesture,
    order: Option<collection::Order>,
    requested_order: Option<collection::Order>,
    sort_slow: bool,
    index: usize,
    generation: u64,
    shown: Option<u64>,
    displayed_caption: Option<(PathBuf, usize, usize)>,
    staged_info: Option<info::Reply>,
    pixels: Option<Arc<photos::Pixels>>,
    active_stamp: Option<(u64, u64)>,
    watch_dir: Option<PathBuf>,
    image_serial: u64,
    gif: gif::Player,
    live: playback::Player,
    live_badge_elapsed: f32,
    live_badge_start: Option<Instant>,
    error: bool,
    decode_error: Option<photos::DecodeError>,
    preview_only: bool,
    loading: bool,
    slow: bool,
    file_notice: Option<&'static str>,
    updates: update::Updater,
    mouse: Point,
    photo: PhotoGesture,
    edge_press: Option<Action>,
    hold_armed: bool,
    pressed: Option<Action>,
    press: [PressFeedback; Action::COUNT],
    tip: HoverTip,
    chrome_mode: ChromeMode,
    chrome_fade: FadeAlpha,
    last_clean_photo_click: bool,
    saved: Option<WINDOWPLACEMENT>,
    zoomed: bool,
    caption: caption::CaptionState,
    film: filmstrip::Filmstrip,
    info: info::InfoState,
}

impl Model {
    unsafe fn advance_gif(&mut self, hwnd: HWND) {
        if let Some(pixels) = self.gif.tick(hwnd) {
            self.pixels = Some(pixels);
            self.image_serial += 1;
            redraw(hwnd);
        }
    }
    fn apply_refresh_list(&mut self, files: Vec<PathBuf>) -> RefreshOutcome {
        if files == self.files {
            return RefreshOutcome::Unchanged;
        }
        if self.files.is_empty() || self.files.get(self.index).is_none() {
            if files.is_empty() {
                return RefreshOutcome::Unchanged;
            }
            self.files = files;
            self.index = 0;
            self.film.cancel_press();
            self.follow_film(filmstrip::Follow::Center);
            self.remember_caption();
            return RefreshOutcome::Restored;
        }
        if let Some(active) = self.files.get(self.index).cloned() {
            let found = files.iter().position(|p| *p == active).or_else(|| {
                files.iter().position(|p| {
                    p.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&active.as_os_str().to_string_lossy())
                })
            });
            if let Some(idx) = found {
                self.files = files;
                self.index = idx;
                self.film.cancel_press();
                self.follow_film(filmstrip::Follow::Center);
                if !self.loading {
                    self.remember_caption();
                }
                return RefreshOutcome::Updated;
            }
        }
        self.files = files;
        RefreshOutcome::CurrentMissing
    }

    fn reorder(&mut self, files: Vec<PathBuf>, order: collection::Order) -> bool {
        let Some(active) = self.files.get(self.index) else {
            return false;
        };
        let Some(index) = files.iter().position(|path| path == active) else {
            return false;
        };
        self.files = files;
        self.index = index;
        self.order = Some(order);
        self.film.cancel_press();
        self.follow_film(filmstrip::Follow::Center);
        if !self.loading {
            self.remember_caption();
        }
        true
    }
    fn record_history(&mut self) {
        let Some(current) = self.files.get(self.index).cloned() else {
            return;
        };
        push_history(&mut self.history_back, current);
        self.history_forward.clear();
    }
    fn take_history_step(
        &mut self,
        delta: isize,
        exists: impl Fn(&Path) -> bool,
    ) -> Option<PathBuf> {
        let current = self.files.get(self.index)?.clone();
        let back = delta < 0;
        let stack = if back {
            &mut self.history_back
        } else {
            &mut self.history_forward
        };
        let mut target = None;
        while let Some(path) = stack.pop() {
            if path != current && exists(&path) {
                target = Some(path);
                break;
            }
        }
        let target = target?;
        if back {
            push_history(&mut self.history_forward, current);
        } else {
            push_history(&mut self.history_back, current);
        }
        Some(target)
    }
    fn remember_caption(&mut self) {
        self.displayed_caption = self
            .files
            .get(self.index)
            .map(|path| (path.clone(), self.index, self.files.len()));
    }
    fn caption_file(&self) -> (Option<&PathBuf>, usize, usize) {
        if self.loading {
            if let Some((path, index, total)) = &self.displayed_caption {
                return (Some(path), *index, *total);
            }
        }
        (self.files.get(self.index), self.index, self.files.len())
    }
    fn receive_info(&mut self, reply: info::Reply) -> bool {
        let info::Reply::Info(id, document) = reply;
        if id != self.generation || !self.info.is_open() {
            return false;
        }
        // Metadata can beat image decoding by hundreds of milliseconds.
        // Keep the visible photo, caption and document on the same generation.
        if self.loading && self.pixels.is_some() {
            self.staged_info = Some(info::Reply::Info(id, document));
            return false;
        }
        self.info.on_reply(id, document)
    }
    fn image_ready(&self) -> bool {
        !self.preview_only
            && !self.error
            && self.shown == Some(self.generation)
            && self.pixels.is_some()
    }
    fn error_text(&self) -> (&'static str, &'static str) {
        use crate::strings::*;
        match self.decode_error {
            Some(photos::DecodeError::MissingCodec) => {
                (ERROR_CODEC[self.lang], ERROR_CODEC_HINT[self.lang])
            }
            Some(photos::DecodeError::TooLarge) => {
                (ERROR_SIZE[self.lang], ERROR_SIZE_HINT[self.lang])
            }
            _ => (ERROR[self.lang], RETRY[self.lang]),
        }
    }
    unsafe fn post_photo_menu(&mut self, hwnd: HWND, point: POINT, above: bool) {
        self.clear_tip(hwnd);
        let lp = LPARAM(((point.y as u16 as usize) << 16 | point.x as u16 as usize) as isize);
        let _ = PostMessageW(Some(hwnd), PHOTO_MENU, WPARAM(above as usize), lp);
        redraw(hwnd);
    }
    fn press_scale(&self, action: Action) -> f32 {
        if self.reduce_motion {
            1.
        } else {
            self.press[action.index()].value()
        }
    }
    fn press_active(&self) -> bool {
        self.press.iter().any(|p| p.active())
    }
    fn animations_active(&self) -> bool {
        self.zoom_motion.active()
            || self.press_active()
            || self.film.is_animating()
            || self.info.is_animating()
            || self.info.loading
    }
    unsafe fn sync_anim_timer(&self, hwnd: HWND) {
        if self.animations_active() {
            SetTimer(
                Some(hwnd),
                ANIM,
                if self.zoom_motion.active() || self.info.is_animating() || self.film.is_animating()
                {
                    10
                } else {
                    16
                },
                None,
            );
        } else {
            let _ = KillTimer(Some(hwnd), ANIM);
        }
    }
    fn press_down(&mut self, action: Action, now: Instant) {
        if !self.reduce_motion {
            self.press[action.index()].down(now);
        }
    }
    fn press_up(&mut self, action: Action, now: Instant) {
        if self.reduce_motion {
            self.press[action.index()].settle();
        } else {
            self.press[action.index()].release(now);
        }
    }
    fn step_animations(&mut self, now: Instant) -> bool {
        if self.reduce_motion {
            self.finish_animations_now();
            return false;
        }
        let mut active = self.zoom_motion.step(&mut self.view, now);
        for p in &mut self.press {
            if p.active() {
                active |= p.step(now);
            }
        }
        let film_was_animating = self.film.is_animating();
        if self.film.step(now) {
            active = true;
        }
        let info_was_animating = self.info.is_animating();
        if self.info.step_reveal(now) {
            active = true;
        }
        if info_was_animating || film_was_animating {
            // Update transforms every frame; thumbnail requests only after the
            // sidebar settles, avoiding churn as cells cross width thresholds.
            self.recompute_viewport();
            if info_was_animating && !self.info.is_animating() {
                self.refresh_film();
            }
        }
        if self.info.advance_spinner(now) {
            active = true;
        }
        active
    }
    fn layout(&self) -> Layout {
        let w = self.window.0 / self.dpi;
        let h = self.window.1 / self.dpi;
        let left = if self.files.is_empty() {
            0.
        } else {
            self.info.inset(w)
        };
        Layout {
            w,
            h,
            full: self.saved.is_some(),
            empty: self.files.is_empty() || self.error,
            multiple: self.files.len() > 1,
            left,
        }
    }
    fn view_offset(&self) -> f32 {
        if self.saved.is_some() {
            0.
        } else {
            caption::HEIGHT * self.dpi
        }
    }
    fn view_point(&self, p: Point) -> Point {
        Point(
            p.0 - self.view_left,
            p.1 - self.view_offset() - self.view_margin,
        )
    }
    /// Recompute the image viewport and content-aware control placement when
    /// the window or the docked sidebar width/inset changes.
    fn recompute_geometry(&mut self) {
        self.recompute_viewport();
        self.refresh_film();
    }
    fn recompute_viewport(&mut self) {
        let previous_viewport = self.view.viewport;
        let previous_origin = self.view_left;
        let top = self.view_offset();
        let l = self.layout();
        self.content_left = l.left * self.dpi;
        self.view.full_screen = self.saved.is_some();
        let bottom = self.photo_bottom();
        let margin = if self.saved.is_some() {
            0.
        } else {
            (IMAGE_MARGIN * self.dpi)
                .min(self.window.0 * 0.2)
                .min((bottom - top).max(0.) * 0.2)
        };
        self.view_margin = margin;
        self.view_left = self.content_left + margin;
        self.view.viewport = Point(
            (self.window.0 - self.view_left - margin).max(1.),
            (bottom - top - margin * 2.).max(1.),
        );
        if previous_viewport != self.view.viewport || previous_origin != self.view_left {
            self.zoom_motion.cancel();
        }
        self.view.constrain();
    }
    fn photo_bottom(&self) -> f32 {
        self.layout().photo_bottom(self.film.progress()) * self.dpi
    }
    fn bottom_chrome_near(&self, p: Point) -> bool {
        self.layout().bottom_chrome_near(p, self.film.is_visual())
    }
    fn caption_button(&self, logical: Point) -> Option<CaptionAction> {
        let l = self.layout();
        if l.full {
            None
        } else {
            caption::button_at(l.w, self.zoomed, logical)
        }
    }
    unsafe fn hit_test(&self, physical: Point) -> i32 {
        let l = self.layout();
        let logical = Point(physical.0 / self.dpi, physical.1 / self.dpi);
        if l.full {
            return HTCLIENT as i32;
        }
        let (frame_x, frame_y) = if self.zoomed {
            (0., 0.)
        } else {
            let dpi = (self.dpi * 96.).round().max(96.) as u32;
            (
                ((GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                    + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)) as f32
                    / self.dpi)
                    .max(4.),
                ((GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                    + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)) as f32
                    / self.dpi)
                    .max(4.),
            )
        };
        hit_test_logical(logical, l.w, l.h, self.zoomed, frame_x, frame_y)
    }
    fn chrome_alpha(&self) -> f32 {
        if self.focus.is_some() || self.error || self.files.is_empty() {
            1.
        } else {
            self.chrome_fade.value
        }
    }
    fn chrome_interactive(&self) -> bool {
        self.error || self.chrome_mode.interactive()
    }
    fn film_layout(&self, interactive: bool) -> Option<filmstrip::StripLayout> {
        if self.files.len() <= 1 || self.photo.active {
            return None;
        }
        if interactive {
            if !self.film.is_open()
                || !self.chrome_interactive()
                || !self.bottom_chrome_near(self.mouse)
            {
                return None;
            }
        } else if !self.film.is_visual() {
            return None;
        }
        Some(filmstrip::layout(
            self.layout(),
            self.files.len(),
            self.film.scroll(),
        ))
    }
    fn film_contains(&self, p: Point) -> bool {
        self.film_layout(true)
            .is_some_and(|strip| strip.strip.contains(p))
    }
    fn film_cell(&self, p: Point) -> Option<usize> {
        let strip = self.film_layout(true)?;
        filmstrip::cell_at(&strip, p)
    }
    fn follow_film(&mut self, follow: filmstrip::Follow) {
        let l = self.layout();
        self.film.follow(l, &self.files, self.index, follow);
    }
    fn refresh_film(&mut self) {
        let l = self.layout();
        self.film.refresh(l, &self.files);
    }
    /// Controls stay hidden while the pointer is over the image; only the
    /// lower reveal strip, the open filmstrip, the edge arrows and the LIVE
    /// badge bring them back.
    fn info_panel(&self) -> Option<info::Rect> {
        if !self.info.is_visual() || self.files.is_empty() {
            return None;
        }
        Some(self.info.panel_rect(self.layout()))
    }
    fn info_contains(&self, pointer: Point) -> bool {
        self.info_panel()
            .is_some_and(|panel| panel.contains(pointer))
    }
    fn info_close_at(&self, pointer: Point) -> bool {
        self.info_panel()
            .is_some_and(|panel| info::close_rect(panel).contains(pointer))
    }
    fn info_hit(&self, pointer: Point) -> Option<info::PanelHit> {
        let panel = self.info_panel()?;
        info::hit_test(panel, pointer, self.info.has_map())
    }
    fn info_resize_at(&self, pointer: Point) -> bool {
        self.info_hit(pointer) == Some(info::PanelHit::Resize)
    }
    fn reveals_chrome(&self, pointer: Point) -> bool {
        let l = self.layout();
        !self.photo.active
            && !self.info.is_resizing()
            && pointer.0 >= 0.
            && pointer.0 <= l.w
            && pointer.1 >= l.caption_height()
            && pointer.1 <= l.h
    }
    /// Interactive chrome surface (not only its buttons) must swallow clicks
    /// now that the photo also extends underneath the floating toolbar.
    fn over_chrome(&self, pointer: Point) -> bool {
        if self.info_contains(pointer) {
            return true;
        }
        if !self.chrome_interactive() || self.files.is_empty() || self.photo.active {
            return false;
        }
        let l = self.layout();
        if l.fullscreen_exit(pointer)
            .is_some_and(|b| b.contains(pointer))
        {
            return true;
        }
        if self.bottom_chrome_near(pointer) && l.toolbar().contains(pointer) {
            return true;
        }
        if self.live.clip.is_some() && l.live().contains(pointer) {
            return true;
        }
        self.film_layout(true)
            .is_some_and(|strip| strip.strip.contains(pointer))
    }
    fn hover(&self) -> Option<Action> {
        let l = self.layout();
        if self.mouse.1 < l.caption_height() {
            return None;
        }
        if self.files.is_empty() {
            if self.loading {
                return None;
            }
            return l.hit(self.mouse);
        }
        if self.photo.active || self.info.is_resizing() {
            return None;
        }
        if let Some(panel) = self.info_panel().filter(|p| p.contains(self.mouse)) {
            if self.info.is_open() && info::map_rect(panel).contains(self.mouse) {
                return self.info.map_coordinates().map(|_| Action::OpenMap);
            }
            return if self.image_ready() && self.info.file_actions_ready() {
                info::file_action_at(panel, self.mouse)
            } else {
                None
            };
        }
        if !self.chrome_interactive() {
            return l.edge_hit(self.mouse);
        }
        if let Some(strip) = self
            .film_layout(true)
            .filter(|s| s.strip.contains(self.mouse))
        {
            return strip
                .sort_button()
                .contains(self.mouse)
                .then_some(Action::Sort);
        }
        if self.error && l.start().contains(self.mouse) {
            return Some(Action::Open);
        }
        if self.live.clip.is_some() && l.live().contains(self.mouse) {
            return Some(Action::Live);
        }
        let base = Layout { empty: false, ..l };
        let hit = base.hit(self.mouse);
        if self.error {
            hit.filter(|a| {
                matches!(
                    a,
                    Action::Open | Action::Prev | Action::Next | Action::Film | Action::More
                )
            })
        } else {
            hit
        }
    }
    fn title(&self) -> String {
        let file = self
            .files
            .get(self.index)
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dims = if self.shown == Some(self.generation) {
            self.pixels.as_ref().map(|p| (p.w, p.h))
        } else {
            None
        };
        window_title(&file, dims, self.index, self.files.len())
    }
    unsafe fn update_title(&self, hwnd: HWND) {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(self.title()));
    }
    unsafe fn set_chrome_mode(&mut self, hwnd: HWND, mode: ChromeMode) {
        if self.chrome_mode == mode {
            return;
        }
        self.chrome_mode = mode;
        if self.reduce_motion {
            self.chrome_fade.set_now(mode.target());
            let _ = KillTimer(Some(hwnd), FADE);
        } else {
            self.chrome_fade.animate_to(mode.target(), Instant::now());
            if self.chrome_fade.started.is_some() {
                SetTimer(Some(hwnd), FADE, 16, None);
            }
        }
        if mode != ChromeMode::Visible {
            self.clear_tip(hwnd);
            let _ = KillTimer(Some(hwnd), CHROME);
        }
        redraw(hwnd);
    }
    unsafe fn sync_accessibility(&mut self, hwnd: HWND) {
        let colors = unsafe { accessibility::high_contrast_colors() };
        let new_high_contrast = colors.is_some();
        let new_palette = colors.as_ref().map(paint::high_contrast_palette);
        let new_reduce = accessibility::system_reduce_motion();
        let mut changed = self.high_contrast != new_high_contrast
            || self.hc_palette != new_palette
            || self.reduce_motion != new_reduce;
        self.high_contrast = new_high_contrast;
        self.hc_palette = new_palette;
        self.reduce_motion = new_reduce;
        if new_reduce {
            let had_motion = self.zoom_motion.active()
                || self.press_active()
                || self.film.is_animating()
                || self.info.is_animating()
                || self.chrome_fade.started.is_some()
                || self.live_badge_start.is_some();
            self.finish_animations_now();
            if had_motion {
                let _ = KillTimer(Some(hwnd), FADE);
                let _ = KillTimer(Some(hwnd), LIVE_BADGE);
                self.sync_anim_timer(hwnd);
                changed = true;
            }
        }
        if changed {
            redraw(hwnd);
        }
    }
    fn finish_animations_now(&mut self) {
        self.zoom_motion.finish_now(&mut self.view);
        for press in &mut self.press {
            press.settle();
        }
        let film_progress = self.film.progress();
        let info_progress = self.info.progress();
        self.film.settle_reveal();
        self.info.settle_reveal();
        self.chrome_fade.finish_now();
        self.live_badge_elapsed = LIVE_BADGE_MS;
        self.live_badge_start = None;
        if (self.film.progress() - film_progress).abs() > 0.0001
            || (self.info.progress() - info_progress).abs() > 0.0001
        {
            self.recompute_geometry();
        }
    }
    /// Ordered keyboard-focusable buttons in logical window coordinates.
    fn focusables(&self) -> Vec<Button> {
        if self.photo.active || self.info.is_resizing() {
            return Vec::new();
        }
        let l = self.layout();
        if l.empty {
            if self.loading {
                return Vec::new();
            }
            let mut items = vec![l.start()];
            if self.files.is_empty() {
                items.push(l.folder());
            } else if self.error {
                for b in l.toolbar().buttons {
                    if matches!(
                        b.action,
                        Action::Open | Action::Prev | Action::Next | Action::Film | Action::More
                    ) {
                        items.push(b);
                    }
                }
            }
            return items;
        }
        let mut items = Vec::new();
        if self.live.clip.is_some() {
            items.push(l.live());
        }
        if self.info.is_open() {
            if let Some(panel) = self.info_panel() {
                let close = info::close_rect(panel);
                items.push(Button {
                    action: Action::CloseInfo,
                    x: close.center().0,
                    y: close.center().1,
                    width: close.width,
                    height: close.height,
                });
                if self.image_ready() && self.info.file_actions_ready() {
                    items.extend(info::file_buttons(panel));
                }
                if self.info.map_coordinates().is_some() {
                    let map = info::map_rect(panel);
                    items.push(Button {
                        action: Action::OpenMap,
                        x: map.center().0,
                        y: map.center().1,
                        width: map.width,
                        height: map.height,
                    });
                }
            }
        }
        for b in l.toolbar().buttons {
            if !l.multiple && matches!(b.action, Action::Prev | Action::Next | Action::Film) {
                continue;
            }
            if self.error
                && !matches!(
                    b.action,
                    Action::Open | Action::Prev | Action::Next | Action::Film | Action::More
                )
            {
                continue;
            }
            items.push(b);
        }
        items
    }
    fn focused_button(&self) -> Option<Button> {
        let focus = self.focus?;
        self.focusables().into_iter().find(|b| b.action == focus)
    }
    fn cycle_focus(&mut self, step: isize) -> bool {
        let items = self.focusables();
        if items.is_empty() {
            let had = self.focus.take().is_some();
            return had;
        }
        let len = items.len() as isize;
        let current = self
            .focus
            .and_then(|a| items.iter().position(|b| b.action == a));
        let next = match current {
            Some(pos) => (pos as isize + step).rem_euclid(len) as usize,
            None if step >= 0 => 0,
            None => items.len() - 1,
        };
        let next_action = items[next].action;
        let changed = self.focus != Some(next_action) || current.is_none();
        self.focus = Some(next_action);
        changed
    }
    unsafe fn show_chrome(&mut self, hwnd: HWND) {
        self.set_chrome_mode(hwnd, ChromeMode::Visible);
        SetTimer(Some(hwnd), CHROME, HIDE_DELAY, None);
    }
    unsafe fn clear_tip(&mut self, hwnd: HWND) {
        self.tip = HoverTip::default();
        let _ = KillTimer(Some(hwnd), TIP);
    }
    unsafe fn suppress_tip(&mut self, hwnd: HWND) {
        let visible = self.tip.visible();
        self.tip.suppress(self.hover(), self.mouse);
        let _ = KillTimer(Some(hwnd), TIP);
        if visible {
            redraw(hwnd);
        }
    }
    unsafe fn apply_theme(&mut self, hwnd: HWND, theme: Theme) {
        if self.theme != theme {
            self.theme = theme;
            sync_window_corners(hwnd, theme.dark(), self.saved.is_some());
            redraw(hwnd);
        }
    }
    unsafe fn set_theme_preference(&mut self, hwnd: HWND, preference: settings::ThemePreference) {
        let system_dark = settings::system_dark();
        self.system_dark = system_dark;
        if self.theme_pref != preference {
            self.theme_pref = preference;
            settings::save_preference(preference);
        }
        self.apply_theme(hwnd, preference.resolve(system_dark));
    }
    unsafe fn sync_system_theme(&mut self, hwnd: HWND) {
        let system_dark = settings::system_dark();
        if self.system_dark == system_dark {
            return;
        }
        self.system_dark = system_dark;
        if self.theme_pref == settings::ThemePreference::System {
            self.apply_theme(hwnd, self.theme_pref.resolve(system_dark));
        }
    }
    unsafe fn resize(&mut self, hwnd: HWND) {
        self.clear_tip(hwnd);
        let mut r = RECT::default();
        let _ = GetClientRect(hwnd, &mut r);
        self.dpi = GetDpiForWindow(hwnd) as f32 / 96.;
        self.window = Point(r.right as f32, r.bottom as f32);
        self.zoomed = IsZoomed(hwnd).as_bool();
        // A stable windowed dock leaves the photo unobstructed even when
        // controls reappear. Fullscreen stays edge-to-edge; the bottom
        // controls reveal only when the pointer approaches them.
        self.recompute_geometry();
        let l = self.layout();
        let lang = self.lang;
        self.info.sync_layout(l, lang);
        sync_window_corners(hwnd, self.theme.dark(), self.saved.is_some());
    }
}

struct App {
    hwnd: HWND,
    m: Model,
    painter: Option<Painter>,
    photos: Photos,
    library: collection::Library,
    info: info::InfoReader,
    watcher: watch::DirectoryWatcher,
    uia: uia::Shared,
}

unsafe fn redraw(hwnd: HWND) {
    let _ = InvalidateRect(Some(hwnd), None, false);
}

unsafe fn mouse_button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
        .into_iter()
        .any(|button| GetKeyState(button.0 as i32) < 0)
}

/// Logical non-client hit test for a restored window. Caption buttons win
/// over the resize border: the Close button sits in the top-right corner
/// where the top/right border bands would otherwise steal clicks and show a
/// diagonal resize cursor instead of the button.
fn hit_test_logical(
    logical: Point,
    w: f32,
    h: f32,
    zoomed: bool,
    frame_x: f32,
    frame_y: f32,
) -> i32 {
    if let Some(action) = caption::button_at(w, zoomed, logical) {
        return match action {
            CaptionAction::Fullscreen => HTCLIENT,
            CaptionAction::Minimize => HTMINBUTTON,
            CaptionAction::Maximize | CaptionAction::Restore => HTMAXBUTTON,
            CaptionAction::Close => HTCLOSE,
        } as i32;
    }
    if !zoomed {
        let (x, y) = (logical.0, logical.1);
        let left = x >= 0. && x < frame_x;
        let right = x <= w && x > w - frame_x;
        let top = y >= 0. && y < frame_y;
        let bottom = y <= h && y > h - frame_y;
        if top && left {
            return HTTOPLEFT as i32;
        }
        if top && right {
            return HTTOPRIGHT as i32;
        }
        if bottom && left {
            return HTBOTTOMLEFT as i32;
        }
        if bottom && right {
            return HTBOTTOMRIGHT as i32;
        }
        if left {
            return HTLEFT as i32;
        }
        if right {
            return HTRIGHT as i32;
        }
        if top {
            return HTTOP as i32;
        }
        if bottom {
            return HTBOTTOM as i32;
        }
    }
    if logical.1 >= 0. && logical.1 < caption::HEIGHT {
        return HTCAPTION as i32;
    }
    HTCLIENT as i32
}

/// Any genuine pointer movement in the canvas reveals controls and rearms the idle timer.
/// Clicks never toggle visibility; an idle timeout or leaving the viewer hides them.
fn chrome_after_pointer(
    mode: ChromeMode,
    moved_inside: bool,
    interacting: bool,
) -> (ChromeMode, Option<u32>) {
    let next = chrome_after_move(mode, moved_inside);
    if moved_inside || (interacting && next == ChromeMode::Visible) {
        (next, Some(HIDE_DELAY))
    } else {
        (next, None)
    }
}

/// Remember the restored bounds and maximized state. While fullscreen the
/// pre-fullscreen placement is kept in `fullscreen_saved` and wins over the
/// temporary borderless rectangle.
unsafe fn save_window_memory(hwnd: HWND, fullscreen_saved: Option<&WINDOWPLACEMENT>) {
    let (normal, show_cmd, flags) = match fullscreen_saved {
        Some(place) => (place.rcNormalPosition, place.showCmd, place.flags),
        None => {
            let mut place = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as _,
                ..Default::default()
            };
            if GetWindowPlacement(hwnd, &mut place).is_err() {
                return;
            }
            (place.rcNormalPosition, place.showCmd, place.flags)
        }
    };
    let width = normal.right - normal.left;
    let height = normal.bottom - normal.top;
    if width <= 0 || height <= 0 {
        return;
    }
    let minimized =
        show_cmd == SW_SHOWMINIMIZED.0 as u32 || show_cmd == SW_SHOWMINNOACTIVE.0 as u32;
    let maximized = show_cmd == SW_SHOWMAXIMIZED.0 as u32
        || (minimized && flags.contains(WPF_RESTORETOMAXIMIZED));
    settings::save_window(settings::WindowMemory {
        rect: settings::WindowRect {
            left: normal.left,
            top: normal.top,
            width,
            height,
        },
        maximized,
    });
}

unsafe extern "system" fn collect_work_area(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let works = &mut *(data.0 as *mut Vec<settings::WorkArea>);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as _,
        ..Default::default()
    };
    if GetMonitorInfoW(monitor, &mut info).as_bool() {
        let r = info.rcWork;
        works.push(settings::WorkArea {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        });
    }
    true.into()
}

fn work_areas() -> Vec<settings::WorkArea> {
    let mut works = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_work_area),
            LPARAM(&mut works as *mut Vec<settings::WorkArea> as isize),
        );
    }
    works
}

fn window_border_color(dark: bool) -> u32 {
    // COLORREF 0x00bbggrr; neutral gray so the thin DWM frame stays close to
    // the caption surface instead of showing a bright white or black line.
    if dark {
        0x002c2c2c
    } else {
        0x00e2e2e2
    }
}

fn snapped_to_work(rect: RECT, work: RECT) -> bool {
    let tol = 2;
    let fills_height = rect.top <= work.top + tol && rect.bottom >= work.bottom - tol;
    let fills_width = rect.left <= work.left + tol && rect.right >= work.right - tol;
    let touches_left = rect.left <= work.left + tol;
    let touches_right = rect.right >= work.right - tol;
    let touches_top = rect.top <= work.top + tol;
    let touches_bottom = rect.bottom >= work.bottom - tol;
    (fills_height && (touches_left || touches_right))
        || (fills_width && (touches_top || touches_bottom))
        || (fills_height && fills_width)
}

unsafe fn window_is_snapped(hwnd: HWND) -> bool {
    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_err() {
        return false;
    }
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as _,
        ..Default::default()
    };
    if !GetMonitorInfoW(
        MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
        &mut monitor,
    )
    .as_bool()
    {
        return false;
    }
    snapped_to_work(rect, monitor.rcWork)
}

/// Applies DWM native rounded corners, theme border and dark-frame hint.
/// Older Windows versions reject unknown attributes; every call is ignored
/// quietly so the window keeps its square fallback without a hard dependency.
unsafe fn apply_window_corners(hwnd: HWND, dark: bool, square: bool) {
    let dark_mode = BOOL(i32::from(dark));
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        &dark_mode as *const BOOL as *const c_void,
        size_of::<BOOL>() as u32,
    );
    let preference = if square {
        DWMWCP_DONOTROUND
    } else {
        DWMWCP_ROUND
    };
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &preference as *const _ as *const c_void,
        size_of_val(&preference) as u32,
    );
    let border = window_border_color(dark);
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR,
        &border as *const u32 as *const c_void,
        size_of::<u32>() as u32,
    );
}

unsafe fn sync_window_corners(hwnd: HWND, dark: bool, fullscreen: bool) {
    // Maximized, snapped and borderless fullscreen windows stay square so the
    // monitor edge never shows rounded corner gaps; restored windows round.
    let square = fullscreen || IsZoomed(hwnd).as_bool() || window_is_snapped(hwnd);
    apply_window_corners(hwnd, dark, square);
}

unsafe fn post_caption_command(hwnd: HWND, action: CaptionAction) {
    if action == CaptionAction::Fullscreen {
        let _ = PostMessageW(Some(hwnd), TOGGLE, WPARAM(0), LPARAM(0));
        return;
    }
    let command = match action {
        CaptionAction::Fullscreen => unreachable!(),
        CaptionAction::Minimize => SC_MINIMIZE,
        CaptionAction::Maximize => SC_MAXIMIZE,
        CaptionAction::Restore => SC_RESTORE,
        CaptionAction::Close => SC_CLOSE,
    };
    let _ = PostMessageW(
        Some(hwnd),
        WM_SYSCOMMAND,
        WPARAM(command as usize),
        LPARAM(0),
    );
}

impl App {
    unsafe fn sort_files(&mut self, order: collection::Order) {
        if self.m.files.len() < 2 || self.m.requested_order.or(self.m.order) == Some(order) {
            return;
        }
        self.library.set_preferred(order);
        settings::save_order(order);
        self.m.requested_order = Some(order);
        self.library.sort(self.m.files.clone(), order);
        SetTimer(Some(self.hwnd), SORT_SLOW, 1200, None);
    }
    unsafe fn apply_collection(&mut self, change: collection::Change) {
        let _ = KillTimer(Some(self.hwnd), SORT_SLOW);
        self.m.requested_order = None;
        self.m.sort_slow = false;
        match change {
            collection::Change::Open(files, order) => {
                if files.len() < 2 && self.m.slideshow {
                    self.m.slideshow = false;
                    let _ = KillTimer(Some(self.hwnd), SLIDESHOW);
                }
                let from_history = self
                    .m
                    .pending_history_open
                    .take()
                    .is_some_and(|target| files.first() == Some(&target));
                if !from_history && files.first() != self.m.files.get(self.m.index) {
                    self.m.record_history();
                }
                if let Some(dir) = files.first().and_then(|path| path.parent()) {
                    settings::save_last_dir(dir);
                }
                self.m.film.cancel_press();
                self.m.files = files;
                self.m.index = 0;
                self.m.order = order;
                self.load(filmstrip::Follow::Center);
            }
            collection::Change::Reorder(files, order) => {
                if self.m.reorder(files, order) {
                    if !self.m.loading {
                        self.m.update_title(self.hwnd);
                    }
                    self.prefetch_neighbors();
                }
            }
            collection::Change::Refresh(files, order) => {
                self.handle_refresh(files, order);
                return;
            }
            collection::Change::Empty => {
                self.stop_slideshow();
                self.m.file_notice = Some(strings::NO_IMAGES[self.m.lang]);
                SetTimer(Some(self.hwnd), FILE_NOTICE, 2400, None);
            }
        }
        self.sync_watch();
        redraw(self.hwnd);
    }

    unsafe fn stop_slideshow(&mut self) {
        self.m.slideshow = false;
        let _ = KillTimer(Some(self.hwnd), SLIDESHOW);
    }

    fn watched_dir(&self) -> Option<PathBuf> {
        self.m
            .files
            .get(self.m.index)
            .and_then(|path| path.parent())
            .map(|dir| dir.to_path_buf())
            .or_else(|| self.m.watch_dir.clone())
    }

    fn sync_watch(&mut self) {
        if let Some(dir) = self
            .m
            .files
            .get(self.m.index)
            .and_then(|path| path.parent())
            .map(|dir| dir.to_path_buf())
        {
            self.m.watch_dir = Some(dir);
        }
        self.watcher.watch(self.watched_dir());
    }

    unsafe fn refresh_current_directory(&mut self) {
        if self.m.requested_order.is_some() {
            return;
        }
        let Some(dir) = self
            .m
            .files
            .get(self.m.index)
            .and_then(|path| path.parent())
            .map(|dir| dir.to_path_buf())
            .or_else(|| self.m.watch_dir.clone())
        else {
            return;
        };
        self.library.refresh(
            dir,
            self.m.files.get(self.m.index).cloned(),
            self.m.order.unwrap_or_default(),
        );
    }

    unsafe fn handle_refresh(&mut self, files: Vec<PathBuf>, order: collection::Order) {
        if self.m.requested_order.is_some() {
            return;
        }
        self.m.order = Some(order);
        let outcome = self.m.apply_refresh_list(files);
        if self.m.files.len() < 2 && self.m.slideshow {
            self.stop_slideshow();
        }
        match outcome {
            RefreshOutcome::Unchanged | RefreshOutcome::Updated => {
                let modified = self
                    .m
                    .files
                    .get(self.m.index)
                    .and_then(|p| collection::file_stamp(p))
                    .is_some_and(|stamp| Some(stamp) != self.m.active_stamp);
                if outcome == RefreshOutcome::Updated {
                    self.m.refresh_film();
                    if !self.m.loading {
                        self.m.update_title(self.hwnd);
                    }
                    self.prefetch_neighbors();
                }
                if modified && self.m.image_ready() && !self.m.live.active() {
                    self.load(filmstrip::Follow::Ensure);
                } else {
                    redraw(self.hwnd);
                }
            }
            RefreshOutcome::Restored => {
                self.m.index = 0;
                self.load(filmstrip::Follow::Center);
                self.m.refresh_film();
            }
            RefreshOutcome::CurrentMissing => {
                if self.m.files.is_empty() {
                    self.clear_to_empty(strings::DIRECTORY_EMPTY[self.m.lang]);
                } else {
                    self.m.index = self.m.index.min(self.m.files.len() - 1);
                    self.load(filmstrip::Follow::Center);
                    self.m.file_notice = Some(strings::CURRENT_FILE_GONE[self.m.lang]);
                    SetTimer(Some(self.hwnd), FILE_NOTICE, 3200, None);
                    self.m.refresh_film();
                    redraw(self.hwnd);
                }
            }
        }
        self.sync_watch();
    }

    unsafe fn clear_to_empty(&mut self, notice: &'static str) {
        {
            let m = &mut self.m;
            m.generation += 1;
            m.slideshow = false;
            let _ = KillTimer(Some(self.hwnd), SLIDESHOW);
            let _ = KillTimer(Some(self.hwnd), SLOW);
            let _ = KillTimer(Some(self.hwnd), HOLD);
            let _ = KillTimer(Some(self.hwnd), LIVE_BADGE);
            m.live.stop();
            m.live.clear_clip();
            m.gif.stop(self.hwnd);
            m.pixels = None;
            m.shown = None;
            m.active_stamp = None;
            m.staged_info = None;
            m.loading = false;
            m.slow = false;
            m.error = false;
            m.decode_error = None;
            m.preview_only = false;
            m.index = 0;
            m.displayed_caption = None;
            m.file_notice = Some(notice);
            SetTimer(Some(self.hwnd), FILE_NOTICE, 3200, None);
            m.trackpad.reset();
            m.zoom_motion.cancel();
            m.view = View::default();
            m.chrome_mode = ChromeMode::Visible;
            m.show_chrome(self.hwnd);
        }
        if self.m.info.is_open() {
            self.close_info();
        }
        let m = &mut self.m;
        m.resize(self.hwnd);
        m.refresh_film();
        m.update_title(self.hwnd);
        self.sync_watch();
        redraw(self.hwnd);
    }

    unsafe fn delete_current(&mut self) {
        if !self.m.image_ready() {
            return;
        }
        let path = self.m.files[self.m.index].clone();
        match file_actions::recycle(self.hwnd, self.m.lang, &path) {
            file_actions::DeleteOutcome::Cancelled => {}
            file_actions::DeleteOutcome::Failed => {
                self.m.file_notice = Some(strings::DELETE_FAILED[self.m.lang]);
                SetTimer(Some(self.hwnd), FILE_NOTICE, 2600, None);
                redraw(self.hwnd);
            }
            file_actions::DeleteOutcome::Deleted => {
                self.m.history_back.retain(|p| *p != path);
                self.m.history_forward.retain(|p| *p != path);
                let old_index = self.m.index;
                self.m.files.retain(|p| *p != path);
                self.m.film.cancel_press();
                if self.m.files.is_empty() {
                    self.clear_to_empty(strings::DELETE_DONE[self.m.lang]);
                    return;
                }
                self.m.index = old_index.min(self.m.files.len() - 1);
                self.load(filmstrip::Follow::Center);
                self.m.file_notice = Some(strings::DELETE_DONE[self.m.lang]);
                SetTimer(Some(self.hwnd), FILE_NOTICE, 1800, None);
                self.m.refresh_film();
                self.refresh_current_directory();
                redraw(self.hwnd);
            }
        }
    }

    unsafe fn rename_current(&mut self) {
        if !self.m.image_ready() {
            return;
        }
        let old = self.m.files[self.m.index].clone();
        match file_actions::rename_image(self.hwnd, self.m.lang, &old) {
            None | Some(Ok(None)) => {}
            Some(Err(err)) => {
                self.m.file_notice = Some(err.message(self.m.lang));
                SetTimer(Some(self.hwnd), FILE_NOTICE, 2600, None);
                redraw(self.hwnd);
            }
            Some(Ok(Some(target))) => {
                for entry in &mut self.m.files {
                    if *entry == old {
                        *entry = target.clone();
                    }
                }
                for stack in [&mut self.m.history_back, &mut self.m.history_forward] {
                    for entry in stack.iter_mut() {
                        if *entry == old {
                            *entry = target.clone();
                        }
                    }
                }
                self.m.active_stamp = collection::file_stamp(&target);
                if !self.m.loading {
                    self.m.remember_caption();
                }
                self.m.film.cancel_press();
                if self.m.info.is_open() {
                    self.m.info.begin_refresh(self.m.generation, &target);
                    let _ = self.info.send(info::Request {
                        id: self.m.generation,
                        path: target.clone(),
                    });
                }
                self.m.update_title(self.hwnd);
                self.m.refresh_film();
                self.m.file_notice = Some(strings::RENAME_DONE[self.m.lang]);
                SetTimer(Some(self.hwnd), FILE_NOTICE, 2000, None);
                self.refresh_current_directory();
                redraw(self.hwnd);
            }
        }
    }
    unsafe fn load(&mut self, follow: filmstrip::Follow) {
        let m = &mut self.m;
        m.zoom_motion.cancel();
        m.live.clear_clip();
        m.gif.stop(self.hwnd);
        m.hold_armed = false;
        let _ = KillTimer(Some(self.hwnd), HOLD);
        let _ = KillTimer(Some(self.hwnd), LIVE_BADGE);
        m.clear_tip(self.hwnd);
        m.live_badge_elapsed = LIVE_BADGE_MS;
        m.live_badge_start = None;
        let path = m.files[m.index].clone();
        m.generation += 1;
        m.staged_info = None;
        let _ = KillTimer(Some(self.hwnd), INFO_SLOW);
        m.file_notice = None;
        m.loading = true;
        m.error = false;
        m.decode_error = None;
        m.preview_only = false;
        m.recompute_viewport();
        m.slow = false;
        m.photo = PhotoGesture::default();
        m.trackpad.reset();
        if let Some(edge) = m.edge_press.take() {
            m.press_up(edge, Instant::now());
        }
        m.last_clean_photo_click = false;
        m.sync_anim_timer(self.hwnd);
        if m.chrome_mode == ChromeMode::Visible && !m.error {
            SetTimer(Some(self.hwnd), CHROME, HIDE_DELAY, None);
        }
        SetTimer(Some(self.hwnd), SLOW, 1200, None);
        if m.info.is_open() {
            if m.info.has_info() {
                // Keep the previous document until the new one is ready so
                // fast navigation never flashes a loading layout.
                m.info.begin_refresh(m.generation, &path);
            } else {
                m.info.begin_loading(m.generation, &path, None);
                let l = m.layout();
                m.info.sync_layout(l, m.lang);
                m.sync_anim_timer(self.hwnd);
            }
            let _ = self.info.send(info::Request {
                id: m.generation,
                path: path.clone(),
            });
        }
        if !self.photos.send(Request {
            id: m.generation,
            path,
        }) {
            self.display(Err(photos::DecodeError::Corrupt));
        }
        redraw(self.hwnd);
        self.m.follow_film(follow);
        self.sync_watch();
    }

    unsafe fn toggle_info(&mut self) {
        let open = self.m.info.toggle(Instant::now());
        if open {
            if let Some(path) = self.m.files.get(self.m.index).cloned() {
                let dims = if self.m.shown == Some(self.m.generation) {
                    self.m.pixels.as_ref().map(|p| (p.w, p.h))
                } else {
                    None
                };
                self.m.info.begin_loading(self.m.generation, &path, dims);
                if !self.info.send(info::Request {
                    id: self.m.generation,
                    path,
                }) {
                    self.m.info.mark_failed();
                }
                let l = self.m.layout();
                let lang = self.m.lang;
                self.m.info.sync_layout(l, lang);
            }
        } else {
            let _ = KillTimer(Some(self.hwnd), INFO_SLOW);
            self.m.info.set_open(false, Instant::now());
        }
        if self.m.reduce_motion {
            self.m.info.settle_reveal();
            self.m.recompute_geometry();
        }
        self.m.sync_anim_timer(self.hwnd);
        redraw(self.hwnd);
    }

    unsafe fn close_info(&mut self) {
        let _ = KillTimer(Some(self.hwnd), INFO_SLOW);
        self.m.info.set_open(false, Instant::now());
        if self.m.reduce_motion {
            self.m.info.settle_reveal();
            self.m.recompute_geometry();
        }
        self.m.sync_anim_timer(self.hwnd);
        redraw(self.hwnd);
    }

    unsafe fn select_film(&mut self, index: usize) {
        if index >= self.m.files.len() {
            return;
        }
        if index == self.m.index {
            self.m.show_chrome(self.hwnd);
            redraw(self.hwnd);
            return;
        }
        self.m.record_history();
        self.m.index = index;
        self.load(filmstrip::Follow::Ensure);
    }

    unsafe fn go_history(&mut self, delta: isize) {
        let Some(target) = self.m.take_history_step(delta, |path| path.is_file()) else {
            return;
        };
        self.m.suppress_tip(self.hwnd);
        if let Some(index) = self.m.files.iter().position(|path| *path == target) {
            self.m.index = index;
            self.load(filmstrip::Follow::Center);
        } else {
            // Target belongs to another folder: reopen it and let the folder
            // scan reorder around it, without pushing a new history entry.
            self.m.pending_history_open = Some(target.clone());
            self.library.open(vec![target]);
            self.m.show_chrome(self.hwnd);
            redraw(self.hwnd);
        }
    }

    unsafe fn toggle_slideshow(&mut self) {
        let m = &mut self.m;
        let _ = KillTimer(Some(self.hwnd), SLIDESHOW);
        m.file_notice = None;
        let _ = KillTimer(Some(self.hwnd), FILE_NOTICE);
        if m.slideshow {
            m.slideshow = false;
        } else if m.files.len() > 1 {
            m.slideshow = true;
            SetTimer(Some(self.hwnd), SLIDESHOW, SLIDESHOW_INTERVAL_MS, None);
            m.file_notice = Some(strings::SLIDESHOW_HINT[m.lang]);
            SetTimer(Some(self.hwnd), FILE_NOTICE, 2200, None);
        }
        m.show_chrome(self.hwnd);
        redraw(self.hwnd);
    }

    fn prefetch_neighbors(&self) {
        let m = &self.m;
        if m.shown != Some(m.generation) {
            return;
        }
        self.photos
            .prefetch(m.generation, photos::neighbors(&m.files, m.index));
    }

    unsafe fn handle_preview(&mut self, pixels: Arc<photos::Pixels>) {
        let m = &mut self.m;
        if !m.loading || m.error || m.files.get(m.index).is_none() {
            return;
        }
        m.preview_only = true;
        m.decode_error = None;
        m.pixels = Some(pixels);
        m.shown = Some(m.generation);
        m.image_serial += 1;
        m.zoom_motion.cancel();
        m.view = View::default();
        m.resize(self.hwnd);
        if let Some(p) = &m.pixels {
            m.view.size = Point(p.w as f32, p.h as f32);
        }
        redraw(self.hwnd);
    }

    unsafe fn display(
        &mut self,
        pixels: std::result::Result<Arc<photos::Pixels>, photos::DecodeError>,
    ) {
        let m = &mut self.m;
        let _ = KillTimer(Some(self.hwnd), SLOW);
        m.loading = false;
        m.slow = false;
        m.preview_only = false;
        m.decode_error = pixels.as_ref().err().copied();
        m.error = pixels.is_err();
        let pixels = pixels.ok();
        m.shown = pixels.as_ref().map(|_| m.generation);
        m.pixels = pixels;
        m.active_stamp = if m.pixels.is_some() {
            m.files.get(m.index).and_then(|p| collection::file_stamp(p))
        } else {
            None
        };
        m.image_serial += 1;
        if let (Some(path), Some(p)) = (m.files.get(m.index), &m.pixels) {
            m.gif.start(self.hwnd, path, p);
        } else {
            m.gif.stop(self.hwnd);
        }
        m.remember_caption();
        if let Some(reply) = m.staged_info.take() {
            m.receive_info(reply);
        }
        if m.info.refresh_pending() {
            SetTimer(Some(self.hwnd), INFO_SLOW, INFO_REFRESH_DELAY, None);
        }
        m.zoom_motion.cancel();
        m.view = View::default();
        m.resize(self.hwnd);
        m.sync_anim_timer(self.hwnd);
        if let Some(p) = &m.pixels {
            m.view.size = Point(p.w as f32, p.h as f32);
        } else if m.saved.is_some() {
            let _ = PostMessageW(Some(self.hwnd), TOGGLE, WPARAM(0), LPARAM(0));
        }
        m.update_title(self.hwnd);
        if m.error {
            m.chrome_mode = ChromeMode::Visible;
            m.chrome_fade = FadeAlpha::default();
            let _ = KillTimer(Some(self.hwnd), CHROME);
        } else if m.chrome_mode == ChromeMode::Visible {
            SetTimer(Some(self.hwnd), CHROME, HIDE_DELAY, None);
        }
        redraw(self.hwnd);
        self.prefetch_neighbors();
    }

    unsafe fn act(&mut self, action: Action) {
        use Action::*;
        self.m.suppress_tip(self.hwnd);
        self.m.last_clean_photo_click = false;
        if action == CloseInfo {
            self.close_info();
            return;
        }
        if action == OpenMap {
            if self.m.info.is_open() {
                if let Some((lat, lng)) = self.m.info.map_coordinates() {
                    info::open_map(self.hwnd, lat, lng);
                }
            }
            return;
        }
        if matches!(action, CopyName | CopyPath | RevealFile | CopyImage) {
            let m = &mut self.m;
            if m.image_ready() {
                if let (Some(path), Some(pixels)) = (m.files.get(m.index), &m.pixels) {
                    m.file_notice = file_actions::run(self.hwnd, action, path, pixels, m.lang);
                    if m.file_notice.is_some() {
                        SetTimer(Some(self.hwnd), FILE_NOTICE, 1800, None);
                    }
                    redraw(self.hwnd);
                }
            }
            return;
        }
        if action == More {
            let m = &mut self.m;
            let bar = m.layout().toolbar();
            let mut pt = POINT {
                x: ((bar.left + bar.width) * m.dpi) as i32,
                y: ((bar.top - 6.) * m.dpi) as i32,
            };
            let _ = ClientToScreen(self.hwnd, &mut pt);
            m.post_photo_menu(self.hwnd, pt, true);
            return;
        }
        // Paging and toggling the info sidebar should not pop hidden controls
        // into view; keep visible chrome alive quietly.
        if self.m.chrome_mode == ChromeMode::Visible
            || !matches!(action, Prev | Next | Info | Gif | Mute)
        {
            self.m.show_chrome(self.hwnd);
        }
        if action == Theme {
            // T / the toolbar button pins the opposite appearance explicitly,
            // so it also leaves "Follow system" mode.
            let next = settings::ThemePreference::from_theme(self.m.theme.toggled());
            self.m.set_theme_preference(self.hwnd, next);
            redraw(self.hwnd);
            return;
        }
        if action == Action::Film {
            if self.m.files.len() > 1 {
                let now = Instant::now();
                self.m.film.toggle(now);
                if self.m.reduce_motion {
                    self.m.film.settle_reveal();
                }
                self.m.recompute_viewport();
                self.m.follow_film(filmstrip::Follow::Center);
                self.m.sync_anim_timer(self.hwnd);
                redraw(self.hwnd);
            }
            return;
        }
        if action == Action::Info {
            if !self.m.files.is_empty() && !self.m.error {
                self.toggle_info();
            }
            return;
        }
        if matches!(action, Back | Forward) {
            self.go_history(if action == Back { -1 } else { 1 });
            return;
        }
        if action == Slideshow {
            self.toggle_slideshow();
            return;
        }
        if matches!(action, Delete | Rename) {
            if action == Delete {
                self.delete_current();
            } else {
                self.rename_current();
            }
            return;
        }
        let m = &mut self.m;
        if matches!(action, Rotate | Actual | Fit | In | Out) {
            m.zoom_motion.cancel();
        }
        let v = &mut m.view;
        match action {
            Mute if m.live.clip.is_some() => {
                m.live.toggle_mute();
                settings::save_live_muted(m.live.muted);
                let notice = if m.live.muted {
                    strings::LIVE_MUTED
                } else {
                    strings::LIVE_UNMUTED
                };
                m.file_notice = Some(notice[m.lang]);
                SetTimer(Some(self.hwnd), FILE_NOTICE, 1400, None);
            }
            Gif if m.gif.animated => {
                if m.gif.ended {
                    if let (Some(path), Some(p)) = (m.files.get(m.index), &m.pixels) {
                        m.gif.start(self.hwnd, path, p);
                    }
                } else {
                    m.gif.paused = !m.gif.paused;
                    m.advance_gif(self.hwnd);
                }
            }
            Live => {
                if m.live.active() {
                    m.live.stop()
                } else {
                    m.live.start(self.hwnd, false)
                }
            }
            Open | OpenFolder => {
                m.slideshow = false;
                let _ = KillTimer(Some(self.hwnd), SLIDESHOW);
                m.live.stop();
                let _ = PostMessageW(
                    Some(self.hwnd),
                    PICK,
                    WPARAM((action == OpenFolder) as usize),
                    LPARAM(0),
                );
            }
            Sort if m.files.len() > 1 => {
                let _ = PostMessageW(Some(self.hwnd), SORT_MENU, WPARAM(0), LPARAM(0));
            }
            Full if m.pixels.is_some() || m.saved.is_some() => {
                let _ = PostMessageW(Some(self.hwnd), TOGGLE, WPARAM(0), LPARAM(0));
            }
            Prev | Next if m.files.len() > 1 => {
                self.m.record_history();
                let m = &mut self.m;
                let n = m.files.len();
                m.index = (m.index + if action == Next { 1 } else { n - 1 }) % n;
                self.load(filmstrip::Follow::Center);
                if self.m.slideshow {
                    SetTimer(Some(self.hwnd), SLIDESHOW, SLIDESHOW_INTERVAL_MS, None);
                }
            }
            Rotate => v.rotate(),
            Actual => v.zoom(1., v.center()),
            Fit => v.fit(),
            In => v.zoom(v.scale() * 1.25, v.center()),
            Out => v.zoom(v.scale() / 1.25, v.center()),
            _ => {}
        }
        redraw(self.hwnd);
    }
    unsafe fn key(&mut self, key: u16, repeat: bool) -> bool {
        use Action::*;
        if GetKeyState(VK_MENU.0 as i32) < 0 {
            match VIRTUAL_KEY(key) {
                VK_LEFT => {
                    if !repeat {
                        self.go_history(-1);
                    }
                    return true;
                }
                VK_RIGHT => {
                    if !repeat {
                        self.go_history(1);
                    }
                    return true;
                }
                _ => {}
            }
        }
        if GetKeyState(VK_CONTROL.0 as i32) < 0 {
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let command = match VIRTUAL_KEY(key) {
                VK_C if shift => Some(CopyPath),
                VK_C => Some(CopyImage),
                VK_E if shift => Some(RevealFile),
                VK_O if shift => Some(OpenFolder),
                _ => None,
            };
            if let Some(action) = command {
                if !repeat {
                    self.act(action);
                }
                return true;
            }
        }
        if VIRTUAL_KEY(key) == VK_OEM_COMMA && GetKeyState(VK_CONTROL.0 as i32) < 0 {
            if !repeat {
                let _ = PostMessageW(Some(self.hwnd), APP_MENU, WPARAM(0), LPARAM(-1));
            }
            return true;
        }
        let plain_focus_key =
            GetKeyState(VK_MENU.0 as i32) >= 0 && GetKeyState(VK_CONTROL.0 as i32) >= 0;
        if VIRTUAL_KEY(key) == VK_TAB && plain_focus_key {
            if !repeat {
                let step = if GetKeyState(VK_SHIFT.0 as i32) < 0 {
                    -1
                } else {
                    1
                };
                if self.m.cycle_focus(step) {
                    self.m.clear_tip(self.hwnd);
                    self.m.show_chrome(self.hwnd);
                } else {
                    self.m.focus = None;
                    redraw(self.hwnd);
                }
            }
            return true;
        }
        if matches!(VIRTUAL_KEY(key), VK_RETURN | VK_SPACE)
            && plain_focus_key
            && self.m.focused_button().is_some()
        {
            if !repeat {
                if let Some(fb) = self.m.focused_button() {
                    self.act(fb.action);
                }
            }
            return true;
        }
        let action = match VIRTUAL_KEY(key) {
            VK_LEFT | VK_PRIOR => Prev,
            VK_RIGHT | VK_NEXT | VK_SPACE => Next,
            VK_ADD | VK_OEM_PLUS | VK_UP => In,
            VK_SUBTRACT | VK_OEM_MINUS | VK_DOWN => Out,
            VK_0 | VK_NUMPAD0 => Fit,
            VK_1 | VK_NUMPAD1 => Actual,
            VK_R => Rotate,
            VK_T => Theme,
            VK_G => Film,
            VK_S if self.m.files.len() > 1 => Sort,
            VK_I => Info,
            VK_DELETE => Delete,
            VK_F2 => Rename,
            VK_ESCAPE if self.m.slideshow => Slideshow,
            VK_ESCAPE if self.m.info.is_open() => Info,
            VK_F5 => Slideshow,
            VK_L if self.m.live.clip.is_some() => Live,
            VK_P if self.m.gif.animated => Gif,
            VK_M if self.m.live.clip.is_some() => Mute,
            VK_ESCAPE if self.m.live.active() => Live,
            VK_F11 => Full,
            VK_ESCAPE if self.m.saved.is_some() => Full,
            VK_ESCAPE if self.m.focus.is_some() => {
                self.m.focus = None;
                redraw(self.hwnd);
                return true;
            }
            VK_O if GetKeyState(VK_CONTROL.0 as i32) < 0 => Open,
            VK_RETURN if self.m.layout().empty => Open,
            _ => return false,
        };
        if !repeat || matches!(action, Prev | Next | In | Out) {
            self.act(action);
        }
        true
    }

    unsafe fn mouse_move(&mut self, p: Point) {
        let m = &mut self.m;
        let layout = m.layout();
        let before = m.hover();
        let prev = m.mouse;
        let before_exit = layout.fullscreen_exit(prev).is_some();
        let before_bottom = m.bottom_chrome_near(prev);
        let before_film = m.film_cell(prev);
        let before_edge = layout.edge(prev).is_some();
        let before_interactive = m.chrome_interactive();
        let before_info_close = m.info_close_at(prev);
        m.mouse = Point(p.0 / m.dpi, p.1 / m.dpi);
        if m.info.is_resizing() {
            let l = m.layout();
            if m.info.resize_to(m.mouse.0, l, m.lang) {
                m.recompute_geometry();
                redraw(self.hwnd);
            }
            return;
        }
        let after_info_close = m.info_close_at(m.mouse);
        if m.film.is_capturing() {
            let cell = m.film_cell(m.mouse);
            if m.film.drag_press(cell) {
                redraw(self.hwnd);
            }
        }
        let caption_hover = m
            .caption_button(m.mouse)
            .filter(|action| m.caption.pressed.is_some() || *action == CaptionAction::Fullscreen);
        if m.caption.hover != caption_hover {
            m.caption.hover = caption_hover;
            redraw(self.hwnd);
        }
        let local = m.view_point(p);
        let now = Instant::now();
        if let Some(a) = m.pressed {
            if m.hover() != Some(a) {
                // Moving outside the pressed button cancels both its feedback and activation.
                m.pressed = None;
                m.press_up(a, now);
                m.sync_anim_timer(self.hwnd);
            }
        }
        let reveal = m.mouse != prev && m.reveals_chrome(m.mouse);
        let interacting = m.photo.active || m.pressed.is_some() || m.film.is_capturing();
        let (next_mode, timer) = chrome_after_pointer(m.chrome_mode, reveal, interacting);
        if next_mode != m.chrome_mode {
            m.show_chrome(self.hwnd);
        } else if let Some(delay) = timer {
            if !m.error && !m.files.is_empty() {
                SetTimer(Some(self.hwnd), CHROME, delay, None);
            }
        }
        let delta = m.photo.move_to(local);
        if m.photo.moved && m.hold_armed {
            m.hold_armed = false;
            let _ = KillTimer(Some(self.hwnd), HOLD);
        }
        if delta.0 != 0. || delta.1 != 0. {
            m.view.pan.0 += delta.0;
            m.view.pan.1 += delta.1;
            m.view.constrain();
            redraw(self.hwnd);
        }
        let after = m.hover();
        let after_film = m.film_cell(m.mouse);
        let after_edge = layout.edge(m.mouse).is_some();
        let surface_changed = before_exit != layout.fullscreen_exit(m.mouse).is_some()
            || before_bottom != m.bottom_chrome_near(m.mouse)
            || before_edge != after_edge
            || before_interactive != m.chrome_interactive()
            || before_info_close != after_info_close;
        let target = after.filter(|_| !m.files.is_empty());
        let changed = if m.pressed.is_some()
            || m.photo.active
            || m.film.is_capturing()
            || mouse_button_down()
        {
            m.suppress_tip(self.hwnd);
            false
        } else {
            m.tip.observe(target, m.mouse, surface_changed, now)
        };
        if changed {
            let _ = KillTimer(Some(self.hwnd), TIP);
            if m.tip.armed() {
                SetTimer(Some(self.hwnd), TIP, TIP_DELAY_MS, None);
            }
        }
        if changed || before != after || before_film != after_film || surface_changed {
            redraw(self.hwnd);
        }
        let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as _,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd,
            ..Default::default()
        });
    }

    unsafe fn event(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let hwnd = self.hwnd;
        let p = Point(lp.0 as i16 as f32, (lp.0 >> 16) as i16 as f32);
        let m = &mut self.m;
        match msg {
            uia::UIA_INVOKE => {
                if let Some(action) = Action::from_index(wp.0) {
                    self.act(action);
                }
                return Some(LRESULT(0));
            }
            uia::UIA_FOCUS => {
                if uia::is_root_focus_target(wp.0) {
                    uia::focus_window(hwnd);
                    m.focus = None;
                } else if let Some(action) = uia::focus_target_action(wp.0) {
                    if m.focusables().iter().any(|b| b.action == action) {
                        m.focus = Some(action);
                        m.show_chrome(hwnd);
                    }
                }
                redraw(hwnd);
                return Some(LRESULT(0));
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                if self.painter.is_none() {
                    self.painter = Painter::new(hwnd).ok();
                }
                let failed = self
                    .painter
                    .as_mut()
                    .is_none_or(|renderer| renderer.draw(m).is_err());
                let _ = EndPaint(hwnd, &ps);
                uia::update_snapshot(&self.uia, m, hwnd);
                if failed {
                    self.painter = None;
                    if m.live.active() {
                        m.live.stop();
                        m.live.failed = true;
                        SetTimer(Some(hwnd), NOTICE, 3000, None);
                        redraw(hwnd);
                    } else if m.pixels.is_some() {
                        self.display(Err(photos::DecodeError::Corrupt));
                    }
                }
            }
            collection::READY => {
                if let Some(change) = self.library.take() {
                    self.apply_collection(change);
                }
            }
            watch::CHANGED => self.refresh_current_directory(),
            photos::READY => match self.photos.replies.try_recv() {
                Ok(Reply::Live(id, clip, video)) if id == m.generation && m.image_ready() => {
                    m.live.clip = Some(clip);
                    m.info.set_live(id, video);
                    if m.info.is_open() {
                        m.info.sync_layout(m.layout(), m.lang);
                    }
                    if m.reduce_motion {
                        m.live_badge_elapsed = LIVE_BADGE_MS;
                        m.live_badge_start = None;
                    } else {
                        m.live_badge_elapsed = 0.;
                        m.live_badge_start = Some(Instant::now());
                        SetTimer(Some(hwnd), LIVE_BADGE, 16, None);
                    }
                    redraw(hwnd);
                }
                Ok(Reply::Image(id, pixels)) if id == m.generation => self.display(pixels),
                Ok(Reply::Preview(id, pixels)) if id == m.generation => self.handle_preview(pixels),
                _ => {}
            },
            photos::thumbnails::READY => {
                let replies = m.film.drain_replies();
                let mut changed = false;
                for reply in replies {
                    changed |= m.film.on_reply(reply);
                }
                if changed {
                    redraw(hwnd);
                }
            }
            info::READY => {
                let mut changed = false;
                while let Ok(reply) = self.info.replies.try_recv() {
                    if m.receive_info(reply) {
                        changed = true;
                    }
                }
                if changed {
                    let _ = KillTimer(Some(hwnd), INFO_SLOW);
                    let l = m.layout();
                    m.info.sync_layout(l, m.lang);
                    m.sync_anim_timer(hwnd);
                    redraw(hwnd);
                }
            }
            gif::READY => m.advance_gif(hwnd),
            WM_TIMER if wp.0 == gif::TIMER => m.advance_gif(hwnd),
            playback::FRAME => {
                m.live.update();
                if m.live.failed {
                    SetTimer(Some(hwnd), NOTICE, 3000, None);
                }
                redraw(hwnd);
            }
            WM_TIMER => {
                let _ = KillTimer(Some(hwnd), wp.0);
                if wp.0 == TIP {
                    let target = m.hover();
                    let can_show = m.pressed.is_none()
                        && !m.photo.active
                        && !m.film.is_capturing()
                        && !mouse_button_down();
                    if let Some(delay) = m.tip.timer(target, can_show, Instant::now()) {
                        SetTimer(Some(hwnd), TIP, delay, None);
                    }
                } else if wp.0 == SLOW {
                    m.slow = m.loading;
                } else if wp.0 == HOLD
                    && m.hold_armed
                    && m.photo.active
                    && !m.photo.moved
                    && !m.photo.long_press
                    && !m.live.active()
                {
                    m.hold_armed = false;
                    m.photo.begin_long_press();
                    m.live.start(hwnd, true);
                } else if wp.0 == NOTICE {
                    m.live.failed = false;
                } else if wp.0 == FILE_NOTICE {
                    m.file_notice = None;
                } else if wp.0 == SORT_SLOW {
                    m.sort_slow = m.requested_order.is_some();
                } else if wp.0 == CHROME {
                    if m.chrome_mode == ChromeMode::Visible && !m.files.is_empty() && !m.error {
                        // Idle hides even when the pointer rests over the
                        // toolbar or filmstrip; only active interaction keeps
                        // the controls up.
                        let keep = m.photo.active
                            || m.pressed.is_some()
                            || m.film.is_capturing()
                            || m.info.is_resizing();
                        if keep {
                            SetTimer(Some(hwnd), CHROME, 900, None);
                        } else {
                            m.set_chrome_mode(hwnd, ChromeMode::AutoHidden);
                        }
                    }
                } else if wp.0 == FADE {
                    if m.chrome_fade.step(Instant::now()) {
                        SetTimer(Some(hwnd), FADE, 16, None);
                    }
                } else if wp.0 == LIVE_BADGE {
                    if let Some(start) = m.live_badge_start {
                        let elapsed = start.elapsed().as_secs_f32() * 1000.;
                        m.live_badge_elapsed = elapsed.min(LIVE_BADGE_MS);
                        if live_badge_running(elapsed) {
                            SetTimer(Some(hwnd), LIVE_BADGE, 16, None);
                        } else {
                            m.live_badge_elapsed = LIVE_BADGE_MS;
                            m.live_badge_start = None;
                        }
                    }
                } else if wp.0 == ANIM {
                    let now = Instant::now();
                    if m.step_animations(now) {
                        SetTimer(
                            Some(hwnd),
                            ANIM,
                            if m.zoom_motion.active()
                                || m.info.is_animating()
                                || m.film.is_animating()
                            {
                                10
                            } else {
                                16
                            },
                            None,
                        );
                    }
                } else if wp.0 == INFO_SLOW && m.info.promote_pending() {
                    let l = m.layout();
                    m.info.sync_layout(l, m.lang);
                    m.sync_anim_timer(hwnd);
                } else if wp.0 == SLIDESHOW && m.slideshow {
                    let mut advanced = false;
                    if m.files.len() > 1 && m.image_ready() && !m.live.active() {
                        let next = (m.index + 1) % m.files.len();
                        m.index = next;
                        self.load(filmstrip::Follow::Center);
                        advanced = true;
                    }
                    if self.m.slideshow {
                        SetTimer(
                            Some(hwnd),
                            SLIDESHOW,
                            if advanced {
                                SLIDESHOW_INTERVAL_MS
                            } else {
                                1000
                            },
                            None,
                        );
                    }
                }
                redraw(hwnd);
            }
            WM_DROPFILES => self.library.open(photos::dropped(HDROP(wp.0 as _))),
            WM_SIZE => {
                if wp.0 == SIZE_MINIMIZED as usize {
                    m.live.stop();
                    let _ = KillTimer(Some(hwnd), gif::TIMER);
                    let _ = ReleaseCapture();
                    m.caption = caption::CaptionState::default();
                } else {
                    m.caption.hover = None;
                    m.advance_gif(hwnd);
                }
                let was_zoomed = m.zoomed;
                m.resize(hwnd);
                if m.zoomed != was_zoomed {
                    save_window_memory(hwnd, m.saved.as_ref());
                }
                m.sync_anim_timer(hwnd);
                redraw(hwnd);
            }
            WM_EXITSIZEMOVE => {
                save_window_memory(hwnd, m.saved.as_ref());
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if !self.key(wp.0 as u16, lp.0 & (1 << 30) != 0) {
                    return None;
                }
            }
            WM_XBUTTONDOWN => {
                m.suppress_tip(hwnd);
                return Some(LRESULT(1));
            }
            WM_XBUTTONUP => {
                let button = ((wp.0 >> 16) & 0xffff) as u16;
                if button == XBUTTON1 {
                    self.go_history(-1);
                } else if button == XBUTTON2 {
                    self.go_history(1);
                }
                return Some(LRESULT(1));
            }
            WM_GESTURE => {
                let handle = HGESTUREINFO(lp.0 as _);
                let mut gi = GESTUREINFO {
                    cbSize: size_of::<GESTUREINFO>() as u32,
                    ..Default::default()
                };
                if GetGestureInfo(handle, &mut gi).is_err() {
                    return Some(LRESULT(0));
                }
                let _guard = GestureInfoGuard(handle);
                let mut client = POINT {
                    x: gi.ptsLocation.x as i32,
                    y: gi.ptsLocation.y as i32,
                };
                let _ = ScreenToClient(hwnd, &mut client);
                let (pan, zoom) = m.trackpad.handle(
                    gi.dwID,
                    gi.dwFlags,
                    Point(gi.ptsLocation.x as f32, gi.ptsLocation.y as f32),
                    gi.ullArguments,
                );
                if m.image_ready() && !m.live.active() {
                    m.suppress_tip(hwnd);
                    m.last_clean_photo_click = false;
                    if zoom.is_some() || pan != Point(0., 0.) {
                        m.zoom_motion.cancel();
                        m.photo = PhotoGesture::default();
                        m.hold_armed = false;
                        let _ = KillTimer(Some(hwnd), HOLD);
                    }
                    let mut changed = false;
                    if let Some(ratio) = zoom {
                        let anchor = m.view_point(Point(client.x as f32, client.y as f32));
                        m.view.zoom(m.view.scale() * ratio, anchor);
                        changed = true;
                    }
                    if pan != Point(0., 0.) {
                        m.view.pan.0 += pan.0;
                        m.view.pan.1 += pan.1;
                        m.view.constrain();
                        changed = true;
                    }
                    if changed {
                        redraw(hwnd);
                    }
                }
                return Some(LRESULT(0));
            }
            WM_MOUSEWHEEL => {
                let mut anchor = POINT {
                    x: p.0 as i32,
                    y: p.1 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut anchor);
                let steps = (wp.0 >> 16) as i16 as f32 / 120.;
                let logical = Point(anchor.x as f32 / m.dpi, anchor.y as f32 / m.dpi);
                if m.film_contains(logical) {
                    let l = m.layout();
                    let _ = m
                        .film
                        .scroll_by(filmstrip::wheel_scroll(steps), l, m.files.len());
                    if m.chrome_mode == ChromeMode::Visible && !m.error {
                        SetTimer(Some(hwnd), CHROME, HIDE_DELAY, None);
                    }
                    self.m.refresh_film();
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                if m.info_contains(logical) {
                    let max = info::max_scroll(&m.info, m.layout());
                    if m.info.scroll_by(-steps * info::WHEEL_STEP, max) {
                        redraw(hwnd);
                    }
                    return Some(LRESULT(0));
                }
                m.suppress_tip(hwnd);
                m.last_clean_photo_click = false;
                if !m.error && !m.files.is_empty() {
                    m.show_chrome(hwnd);
                }
                let anchor = m.view_point(Point(anchor.x as f32, anchor.y as f32));
                if m.image_ready()
                    && anchor.0 >= 0.
                    && anchor.0 < m.view.viewport.0
                    && anchor.1 >= 0.
                    && anchor.1 < m.view.viewport.1
                {
                    m.zoom_motion
                        .wheel(&mut m.view, steps, anchor, Instant::now());
                    if m.reduce_motion {
                        m.zoom_motion.finish_now(&mut m.view);
                    }
                    m.sync_anim_timer(hwnd);
                }
                redraw(hwnd);
            }
            WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                m.mouse = Point(p.0 / m.dpi, p.1 / m.dpi);
                m.suppress_tip(hwnd);
                return None;
            }
            WM_LBUTTONDBLCLK => {
                if m.info_resize_at(Point(p.0 / m.dpi, p.1 / m.dpi)) {
                    m.info.set_preferred_width(info::PANEL_MAX_WIDTH);
                    settings::save_info_width(m.info.preferred_width());
                    m.info.sync_layout(m.layout(), m.lang);
                    m.recompute_geometry();
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                // Double-click only changes zoom. A single clean click does not toggle controls.
                if m.last_clean_photo_click && m.pixels.is_some() {
                    m.last_clean_photo_click = false;
                    m.suppress_tip(hwnd);
                    let local = m.view_point(p);
                    if m.image_ready() && m.view.on_image(local) {
                        m.zoom_motion
                            .double_click(&mut m.view, local, Instant::now());
                        if m.reduce_motion {
                            m.zoom_motion.finish_now(&mut m.view);
                        }
                        m.sync_anim_timer(hwnd);
                    }
                    redraw(hwnd);
                } else {
                    return self.event(WM_LBUTTONDOWN, wp, lp);
                }
            }
            WM_LBUTTONDOWN => {
                let logical = Point(p.0 / m.dpi, p.1 / m.dpi);
                m.mouse = logical;
                m.focus = None;
                m.suppress_tip(hwnd);
                if m.caption_button(logical) == Some(CaptionAction::Fullscreen) {
                    if m.pixels.is_some() {
                        m.caption.hover = Some(CaptionAction::Fullscreen);
                        m.caption.pressed = Some(CaptionAction::Fullscreen);
                        SetCapture(hwnd);
                        redraw(hwnd);
                    }
                    return Some(LRESULT(0));
                }
                if m.film_contains(logical) && m.hover() != Some(Action::Sort) {
                    m.last_clean_photo_click = false;
                    let cell = m.film_cell(logical);
                    m.film.begin_press(cell);
                    SetCapture(hwnd);
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                m.last_clean_photo_click = false;
                let local = m.view_point(p);
                let hit = m.hover();
                if hit.is_none() {
                    if let Some(panel_hit) = m.info_hit(logical) {
                        match panel_hit {
                            info::PanelHit::Close => {
                                self.close_info();
                                return Some(LRESULT(0));
                            }
                            info::PanelHit::Map => {
                                self.act(Action::OpenMap);
                                return Some(LRESULT(0));
                            }
                            info::PanelHit::Resize => {
                                let l = m.layout();
                                m.info.start_resize(logical.0, l);
                                SetCapture(hwnd);
                                redraw(hwnd);
                                return Some(LRESULT(0));
                            }
                            info::PanelHit::Body => {
                                redraw(hwnd);
                                return Some(LRESULT(0));
                            }
                        }
                    }
                }
                // Broad side hit zones distinguish a clean page click from a real pan.
                let edge = hit.filter(|a| {
                    matches!(a, Action::Prev | Action::Next)
                        && m.layout().edge_hit(logical) == Some(*a)
                });
                if let Some(action) = edge.filter(|_| m.image_ready()) {
                    m.zoom_motion.cancel();
                    m.edge_press = Some(action);
                    m.photo = PhotoGesture::begin(local, DRAG_SLOP * m.dpi);
                    m.press_down(action, Instant::now());
                    m.sync_anim_timer(hwnd);
                    SetCapture(hwnd);
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                m.pressed = hit;
                if let Some(a) = hit {
                    m.press_down(a, Instant::now());
                    m.sync_anim_timer(hwnd);
                    if !m.files.is_empty() && m.chrome_mode == ChromeMode::Visible && !m.error {
                        SetTimer(Some(hwnd), CHROME, HIDE_DELAY, None);
                    }
                } else if m.pixels.is_some()
                    && !m.over_chrome(logical)
                    && local.0 >= 0.
                    && local.0 < m.view.viewport.0
                    && local.1 >= 0.
                    && local.1 < m.view.viewport.1
                {
                    m.zoom_motion.cancel();
                    m.sync_anim_timer(hwnd);
                    m.photo = PhotoGesture::begin(local, DRAG_SLOP * m.dpi);
                    m.hold_armed =
                        !m.live.active() && m.live.clip.is_some() && m.view.on_image(local);
                    if m.hold_armed {
                        SetTimer(Some(hwnd), HOLD, 320, None);
                    }
                }
                SetCapture(hwnd);
                redraw(hwnd);
            }
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                let is_up = msg == WM_LBUTTONUP;
                if m.info.is_resizing() {
                    m.info.finish_resize();
                    settings::save_info_width(m.info.preferred_width());
                    if is_up {
                        let _ = ReleaseCapture();
                    }
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                if msg == WM_CAPTURECHANGED && m.caption.pressed.take().is_some() {
                    m.caption.hover = None;
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                if is_up && m.caption.pressed.is_some() {
                    let logical = Point(p.0 / m.dpi, p.1 / m.dpi);
                    let pressed = m.caption.pressed.take().unwrap();
                    let hover = m.caption_button(logical);
                    m.caption.hover = hover;
                    m.mouse = logical;
                    let _ = ReleaseCapture();
                    if hover == Some(pressed) {
                        post_caption_command(hwnd, pressed);
                    }
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                if m.film.is_capturing() {
                    let pressed = m.film.finish_press();
                    if is_up {
                        m.mouse = Point(p.0 / m.dpi, p.1 / m.dpi);
                        let _ = ReleaseCapture();
                        if let Some(cell) = pressed {
                            if m.film_cell(m.mouse) == Some(cell) {
                                self.select_film(cell);
                                return Some(LRESULT(0));
                            }
                        }
                    }
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                m.hold_armed = false;
                let _ = KillTimer(Some(hwnd), HOLD);
                m.live.release();
                if is_up {
                    m.mouse = Point(p.0 / m.dpi, p.1 / m.dpi);
                }
                let raw_pressed = m.pressed.take();
                if let Some(a) = raw_pressed {
                    m.press_up(a, Instant::now());
                    m.sync_anim_timer(hwnd);
                }
                let action = raw_pressed.filter(|&a| is_up && Some(a) == m.hover());
                let gesture = std::mem::take(&mut m.photo);
                if let Some(edge) = m.edge_press.take() {
                    m.press_up(edge, Instant::now());
                    m.sync_anim_timer(hwnd);
                    if is_up {
                        let _ = ReleaseCapture();
                    }
                    if is_up && gesture.clean_click() && m.layout().edge_hit(m.mouse) == Some(edge)
                    {
                        self.act(edge);
                    }
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                if is_up {
                    let _ = ReleaseCapture();
                } else {
                    m.last_clean_photo_click = false;
                }
                if let Some(a) = action {
                    m.last_clean_photo_click = false;
                    self.act(a);
                } else if is_up && gesture.active {
                    if gesture.clean_click() && m.pixels.is_some() {
                        m.last_clean_photo_click = true;
                    } else {
                        m.last_clean_photo_click = false;
                        if m.chrome_mode == ChromeMode::Visible && !m.error {
                            SetTimer(Some(hwnd), CHROME, HIDE_DELAY, None);
                        }
                    }
                } else if is_up {
                    m.last_clean_photo_click = false;
                }
                redraw(hwnd);
            }
            WM_MOUSEMOVE => self.mouse_move(p),
            WM_MOUSELEAVE => {
                if m.info.is_resizing() {
                    return Some(LRESULT(0));
                }
                m.mouse = Point(-100., -100.);
                m.caption.hover = None;
                if m.film.is_capturing() {
                    m.film.cancel_press();
                }
                if let Some(a) = m.pressed.take() {
                    m.press_up(a, Instant::now());
                }
                m.sync_anim_timer(hwnd);
                m.clear_tip(hwnd);
                if !m.error
                    && !m.files.is_empty()
                    && m.chrome_mode == ChromeMode::Visible
                    && !m.photo.active
                    && m.pressed.is_none()
                    && !m.film.is_capturing()
                {
                    m.set_chrome_mode(hwnd, ChromeMode::AutoHidden);
                }
                redraw(hwnd);
            }
            WM_SETCURSOR if lp.0 as u16 == HTCLIENT as u16 => {
                let cursor = if m.info.is_resizing() {
                    IDC_SIZEWE
                } else if m.hover().is_some()
                    || m.film_cell(m.mouse).is_some()
                    || m.info_close_at(m.mouse)
                {
                    IDC_HAND
                } else if m.info_resize_at(m.mouse) {
                    IDC_SIZEWE
                } else if m.photo.active && m.photo.moved {
                    IDC_SIZEALL
                } else {
                    IDC_ARROW
                };
                SetCursor(LoadCursorW(None, cursor).ok());
                return Some(LRESULT(1));
            }
            WM_NCHITTEST => {
                let mut pt = POINT {
                    x: p.0 as i32,
                    y: p.1 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let physical = Point(pt.x as f32, pt.y as f32);
                return Some(LRESULT(m.hit_test(physical) as isize));
            }
            WM_NCRBUTTONDOWN if wp.0 as u32 == HTCAPTION => {
                m.clear_tip(hwnd);
                redraw(hwnd);
            }
            WM_NCRBUTTONUP if wp.0 as u32 == HTCAPTION => {
                let _ = PostMessageW(Some(hwnd), APP_MENU, WPARAM(0), lp);
            }
            WM_CONTEXTMENU => {
                let mut pt = POINT {
                    x: p.0 as i32,
                    y: p.1 as i32,
                };
                if lp.0 == -1 {
                    if m.files.is_empty() {
                        let _ = PostMessageW(Some(hwnd), APP_MENU, WPARAM(0), lp);
                    } else {
                        let center = m.layout().content_center();
                        let mut pt = POINT {
                            x: (center.0 * m.dpi) as i32,
                            y: (center.1 * m.dpi) as i32,
                        };
                        let _ = ClientToScreen(hwnd, &mut pt);
                        m.post_photo_menu(hwnd, pt, false);
                    }
                } else {
                    let screen = pt;
                    let _ = ScreenToClient(hwnd, &mut pt);
                    let l = m.layout();
                    let logical = Point(pt.x as f32 / m.dpi, pt.y as f32 / m.dpi);
                    if !l.full && pt.y >= 0 && (pt.y as f32 / m.dpi) < caption::HEIGHT {
                        let _ = PostMessageW(Some(hwnd), APP_MENU, WPARAM(0), lp);
                    } else if !m.files.is_empty()
                        && !m.over_chrome(logical)
                        && !m.info.is_resizing()
                        && !m.photo.active
                        && !m.film.is_capturing()
                    {
                        m.post_photo_menu(hwnd, screen, false);
                    } else {
                        return None;
                    }
                }
            }
            WM_NCLBUTTONDOWN => {
                let mut pt = POINT {
                    x: p.0 as i32,
                    y: p.1 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let logical = Point(pt.x as f32 / m.dpi, pt.y as f32 / m.dpi);
                if let Some(action) = m.caption_button(logical) {
                    let expected = match action {
                        CaptionAction::Fullscreen => HTCLIENT,
                        CaptionAction::Minimize => HTMINBUTTON,
                        CaptionAction::Maximize | CaptionAction::Restore => HTMAXBUTTON,
                        CaptionAction::Close => HTCLOSE,
                    };
                    if wp.0 as u32 == expected {
                        m.mouse = logical;
                        m.caption.hover = Some(action);
                        m.caption.pressed = Some(action);
                        m.clear_tip(hwnd);
                        let _ = SetForegroundWindow(hwnd);
                        let _ = SetCapture(hwnd);
                        redraw(hwnd);
                        return Some(LRESULT(0));
                    }
                }
                return None;
            }
            WM_NCLBUTTONUP => {
                if let Some(pressed) = m.caption.pressed.take() {
                    let mut pt = POINT {
                        x: p.0 as i32,
                        y: p.1 as i32,
                    };
                    let _ = ScreenToClient(hwnd, &mut pt);
                    let logical = Point(pt.x as f32 / m.dpi, pt.y as f32 / m.dpi);
                    let hover = m.caption_button(logical);
                    m.caption.hover = hover;
                    m.mouse = logical;
                    let _ = ReleaseCapture();
                    if hover == Some(pressed) {
                        post_caption_command(hwnd, pressed);
                    }
                    redraw(hwnd);
                    return Some(LRESULT(0));
                }
                return None;
            }
            WM_NCMOUSEMOVE => {
                let mut pt = POINT {
                    x: p.0 as i32,
                    y: p.1 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let logical = Point(pt.x as f32 / m.dpi, pt.y as f32 / m.dpi);
                let before_hover = m.hover();
                m.mouse = logical;
                let hover = m.caption_button(logical);
                let changed = m.caption.hover != hover || before_hover != m.hover();
                m.caption.hover = hover;
                if changed {
                    m.clear_tip(hwnd);
                    redraw(hwnd);
                }
                let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                    dwFlags: TME_LEAVE | TME_NONCLIENT,
                    hwndTrack: hwnd,
                    ..Default::default()
                });
                return Some(LRESULT(0));
            }
            WM_NCMOUSELEAVE => {
                if m.caption.hover.take().is_some() {
                    redraw(hwnd);
                }
                return Some(LRESULT(0));
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED => {
                m.sync_system_theme(hwnd);
                m.sync_accessibility(hwnd);
                return None;
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xffff) == 0 {
                    let mut changed = m.caption.hover.take().is_some() || m.tip.visible();
                    m.clear_tip(hwnd);
                    if m.caption.pressed.take().is_some() {
                        let _ = ReleaseCapture();
                    }
                    if m.film.is_capturing() {
                        m.film.finish_press();
                        let _ = ReleaseCapture();
                        changed = true;
                    }
                    if m.info.is_resizing() {
                        m.info.finish_resize();
                        settings::save_info_width(m.info.preferred_width());
                        let _ = ReleaseCapture();
                        changed = true;
                    }
                    if changed {
                        redraw(hwnd);
                    }
                }
                m.sync_system_theme(hwnd);
                return None;
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

unsafe fn fullscreen(hwnd: HWND, cell: &RefCell<App>) {
    let saved = cell.borrow_mut().m.saved.take();
    if let Some(place) = saved {
        SetWindowLongW(hwnd, GWL_STYLE, (WS_VISIBLE | WS_OVERLAPPEDWINDOW).0 as i32);
        let _ = SetWindowPlacement(hwnd, &place);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    } else {
        let mut place = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as _,
            ..Default::default()
        };
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        if GetWindowPlacement(hwnd, &mut place).is_err()
            || !GetMonitorInfoW(
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
            .as_bool()
        {
            return;
        }
        cell.borrow_mut().m.saved = Some(place);
        let r = monitor.rcMonitor;
        SetWindowLongW(hwnd, GWL_STYLE, (WS_VISIBLE | WS_POPUP).0 as i32);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_FRAMECHANGED,
        );
    }
    {
        let mut app = cell.borrow_mut();
        app.m.caption = caption::CaptionState::default();
        app.m.resize(hwnd);
    }
    redraw(hwnd);
}

unsafe fn nc_calc_size(hwnd: HWND, lp: LPARAM) -> LRESULT {
    let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
    if IsZoomed(hwnd).as_bool() {
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        if GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .as_bool()
        {
            params.rgrc[0] = monitor.rcWork;
        }
    }
    LRESULT(0)
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => {
            uia::cleanup_window(hwnd);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<App>;
            if let Some(cell) = ptr.as_ref() {
                if let Ok(app) = cell.try_borrow() {
                    save_window_memory(hwnd, app.m.saved.as_ref());
                }
            }
            PostQuitMessage(0);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        // Creation initially passes a plain RECT. Retain the full client area
        // here too, or the first frame uses a second, invisible system caption.
        WM_NCCALCSIZE if wp.0 == 0 => return LRESULT(0),
        WM_NCCALCSIZE => return nc_calc_size(hwnd, lp),
        WM_NCPAINT | WM_NCUAHDRAWCAPTION | WM_NCUAHDRAWFRAME => return LRESULT(0),
        WM_NCACTIVATE => return LRESULT(1),
        WM_GETMINMAXINFO => {
            let info = &mut *(lp.0 as *mut MINMAXINFO);
            let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.;
            info.ptMinTrackSize = POINT {
                x: (560. * dpi) as i32,
                y: (400. * dpi) as i32,
            };
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let r = *(lp.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            return LRESULT(0);
        }
        _ => {}
    }
    // The app lives in run() until the window is destroyed. Nested system messages
    // use default processing while an event mutably borrows the viewer.
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<App>;
    if let Some(cell) = ptr.as_ref() {
        if msg == WM_GETOBJECT {
            if let Ok(app) = cell.try_borrow_mut() {
                uia::update_snapshot(&app.uia, &app.m, hwnd);
                if let Some(result) = uia::handle_get_object(&app.uia, hwnd, wp, lp) {
                    return result;
                }
            } else if lp.0 as i32 == -25 {
                return LRESULT(0);
            }
        }
        if msg == update::READY || (msg == WM_TIMER && wp.0 == update::TIMER) {
            update::complete(hwnd, cell);
            return LRESULT(0);
        }
        if msg == PICK {
            let (lang, last_dir) = {
                let app = cell.borrow();
                (app.m.lang, settings::load_last_dir())
            };
            if let Ok(paths) = photos::choose(hwnd, lang, last_dir.as_deref(), wp.0 != 0) {
                cell.borrow().library.open(paths);
            }
            return LRESULT(0);
        }
        if msg == SORT_MENU {
            viewer_menu::sort_popup(hwnd, cell);
            return LRESULT(0);
        }
        if msg == TOGGLE {
            fullscreen(hwnd, cell);
            return LRESULT(0);
        }
        if msg == mip::MIP_READY {
            redraw(hwnd);
            return LRESULT(0);
        }
        if msg == WM_COPYDATA {
            if let Some(paths) = single_window::receive(lp) {
                if let Ok(app) = cell.try_borrow() {
                    app.library.open(paths);
                }
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
                redraw(hwnd);
                return LRESULT(1);
            }
            return LRESULT(0);
        }
        if msg == PHOTO_MENU {
            let pt = POINT {
                x: lp.0 as i16 as i32,
                y: (lp.0 >> 16) as i16 as i32,
            };
            viewer_menu::popup(hwnd, cell, pt, wp.0 != 0);
            return LRESULT(0);
        }
        if msg == APP_MENU {
            let (lang, preference, info_available) = {
                let mut app = cell.borrow_mut();
                app.m.clear_tip(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                (
                    app.m.lang,
                    app.m.theme_pref,
                    !app.m.files.is_empty() && !app.m.error,
                )
            };
            let mut pt = POINT {
                x: lp.0 as i16 as i32,
                y: (lp.0 >> 16) as i16 as i32,
            };
            if lp.0 == -1 {
                pt = POINT {
                    x: 12,
                    y: caption::HEIGHT as i32,
                };
                let _ = ClientToScreen(hwnd, &mut pt);
            }
            let open_with = shell_integration::is_open_with_registered();
            match settings::popup(
                hwnd,
                pt,
                lang,
                preference,
                info_available,
                open_with,
                settings::load_single_window(),
            ) {
                Some(settings::Command::Theme(preference)) => {
                    cell.borrow_mut().m.set_theme_preference(hwnd, preference)
                }
                Some(settings::Command::About) => {
                    if settings::about(hwnd, lang) {
                        update::check(hwnd, cell);
                    }
                }
                Some(settings::Command::Update) => update::check(hwnd, cell),
                Some(settings::Command::Info) => cell.borrow_mut().toggle_info(),
                Some(settings::Command::RegisterOpenWith) => {
                    let notice = if open_with {
                        match shell_integration::unregister_open_with() {
                            Ok(()) => strings::OPEN_WITH_REMOVED[lang],
                            Err(_) => strings::OPEN_WITH_FAILED[lang],
                        }
                    } else {
                        match shell_integration::register_open_with() {
                            Ok(()) => strings::OPEN_WITH_REGISTERED[lang],
                            Err(_) => strings::OPEN_WITH_FAILED[lang],
                        }
                    };
                    let mut app = cell.borrow_mut();
                    app.m.file_notice = Some(notice);
                    let _ = SetTimer(Some(hwnd), FILE_NOTICE, 2400, None);
                    redraw(hwnd);
                }
                Some(settings::Command::DefaultApps) => {
                    if let Some(notice) = shell_integration::open_default_app_settings(hwnd, lang) {
                        let mut app = cell.borrow_mut();
                        app.m.file_notice = Some(notice);
                        let _ = SetTimer(Some(hwnd), FILE_NOTICE, 3600, None);
                        redraw(hwnd);
                    }
                }
                Some(settings::Command::SingleWindow) => {
                    let next = !settings::load_single_window();
                    settings::save_single_window(next);
                    let mut app = cell.borrow_mut();
                    app.m.file_notice = Some(strings::SINGLE_WINDOW_HINT[lang]);
                    let _ = SetTimer(Some(hwnd), FILE_NOTICE, 2800, None);
                    redraw(hwnd);
                }
                None => {}
            }
            return LRESULT(0);
        }
        if let Ok(mut app) = cell.try_borrow_mut() {
            if let Some(result) = app.event(msg, wp, lp) {
                return result;
            }
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn run() -> Result<()> {
    let cli_paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    if settings::load_single_window()
        && !cli_paths.is_empty()
        && single_window::forward_to_running(&cli_paths)
    {
        return Ok(());
    }
    let instance = GetModuleHandleW(None)?.into();
    let class = w!("NeoLinks.Viewer");
    let wc = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(procedure),
        hInstance: instance,
        lpszClassName: class,
        hIcon: LoadIconW(Some(instance), PCWSTR(1 as _))?,
        ..Default::default()
    };
    if RegisterClassW(&wc) == 0 {
        return Err(windows::core::Error::from_thread());
    }
    let dpi = GetDpiForSystem() as f32 / 96.;
    let mut work = RECT::default();
    SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some((&mut work as *mut RECT).cast()),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )?;
    let width = ((1000. * dpi) as i32).min((work.right - work.left) * 9 / 10);
    let height = ((760. * dpi) as i32).min((work.bottom - work.top) * 9 / 10);
    let default_rect = settings::WindowRect {
        left: (work.right + work.left - width) / 2,
        top: (work.bottom + work.top - height) / 2,
        width,
        height,
    };
    let monitors = work_areas();
    let saved_window = settings::load_window().filter(|memory| memory.usable_on(&monitors));
    let initial = saved_window
        .map(|memory| memory.rect)
        .unwrap_or(default_rect);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        w!("NeoLinks"),
        WS_OVERLAPPEDWINDOW,
        initial.left,
        initial.top,
        initial.width,
        initial.height,
        None,
        None,
        Some(instance),
        None,
    )?;
    // Only the canvas has no text input. Leave the system picker IME intact.
    let _ = ImmAssociateContext(hwnd, HIMC::default());
    // Enable pinch zoom and two-finger pan via WM_GESTURE while keeping
    // single-finger touch on the mouse-emulated drag / Live long-press path.
    let gesture_configs = [
        GESTURECONFIG {
            dwID: GID_ZOOM,
            dwWant: GC_ZOOM.0,
            dwBlock: 0,
        },
        GESTURECONFIG {
            dwID: GID_PAN,
            dwWant: GC_PAN.0,
            dwBlock: GC_PAN_WITH_SINGLE_FINGER_HORIZONTALLY.0
                | GC_PAN_WITH_SINGLE_FINGER_VERTICALLY.0,
        },
    ];
    let _ = SetGestureConfig(hwnd, 0, &gesture_configs, size_of::<GESTURECONFIG>() as u32);
    let photos = photos::worker(hwnd);
    let info = info::worker(hwnd);
    let system_dark = settings::system_dark();
    let theme_pref = settings::load_preference();
    let mut m = Model {
        lang: usize::from(GetUserDefaultUILanguage() & 0x3ff != 4),
        theme: theme_pref.resolve(system_dark),
        theme_pref,
        system_dark,
        mouse: Point(-100., -100.),
        live_badge_elapsed: LIVE_BADGE_MS,
        film: filmstrip::Filmstrip::new(hwnd),
        ..Default::default()
    };
    m.live.muted = settings::load_live_muted();
    if let Some(width) = settings::load_info_width() {
        m.info.set_preferred_width(width);
    }
    m.resize(hwnd);
    m.sync_accessibility(hwnd);
    let app = RefCell::new(App {
        hwnd,
        m,
        painter: Some(Painter::new(hwnd)?),
        photos,
        library: collection::Library::new(hwnd),
        info,
        watcher: watch::DirectoryWatcher::new(hwnd),
        uia: uia::shared(),
    });
    if let Some(order) = settings::load_order() {
        app.borrow().library.set_preferred(order);
    }
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, &app as *const _ as isize);
    uia::update_snapshot(&app.borrow().uia, &app.borrow().m, hwnd);
    DragAcceptFiles(hwnd, true);
    app.borrow().library.open(cli_paths);
    let _ = ShowWindow(
        hwnd,
        if saved_window.is_some_and(|memory| memory.maximized) {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOW
        },
    );
    app.borrow_mut().m.resize(hwnd);
    update::clean_staging_on_startup();
    update::check_automatically(hwnd, &app);
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    Ok(())
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(w!(
            "WaveJiang.NeoLinks.Windows"
        ));
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok();
        let initialized = init.is_ok();
        if let Err(e) = init.and_then(|_| run()) {
            MessageBoxW(
                None,
                &HSTRING::from(e.to_string()),
                w!("NeoLinks"),
                MB_ICONERROR,
            );
        }
        if initialized {
            CoUninitialize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn history_stacks_branch_like_a_browser() {
        let mut m = Model::default();
        m.files = vec!["a.jpg".into(), "b.jpg".into(), "c.jpg".into()];
        // a -> b -> c navigation pushes a then b onto the back stack.
        m.index = 0;
        m.record_history();
        m.index = 1;
        m.record_history();
        m.index = 2;
        assert_eq!(
            m.history_back,
            vec![PathBuf::from("a.jpg"), PathBuf::from("b.jpg")]
        );
        assert!(m.history_forward.is_empty());

        // Two Back steps land on b then a, pushing visited files forward.
        assert_eq!(
            m.take_history_step(-1, |_| true),
            Some(PathBuf::from("b.jpg"))
        );
        m.index = 1;
        assert_eq!(
            m.take_history_step(-1, |_| true),
            Some(PathBuf::from("a.jpg"))
        );
        m.index = 0;
        assert_eq!(
            m.history_forward,
            vec![PathBuf::from("c.jpg"), PathBuf::from("b.jpg")]
        );

        // Forward from a lands on b; a fresh manual navigation clears forward.
        assert_eq!(
            m.take_history_step(1, |_| true),
            Some(PathBuf::from("b.jpg"))
        );
        m.index = 1;
        m.record_history();
        assert!(m.history_forward.is_empty());
        assert_eq!(
            m.history_back,
            vec![PathBuf::from("a.jpg"), PathBuf::from("b.jpg")]
        );

        // Entries equal to the current file are skipped, as are missing files.
        m.history_back = vec![
            PathBuf::from("missing.jpg"),
            PathBuf::from("a.jpg"),
            PathBuf::from("b.jpg"),
        ];
        m.index = 1;
        assert_eq!(
            m.take_history_step(-1, |p| p != Path::new("missing.jpg")),
            Some(PathBuf::from("a.jpg"))
        );
    }

    #[test]
    fn keyboard_focus_cycles_welcome_toolbar_and_sidebar_targets() {
        let mut m = Model {
            dpi: 1.,
            window: Point(1100., 760.),
            ..Default::default()
        };
        assert_eq!(m.focus, None);
        assert!(m.cycle_focus(1));
        assert_eq!(m.focus, Some(Action::Open));
        assert_eq!(m.focused_button().map(|b| b.action), Some(Action::Open));
        m.cycle_focus(1);
        assert_eq!(m.focus, Some(Action::OpenFolder));
        m.cycle_focus(1);
        assert_eq!(m.focus, Some(Action::Open), "forward wraps");
        m.cycle_focus(-1);
        assert_eq!(m.focus, Some(Action::OpenFolder), "backward wraps");

        m.loading = true;
        assert!(m.focusables().is_empty());
        assert!(m.cycle_focus(1), "clears a stale focus target");
        assert_eq!(m.focus, None);
        assert!(!m.cycle_focus(1));

        m.loading = false;
        m.files = vec!["a.jpg".into(), "b.jpg".into()];
        let expected: Vec<Action> = m
            .layout()
            .toolbar()
            .buttons
            .iter()
            .map(|b| b.action)
            .collect();
        let actual: Vec<Action> = m.focusables().into_iter().map(|b| b.action).collect();
        assert_eq!(actual, expected);

        m.files = vec!["a.jpg".into()];
        let single: Vec<Action> = m.focusables().into_iter().map(|b| b.action).collect();
        assert!(!single.contains(&Action::Prev) && !single.contains(&Action::Film));

        m.error = true;
        let errored: Vec<Action> = m.focusables().into_iter().map(|b| b.action).collect();
        assert_eq!(errored.first(), Some(&Action::Open));
        assert!(!errored.contains(&Action::Theme) && !errored.contains(&Action::Info));

        // Sidebar focus items appear only while the sidebar is open and GPS is valid.
        m.error = false;
        m.focus = Some(Action::CloseInfo);
        assert!(
            m.focused_button().is_none(),
            "hidden sidebar focus never activates"
        );
        m.focus = None;
        m.info.set_open(true, Instant::now());
        m.info.settle_reveal();
        let ids: Vec<Action> = m.focusables().into_iter().map(|b| b.action).collect();
        assert!(ids.contains(&Action::CloseInfo));
        assert!(!ids.contains(&Action::OpenMap));
        assert_eq!(m.info_hit(Point(5., 5.)), None, "off-panel map hit ignored");
    }

    #[test]
    fn reduced_motion_settles_running_transitions_and_disables_press_scale() {
        let mut m = Model {
            dpi: 1.,
            window: Point(1100., 760.),
            files: vec!["a.jpg".into(), "b.jpg".into()],
            ..Default::default()
        };
        m.view.size = Point(800., 600.);
        m.view.viewport = Point(900., 550.);
        let now = Instant::now();
        m.zoom_motion.wheel(&mut m.view, 2., Point(200., 150.), now);
        m.press_down(Action::In, now);
        m.film.set_open(true, now);
        m.info.set_open(true, now);
        m.chrome_fade.animate_to(0., now);
        assert!(m.zoom_motion.active() && m.press_active() && m.film.is_animating());
        assert!(m.info.is_animating() && m.chrome_fade.started.is_some());

        m.reduce_motion = true;
        assert_eq!(m.press_scale(Action::In), 1.);
        assert!(
            !m.step_animations(now),
            "reduced motion requests no animation timer"
        );
        assert!(!m.zoom_motion.active() && !m.press_active());
        assert!(!m.film.is_animating() && m.film.progress() == 1.);
        assert!(!m.info.is_animating() && m.info.progress() == 1.);
        assert_eq!(m.chrome_fade.value, 0.);
        assert_eq!(m.chrome_fade.started, None);
    }

    #[test]
    fn high_contrast_palette_maps_system_colors_and_disables_chrome_fade() {
        let colors = accessibility::HighContrastColors {
            window: 0x000000,
            text: 0xffffff,
            button_face: 0x111111,
            highlight: 0x222222,
            highlight_text: 0xfefefe,
            hotlight: 0xffff00,
            gray_text: 0x888888,
        };
        let pal = paint::high_contrast_palette(&colors);
        assert_eq!(pal.canvas, colors.window);
        assert_eq!(pal.ink, colors.text);
        assert_eq!(pal.accent, colors.hotlight);
        assert_eq!(pal.brand, colors.highlight);
        assert_eq!(pal.on_brand, colors.highlight_text);

        let mut m = Model {
            focus: Some(Action::Open),
            ..Default::default()
        };
        m.chrome_fade.value = 0.2;
        assert_eq!(m.chrome_alpha(), 1., "focused controls stay fully opaque");
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn history_stack_is_capped() {
        let mut m = Model::default();
        for i in 0..(HISTORY_LIMIT + 40) {
            m.files.push(format!("{i}.jpg").into());
            m.index = i;
            m.record_history();
        }
        assert_eq!(m.history_back.len(), HISTORY_LIMIT);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn directory_refresh_preserves_active_photo_and_tracks_removals() {
        let mut m = Model {
            files: vec!["a.jpg".into(), "b.jpg".into(), "c.jpg".into()],
            index: 1,
            ..Default::default()
        };
        assert_eq!(
            m.apply_refresh_list(m.files.clone()),
            RefreshOutcome::Unchanged
        );
        // Insert and reorder around current "b.jpg": position moves, pixels stay.
        assert_eq!(
            m.apply_refresh_list(vec![
                "0.jpg".into(),
                "b.jpg".into(),
                "c.jpg".into(),
                "d.jpg".into()
            ]),
            RefreshOutcome::Updated
        );
        assert_eq!(m.index, 1);
        assert_eq!(m.files.len(), 4);
        // Current file deleted externally: caller picks neighbor.
        assert_eq!(
            m.apply_refresh_list(vec!["0.jpg".into(), "c.jpg".into(), "d.jpg".into()]),
            RefreshOutcome::CurrentMissing
        );
        assert_eq!(m.files.len(), 3);
        // Whole folder becomes empty then a new photo appears.
        assert_eq!(
            m.apply_refresh_list(Vec::new()),
            RefreshOutcome::CurrentMissing
        );
        m.files.clear();
        assert_eq!(
            m.apply_refresh_list(vec!["fresh.jpg".into()]),
            RefreshOutcome::Restored
        );
        assert_eq!(m.index, 0);
        assert_eq!(m.files, vec![PathBuf::from("fresh.jpg")]);
    }

    #[test]
    fn empty_welcome_has_no_promo_hit_area() {
        let mut m = Model::default();
        for dpi in [1., 1.25, 1.5, 2.] {
            m.dpi = dpi;
            m.window = Point(800. * dpi, 600. * dpi);
            m.mouse = Point(400., 564.);
            assert_eq!(m.hover(), None);
        }
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn progressive_preview_is_visible_but_not_treated_as_full_image_ready() {
        let mut m = Model::default();
        m.files = vec![PathBuf::from("big.jpg")];
        m.generation = 7;
        m.loading = true;
        m.pixels = Some(Arc::new(photos::Pixels {
            w: 2048,
            h: 1365,
            data: Vec::new(),
        }));
        m.shown = Some(7);
        m.preview_only = true;
        assert!(!m.image_ready());
        assert_eq!(
            m.error_text(),
            (crate::strings::ERROR[m.lang], crate::strings::RETRY[m.lang])
        );
        m.preview_only = false;
        m.loading = false;
        assert!(m.image_ready());
        m.error = true;
        m.decode_error = Some(photos::DecodeError::MissingCodec);
        assert_eq!(m.error_text().0, crate::strings::ERROR_CODEC[m.lang]);
        m.decode_error = Some(photos::DecodeError::TooLarge);
        assert_eq!(m.error_text().0, crate::strings::ERROR_SIZE[m.lang]);
    }

    #[test]
    fn welcome_folder_and_image_picker_have_independent_hit_areas() {
        let mut m = Model::default();
        for dpi in [1., 1.25, 1.5] {
            m.dpi = dpi;
            m.window = Point(1000. * dpi, 680. * dpi);
            for b in [m.layout().start(), m.layout().folder()] {
                m.mouse = Point(b.x, b.y);
                assert_eq!(m.hover(), Some(b.action));
            }
        }
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn sorting_tracks_current_file_without_resetting_view_or_decode() {
        let mut m = Model::default();
        m.files = vec!["a.jpg".into(), "b.jpg".into(), "c.jpg".into()];
        m.index = 2;
        m.generation = 14;
        m.shown = Some(14);
        m.dpi = 1.;
        m.window = Point(800., 600.);
        m.view.size = Point(4000., 3000.);
        m.view.viewport = m.window;
        m.view.rotate();
        m.view.zoom(1., Point(230., 250.));
        let pan = m.view.pan;
        let scale = m.view.scale();
        let order = collection::Order {
            field: collection::Field::Size,
            descending: true,
        };
        assert!(m.reorder(vec!["c.jpg".into(), "b.jpg".into(), "a.jpg".into()], order));
        assert_eq!(m.index, 0);
        assert_eq!(m.order, Some(order));
        assert_eq!(m.shown, Some(14));
        assert_eq!(m.generation, 14);
        assert_eq!(m.view.pan, pan);
        assert_eq!(m.view.scale(), scale);
        assert!(!m.reorder(vec!["other.jpg".into()], order));
        assert_eq!(m.files.len(), 3);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn paging_holds_visible_text_until_matching_pixels_arrive() {
        let mut m = Model::default();
        m.files = vec!["first.jpg".into(), "second.jpg".into(), "third.jpg".into()];
        m.pixels = Some(Arc::new(photos::Pixels {
            w: 1,
            h: 1,
            data: vec![0; 4],
        }));
        m.shown = Some(0);
        m.remember_caption();
        m.info.set_open(true, Instant::now());
        m.info.begin_loading(0, &m.files[0], None);
        m.loading = true;
        for i in 1..=2 {
            m.index = i;
            m.generation = i as u64;
            m.info.begin_refresh(m.generation, &m.files[i]);
            let doc = Arc::new(info::basic_info(&m.files[i], None));
            assert!(!m.receive_info(info::Reply::Info(m.generation, Some(doc))));
            assert_eq!(m.caption_file(), (Some(&m.files[0]), 0, 3));
            assert_eq!(m.info.info.as_ref().unwrap().name, "first.jpg");
            assert!(!m.info.file_actions_ready());
        }
        assert!(!m.receive_info(info::Reply::Info(1, None)));
        m.loading = false;
        m.shown = Some(2);
        let reply = m.staged_info.take().unwrap();
        assert!(m.receive_info(reply));
        assert_eq!(m.caption_file(), (Some(&m.files[2]), 2, 3));
        assert_eq!(m.info.info.as_ref().unwrap().name, "third.jpg");
        assert!(m.info.file_actions_ready());
    }

    #[test]
    fn menu_messages_do_not_intercept_playback_or_decode_replies() {
        for msg in [
            playback::FRAME,
            photos::READY,
            photos::thumbnails::READY,
            info::READY,
            mip::MIP_READY,
            watch::CHANGED,
            PICK,
            TOGGLE,
        ] {
            assert_ne!(msg, APP_MENU);
            assert_ne!(msg, PHOTO_MENU);
        }
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn snapped_layouts_request_square_dwm_corners() {
        let work = rect(0, 0, 1920, 1040);
        assert!(snapped_to_work(rect(0, 0, 960, 1040), work));
        assert!(snapped_to_work(rect(960, 0, 1920, 1040), work));
        assert!(snapped_to_work(rect(0, 0, 1920, 1040), work));
        assert!(snapped_to_work(rect(0, 0, 640, 1040), work));
        assert!(!snapped_to_work(rect(120, 90, 1120, 810), work));
        assert!(!snapped_to_work(rect(200, 150, 900, 700), work));
    }

    #[test]
    fn chrome_visibility_depends_on_motion_and_idle_not_clicks() {
        assert_eq!(
            chrome_after_pointer(ChromeMode::AutoHidden, false, false),
            (ChromeMode::AutoHidden, None)
        );
        assert_eq!(
            chrome_after_pointer(ChromeMode::AutoHidden, true, false),
            (ChromeMode::Visible, Some(HIDE_DELAY))
        );
        assert_eq!(
            chrome_after_pointer(ChromeMode::Visible, true, false),
            (ChromeMode::Visible, Some(HIDE_DELAY))
        );
        assert_eq!(
            chrome_after_pointer(ChromeMode::Visible, false, false),
            (ChromeMode::Visible, None)
        );
        assert_eq!(
            chrome_after_pointer(ChromeMode::Visible, false, true),
            (ChromeMode::Visible, Some(HIDE_DELAY))
        );
        assert_eq!(HIDE_DELAY, 3000);
    }

    #[test]
    fn caption_buttons_win_over_top_right_resize_band() {
        let (w, h) = (800., 600.);
        let (frame_x, frame_y) = (8., 8.);
        let hit = |x: f32, y: f32, zoomed: bool| {
            hit_test_logical(Point(x, y), w, h, zoomed, frame_x, frame_y)
        };
        // Close button, including the pixels on the very top/right edges.
        assert_eq!(hit(w - 1., 0., false), HTCLOSE as i32);
        assert_eq!(hit(w - 16., 1., false), HTCLOSE as i32);
        assert_eq!(hit(w - 2., frame_y - 1., false), HTCLOSE as i32);
        // Maximize and minimize buttons also span the top border band.
        assert_eq!(hit(w - 37., 16., false), HTMAXBUTTON as i32);
        assert_eq!(hit(w - 37., 0., false), HTMAXBUTTON as i32);
        assert_eq!(hit(w - 73., 0., false), HTMINBUTTON as i32);
        // Just left of the buttons, the titlebar and top border still work.
        assert_eq!(hit(w - 110., 3., false), HTCLIENT as i32);
        assert_eq!(hit(w - 110., 16., false), HTCLIENT as i32);
        assert_eq!(hit(w - 146., 3., false), HTTOP as i32);
        assert_eq!(hit(w - 146., 16., false), HTCAPTION as i32);
        // Below the buttons the right edge still resizes.
        assert_eq!(hit(w - 3., caption::HEIGHT + 8., false), HTRIGHT as i32);
        assert_eq!(hit(2., 2., false), HTTOPLEFT as i32);
        // Maximized: no resize band, buttons still hit close/restore.
        assert_eq!(hit(w - 1., 0., true), HTCLOSE as i32);
        assert_eq!(hit(w - 37., 0., true), HTMAXBUTTON as i32);
        assert_eq!(hit(w - 110., 16., true), HTCLIENT as i32);
        assert_eq!(hit(w - 146., 16., true), HTCAPTION as i32);
        assert_eq!(hit(2., 2., true), HTCAPTION as i32);
        assert_eq!(hit(200., 200., false), HTCLIENT as i32);
    }

    #[test]
    fn dwm_border_stays_subtle_and_neutral_in_both_themes() {
        let light = window_border_color(false);
        let dark = window_border_color(true);
        for c in [light, dark] {
            let r = c & 0xff;
            let g = (c >> 8) & 0xff;
            let b = (c >> 16) & 0xff;
            assert_eq!((r, g, b), (g, g, g), "border should stay neutral");
        }
        assert!((light & 0xff) >= 0xd0);
        assert!((dark & 0xff) <= 0x40);
    }
}
