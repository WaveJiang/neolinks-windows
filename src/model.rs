use super::*;

#[derive(Clone, Copy, Debug)]
pub(crate) struct FadeAlpha {
    pub(crate) value: f32,
    pub(crate) from: f32,
    pub(crate) to: f32,
    pub(crate) started: Option<Instant>,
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
    pub(crate) fn set_now(&mut self, target: f32) {
        self.value = target;
        self.from = target;
        self.to = target;
        self.started = None;
    }
    pub(crate) fn finish_now(&mut self) {
        let target = self.to;
        self.set_now(target);
    }
    pub(crate) fn animate_to(&mut self, target: f32, now: Instant) {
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
    pub(crate) fn step(&mut self, now: Instant) -> bool {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefreshOutcome {
    Unchanged,
    Updated,
    Restored,
    CurrentMissing,
}

#[derive(Default)]
pub(crate) struct Model {
    pub(crate) lang: usize,
    pub(crate) window: Point,
    pub(crate) dpi: f32,
    pub(crate) view_margin: f32,
    pub(crate) view_left: f32,
    pub(crate) content_left: f32,
    pub(crate) view: View,
    pub(crate) zoom_motion: ZoomMotion,
    pub(crate) theme: Theme,
    pub(crate) theme_pref: settings::ThemePreference,
    pub(crate) system_dark: bool,
    pub(crate) high_contrast: bool,
    pub(crate) hc_palette: Option<paint::Palette>,
    pub(crate) reduce_motion: bool,
    pub(crate) focus: Option<ControlId>,
    pub(crate) files: Vec<PathBuf>,
    /// Ordered explicit multi-selection. `None` means ordinary folder browsing
    /// (single file or whole folder); `Some(vec![])` is an explicitly selected
    /// collection whose members have all disappeared and must not self-refill.
    pub(crate) selection: Option<Vec<PathBuf>>,
    pub(crate) history_back: Vec<PathBuf>,
    pub(crate) history_forward: Vec<PathBuf>,
    pub(crate) pending_history_open: Option<PathBuf>,
    pub(crate) slideshow: bool,
    pub(crate) slideshow_started: Option<Instant>,
    pub(crate) slideshow_generation: u64,
    pub(crate) slideshow_failures: usize,
    pub(crate) skipped_notice: Option<String>,
    pub(crate) trackpad: TrackpadGesture,
    pub(crate) order: Option<collection::Order>,
    pub(crate) requested_order: Option<collection::Order>,
    pub(crate) sort_slow: bool,
    pub(crate) index: usize,
    pub(crate) generation: u64,
    pub(crate) shown: Option<u64>,
    pub(crate) displayed_caption: Option<(PathBuf, usize, usize)>,
    pub(crate) staged_info: Option<info::Reply>,
    pub(crate) pixels: Option<Arc<photos::Pixels>>,
    pub(crate) active_stamp: Option<(u64, u64)>,
    pub(crate) watch_dir: Option<PathBuf>,
    pub(crate) image_serial: u64,
    pub(crate) gif: gif::Player,
    pub(crate) live: playback::Player,
    pub(crate) live_badge_elapsed: f32,
    pub(crate) live_badge_start: Option<Instant>,
    pub(crate) error: bool,
    pub(crate) decode_error: Option<photos::DecodeError>,
    pub(crate) preview_only: bool,
    pub(crate) loading: bool,
    pub(crate) slow: bool,
    pub(crate) file_notice: Option<&'static str>,
    pub(crate) updates: update::Updater,
    pub(crate) mouse: Point,
    pub(crate) photo: PhotoGesture,
    pub(crate) edge_press: Option<Action>,
    pub(crate) hold_armed: bool,
    pub(crate) pressed: Option<Action>,
    pub(crate) press: [PressFeedback; Action::COUNT],
    pub(crate) tip: HoverTip,
    pub(crate) chrome_mode: ChromeMode,
    pub(crate) chrome_fade: FadeAlpha,
    pub(crate) last_clean_photo_click: bool,
    pub(crate) saved: Option<WINDOWPLACEMENT>,
    pub(crate) zoomed: bool,
    pub(crate) caption: caption::CaptionState,
    pub(crate) film: filmstrip::Filmstrip,
    pub(crate) info: info::InfoState,
}

impl Model {
    pub(crate) unsafe fn advance_gif(&mut self, hwnd: HWND) {
        if let Some(pixels) = self.gif.tick(hwnd) {
            self.pixels = Some(pixels);
            self.image_serial += 1;
            redraw(hwnd);
        }
    }
    pub(crate) fn apply_refresh_list(&mut self, files: Vec<PathBuf>) -> RefreshOutcome {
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

    /// Directory changes may only prune/retain an explicit multi-selection.
    /// They never pull in unselected siblings or resurrect an emptied range.
    pub(crate) fn apply_selection_refresh(&mut self, files: Vec<PathBuf>) -> RefreshOutcome {
        if files == self.files {
            self.selection = Some(files);
            return RefreshOutcome::Unchanged;
        }
        let previous_index = self.index;
        let active = self.files.get(self.index).cloned();
        self.selection = Some(files.clone());
        if files.is_empty() {
            self.files.clear();
            self.index = 0;
            self.film.cancel_press();
            return RefreshOutcome::CurrentMissing;
        }
        if let Some(active) = active {
            let found = files.iter().position(|p| *p == active).or_else(|| {
                files.iter().position(|p| {
                    p.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&active.as_os_str().to_string_lossy())
                })
            });
            if let Some(index) = found {
                self.files = files;
                self.index = index;
                self.film.cancel_press();
                self.follow_film(filmstrip::Follow::Center);
                if !self.loading {
                    self.remember_caption();
                }
                return RefreshOutcome::Updated;
            }
        }
        self.files = files;
        self.index = previous_index.min(self.files.len() - 1);
        self.film.cancel_press();
        RefreshOutcome::CurrentMissing
    }

    pub(crate) fn reorder(&mut self, files: Vec<PathBuf>, order: collection::Order) -> bool {
        let Some(active) = self.files.get(self.index) else {
            return false;
        };
        let Some(index) = files.iter().position(|path| path == active) else {
            return false;
        };
        if self.selection.is_some() {
            self.selection = Some(files.clone());
        }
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
    pub(crate) fn record_history(&mut self) {
        let Some(current) = self.files.get(self.index).cloned() else {
            return;
        };
        push_history(&mut self.history_back, current);
        self.history_forward.clear();
    }
    pub(crate) fn take_history_step(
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
    pub(crate) fn remember_caption(&mut self) {
        self.displayed_caption = self
            .files
            .get(self.index)
            .map(|path| (path.clone(), self.index, self.files.len()));
    }
    pub(crate) fn caption_file(&self) -> (Option<&PathBuf>, usize, usize) {
        if self.loading {
            if let Some((path, index, total)) = &self.displayed_caption {
                return (Some(path), *index, *total);
            }
        }
        (self.files.get(self.index), self.index, self.files.len())
    }
    pub(crate) fn receive_info(&mut self, reply: info::Reply) -> bool {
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
    pub(crate) fn image_ready(&self) -> bool {
        !self.preview_only
            && !self.error
            && self.shown == Some(self.generation)
            && self.pixels.is_some()
    }
    pub(crate) fn error_text(&self) -> (&'static str, &'static str) {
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
    pub(crate) unsafe fn post_photo_menu(&mut self, hwnd: HWND, point: POINT, above: bool) {
        self.clear_tip(hwnd);
        let lp = LPARAM(((point.y as u16 as usize) << 16 | point.x as u16 as usize) as isize);
        let _ = PostMessageW(Some(hwnd), PHOTO_MENU, WPARAM(above as usize), lp);
        redraw(hwnd);
    }
    pub(crate) fn press_scale(&self, action: Action) -> f32 {
        if self.reduce_motion {
            1.
        } else {
            self.press[action.index()].value()
        }
    }
    pub(crate) fn press_active(&self) -> bool {
        self.press.iter().any(|p| p.active())
    }
    pub(crate) fn animations_active(&self) -> bool {
        self.zoom_motion.active()
            || self.press_active()
            || self.film.is_animating()
            || self.info.is_animating()
            || self.info.loading
    }
    pub(crate) unsafe fn sync_anim_timer(&self, hwnd: HWND) {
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
    pub(crate) fn press_down(&mut self, action: Action, now: Instant) {
        if !self.reduce_motion {
            self.press[action.index()].down(now);
        }
    }
    pub(crate) fn press_up(&mut self, action: Action, now: Instant) {
        if self.reduce_motion {
            self.press[action.index()].settle();
        } else {
            self.press[action.index()].release(now);
        }
    }
    pub(crate) fn step_animations(&mut self, now: Instant) -> bool {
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
    pub(crate) fn layout(&self) -> Layout {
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
    pub(crate) fn view_offset(&self) -> f32 {
        if self.saved.is_some() {
            0.
        } else {
            caption::HEIGHT * self.dpi
        }
    }
    pub(crate) fn view_point(&self, p: Point) -> Point {
        Point(
            p.0 - self.view_left,
            p.1 - self.view_offset() - self.view_margin,
        )
    }
    /// Recompute the image viewport and content-aware control placement when
    /// the window or the docked sidebar width/inset changes.
    pub(crate) fn recompute_geometry(&mut self) {
        self.recompute_viewport();
        self.refresh_film();
    }
    pub(crate) fn recompute_viewport(&mut self) {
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
    pub(crate) fn photo_bottom(&self) -> f32 {
        self.layout().photo_bottom(self.film.progress()) * self.dpi
    }
    pub(crate) fn bottom_chrome_near(&self, p: Point) -> bool {
        self.layout().bottom_chrome_near(p, self.film.is_visual())
    }
    pub(crate) fn caption_button(&self, logical: Point) -> Option<CaptionAction> {
        let l = self.layout();
        if l.full {
            None
        } else {
            caption::button_at(l.w, self.zoomed, logical)
        }
    }
    pub(crate) unsafe fn hit_test(&self, physical: Point) -> i32 {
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
    pub(crate) fn chrome_alpha(&self) -> f32 {
        if self.focus.is_some() || self.error || self.files.is_empty() {
            1.
        } else {
            self.chrome_fade.value
        }
    }
    pub(crate) fn chrome_interactive(&self) -> bool {
        self.error || self.chrome_mode.interactive()
    }
    pub(crate) fn film_layout(&self, interactive: bool) -> Option<filmstrip::StripLayout> {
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
    pub(crate) fn film_contains(&self, p: Point) -> bool {
        self.film_layout(true)
            .is_some_and(|strip| strip.strip.contains(p))
    }
    pub(crate) fn film_cell(&self, p: Point) -> Option<usize> {
        let strip = self.film_layout(true)?;
        filmstrip::cell_at(&strip, p)
    }
    pub(crate) fn follow_film(&mut self, follow: filmstrip::Follow) {
        let l = self.layout();
        self.film.follow(l, &self.files, self.index, follow);
    }
    pub(crate) fn refresh_film(&mut self) {
        let l = self.layout();
        self.film.refresh(l, &self.files);
    }
    /// Controls stay hidden while the pointer is over the image; only the
    /// lower reveal strip, the open filmstrip, the edge arrows and the LIVE
    /// badge bring them back.
    pub(crate) fn info_panel(&self) -> Option<info::Rect> {
        if !self.info.is_visual() || self.files.is_empty() {
            return None;
        }
        Some(self.info.panel_rect(self.layout()))
    }
    pub(crate) fn info_contains(&self, pointer: Point) -> bool {
        self.info_panel()
            .is_some_and(|panel| panel.contains(pointer))
    }
    pub(crate) fn info_close_at(&self, pointer: Point) -> bool {
        self.info_panel()
            .is_some_and(|panel| info::close_rect(panel).contains(pointer))
    }
    pub(crate) fn info_hit(&self, pointer: Point) -> Option<info::PanelHit> {
        let panel = self.info_panel()?;
        info::hit_test(panel, pointer, self.info.has_map())
    }
    pub(crate) fn info_resize_at(&self, pointer: Point) -> bool {
        self.info_hit(pointer) == Some(info::PanelHit::Resize)
    }
    pub(crate) fn reveals_chrome(&self, pointer: Point) -> bool {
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
    pub(crate) fn over_chrome(&self, pointer: Point) -> bool {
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
    pub(crate) fn hover(&self) -> Option<Action> {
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
        if self.error && l.retry().contains(self.mouse) {
            return Some(Action::Retry);
        }
        if self.error && l.multiple && l.error_next().contains(self.mouse) {
            return Some(Action::Next);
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
    pub(crate) fn title(&self) -> String {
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
    pub(crate) unsafe fn update_title(&self, hwnd: HWND) {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(self.title()));
    }
    pub(crate) unsafe fn set_chrome_mode(&mut self, hwnd: HWND, mode: ChromeMode) {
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
    pub(crate) unsafe fn sync_accessibility(&mut self, hwnd: HWND) {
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
    pub(crate) fn finish_animations_now(&mut self) {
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
    /// Every returned button has a unique `ControlId` (checked by tests).
    pub(crate) fn focusables(&self) -> Vec<Button> {
        if self.photo.active || self.info.is_resizing() {
            return Vec::new();
        }
        let l = self.layout();
        if l.empty {
            if self.loading {
                return Vec::new();
            }
            if self.files.is_empty() {
                return vec![l.start(), l.folder()];
            }
            if self.error {
                let mut items = vec![l.retry()];
                if l.multiple {
                    items.push(l.error_next());
                }
                for b in l.toolbar().buttons {
                    if !l.multiple && matches!(b.action, Action::Prev | Action::Next | Action::Film)
                    {
                        continue;
                    }
                    if matches!(
                        b.action,
                        Action::Open | Action::Prev | Action::Next | Action::Film | Action::More
                    ) {
                        items.push(b);
                    }
                }
                return items;
            }
            return Vec::new();
        }
        let mut items = Vec::new();
        if self.live.clip.is_some() {
            items.push(l.live());
        }
        if self.info.is_open() {
            if let Some(panel) = self.info_panel() {
                let close = info::close_rect(panel);
                items.push(Button {
                    id: Action::CloseInfo.into(),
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
                        id: Action::OpenMap.into(),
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
    pub(crate) fn focused_button(&self) -> Option<Button> {
        let focus = self.focus?;
        self.focusables().into_iter().find(|b| b.id == focus)
    }
    pub(crate) fn cycle_focus(&mut self, step: isize) -> bool {
        let items = self.focusables();
        if items.is_empty() {
            let had = self.focus.take().is_some();
            return had;
        }
        let len = items.len() as isize;
        let current = self
            .focus
            .and_then(|id| items.iter().position(|b| b.id == id));
        let next = match current {
            Some(pos) => (pos as isize + step).rem_euclid(len) as usize,
            None if step >= 0 => 0,
            None => items.len() - 1,
        };
        let next_id = items[next].id;
        let changed = self.focus != Some(next_id) || current.is_none();
        self.focus = Some(next_id);
        changed
    }
    pub(crate) unsafe fn show_chrome(&mut self, hwnd: HWND) {
        self.set_chrome_mode(hwnd, ChromeMode::Visible);
        SetTimer(Some(hwnd), CHROME, HIDE_DELAY, None);
    }
    pub(crate) unsafe fn clear_tip(&mut self, hwnd: HWND) {
        self.tip = HoverTip::default();
        let _ = KillTimer(Some(hwnd), TIP);
    }
    pub(crate) unsafe fn suppress_tip(&mut self, hwnd: HWND) {
        let visible = self.tip.visible();
        self.tip.suppress(self.hover(), self.mouse);
        let _ = KillTimer(Some(hwnd), TIP);
        if visible {
            redraw(hwnd);
        }
    }
    pub(crate) unsafe fn apply_theme(&mut self, hwnd: HWND, theme: Theme) {
        if self.theme != theme {
            self.theme = theme;
            sync_window_corners(hwnd, theme.dark(), self.saved.is_some());
            redraw(hwnd);
        }
    }
    pub(crate) unsafe fn set_theme_preference(
        &mut self,
        hwnd: HWND,
        preference: settings::ThemePreference,
    ) {
        let system_dark = settings::system_dark();
        self.system_dark = system_dark;
        if self.theme_pref != preference {
            self.theme_pref = preference;
            settings::save_preference(preference);
        }
        self.apply_theme(hwnd, preference.resolve(system_dark));
    }
    pub(crate) unsafe fn sync_system_theme(&mut self, hwnd: HWND) {
        let system_dark = settings::system_dark();
        if self.system_dark == system_dark {
            return;
        }
        self.system_dark = system_dark;
        if self.theme_pref == settings::ThemePreference::System {
            self.apply_theme(hwnd, self.theme_pref.resolve(system_dark));
        }
    }
    pub(crate) unsafe fn resize(&mut self, hwnd: HWND) {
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
