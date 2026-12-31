use super::*;

/// Leaving fullscreen on a decode error is only a manual-browsing convenience.
/// During a slideshow a bad frame is skipped on the timer; the window must stay
/// fullscreen so the following good frame is not reduced to a windowed one.
fn decode_error_exits_fullscreen(saved: bool, slideshow: bool) -> bool {
    saved && !slideshow
}

/// Escape priority: an active slideshow stops first, keeping fullscreen; the
/// next Escape then exits fullscreen. Info, Live and keyboard focus follow.
fn escape_action(m: &Model) -> Option<Action> {
    if m.slideshow {
        Some(Action::Slideshow)
    } else if m.info.is_open() {
        Some(Action::Info)
    } else if m.live.active() {
        Some(Action::Live)
    } else if m.saved.is_some() {
        Some(Action::Full)
    } else {
        None
    }
}

impl App {
    pub(crate) unsafe fn sort_files(&mut self, order: collection::Order) {
        if self.m.files.len() < 2 || self.m.requested_order.or(self.m.order) == Some(order) {
            return;
        }
        self.library.set_preferred(order);
        settings::save_order(order);
        self.m.requested_order = Some(order);
        self.library.sort(self.m.files.clone(), order);
        SetTimer(Some(self.hwnd), SORT_SLOW, 1200, None);
    }
    pub(crate) unsafe fn apply_collection(&mut self, change: collection::Change) {
        let sorted_request = self.m.requested_order.is_some();
        let _ = KillTimer(Some(self.hwnd), SORT_SLOW);
        self.m.requested_order = None;
        self.m.sort_slow = false;
        match change {
            collection::Change::Open(files, order, scope) => {
                if files.len() < 2 && self.m.slideshow {
                    self.stop_slideshow();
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
                self.m.selection = (scope == collection::Scope::Selection).then(|| files.clone());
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
                // A directory event may have arrived while the slow sort was
                // running and was intentionally ignored. Revalidate after the
                // sort so deletions/additions are not left stale.
                if sorted_request {
                    self.refresh_current_directory();
                }
            }
            collection::Change::Refresh(files, order, scope) => {
                self.handle_refresh(files, order, scope);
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

    pub(crate) unsafe fn stop_slideshow(&mut self) {
        self.m.slideshow = false;
        self.m.slideshow_started = None;
        self.m.slideshow_failures = 0;
        let _ = KillTimer(Some(self.hwnd), SLIDESHOW);
    }

    pub(crate) fn watched_dirs(&self) -> Vec<PathBuf> {
        if let Some(selected) = &self.m.selection {
            let mut dirs = Vec::new();
            for path in selected {
                if let Some(dir) = path.parent() {
                    if !dirs.iter().any(|known| known == dir) {
                        dirs.push(dir.to_path_buf());
                    }
                }
            }
            if dirs.is_empty() {
                if let Some(dir) = &self.m.watch_dir {
                    dirs.push(dir.clone());
                }
            }
            return dirs;
        }
        self.m
            .files
            .get(self.m.index)
            .and_then(|path| path.parent())
            .map(|dir| dir.to_path_buf())
            .or_else(|| self.m.watch_dir.clone())
            .into_iter()
            .collect()
    }

    pub(crate) fn sync_watch(&mut self) {
        if let Some(dir) = self
            .m
            .files
            .get(self.m.index)
            .and_then(|path| path.parent())
            .map(|dir| dir.to_path_buf())
        {
            self.m.watch_dir = Some(dir);
        }
        let dirs = self.watched_dirs();
        self.watcher.watch(&dirs);
    }

    pub(crate) unsafe fn refresh_current_directory(&mut self) {
        if self.m.requested_order.is_some() {
            return;
        }
        if let Some(selected) = self.m.selection.clone() {
            self.library.refresh_selection(selected);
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

    pub(crate) unsafe fn handle_refresh(
        &mut self,
        files: Vec<PathBuf>,
        order: Option<collection::Order>,
        scope: collection::Scope,
    ) {
        if self.m.requested_order.is_some() {
            return;
        }
        if scope == collection::Scope::Folder {
            self.m.order = order;
        }
        let outcome = if scope == collection::Scope::Selection {
            self.m.apply_selection_refresh(files)
        } else {
            self.m.apply_refresh_list(files)
        };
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

    pub(crate) unsafe fn clear_to_empty(&mut self, notice: &'static str) {
        {
            let m = &mut self.m;
            m.generation += 1;
            m.slideshow = false;
            m.slideshow_started = None;
            m.slideshow_failures = 0;
            m.skipped_notice = None;
            m.focus = None;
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

    pub(crate) unsafe fn delete_current(&mut self) {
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
                if let Some(selected) = &mut self.m.selection {
                    selected.retain(|p| *p != path);
                }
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

    pub(crate) unsafe fn rename_current(&mut self) {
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
                if let Some(selected) = &mut self.m.selection {
                    for entry in selected.iter_mut() {
                        if *entry == old {
                            *entry = target.clone();
                        }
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
    pub(crate) unsafe fn load(&mut self, follow: filmstrip::Follow) {
        let m = &mut self.m;
        if m.error {
            // Retry/Next from the manual error page must not leave focus on a
            // control that only exists while the error card is visible.
            m.focus = None;
        }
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
        if m.slideshow {
            m.slideshow_started = None;
            m.slideshow_generation = m.generation;
        }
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

    pub(crate) unsafe fn toggle_info(&mut self) {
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

    pub(crate) unsafe fn close_info(&mut self) {
        let _ = KillTimer(Some(self.hwnd), INFO_SLOW);
        self.m.info.set_open(false, Instant::now());
        if self.m.reduce_motion {
            self.m.info.settle_reveal();
            self.m.recompute_geometry();
        }
        self.m.sync_anim_timer(self.hwnd);
        redraw(self.hwnd);
    }

    pub(crate) unsafe fn select_film(&mut self, index: usize) {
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

    pub(crate) unsafe fn go_history(&mut self, delta: isize) {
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

    pub(crate) unsafe fn toggle_slideshow(&mut self) {
        let m = &mut self.m;
        let _ = KillTimer(Some(self.hwnd), SLIDESHOW);
        m.file_notice = None;
        let _ = KillTimer(Some(self.hwnd), FILE_NOTICE);
        m.skipped_notice = None;
        if m.slideshow {
            m.slideshow = false;
            m.slideshow_started = None;
            m.slideshow_failures = 0;
        } else if m.files.len() > 1 {
            m.slideshow = true;
            m.slideshow_started = m.image_ready().then(Instant::now);
            m.slideshow_generation = m.generation;
            m.slideshow_failures = 0;
            let delay = if m.error {
                SLIDESHOW_FAILURE_DELAY_MS
            } else {
                SLIDESHOW_INTERVAL_MS
            };
            SetTimer(Some(self.hwnd), SLIDESHOW, delay, None);
            m.file_notice = Some(strings::SLIDESHOW_HINT[m.lang]);
            SetTimer(Some(self.hwnd), FILE_NOTICE, 2200, None);
        }
        m.show_chrome(self.hwnd);
        redraw(self.hwnd);
    }

    pub(crate) fn prefetch_neighbors(&self) {
        let m = &self.m;
        if m.shown != Some(m.generation) {
            return;
        }
        self.photos
            .prefetch(m.generation, photos::neighbors(&m.files, m.index));
    }

    pub(crate) unsafe fn handle_preview(&mut self, pixels: Arc<photos::Pixels>) {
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

    pub(crate) unsafe fn display(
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
        } else if decode_error_exits_fullscreen(m.saved.is_some(), m.slideshow) {
            let _ = PostMessageW(Some(self.hwnd), TOGGLE, WPARAM(0), LPARAM(0));
        }
        m.update_title(self.hwnd);
        if m.slideshow {
            if m.error {
                m.slideshow_started = None;
                SetTimer(Some(self.hwnd), SLIDESHOW, SLIDESHOW_FAILURE_DELAY_MS, None);
            } else if m.image_ready() {
                // Dwell starts only when the full image is actually ready, so
                // slow decodes and live clips are never mistaken for failures.
                m.slideshow_started = Some(Instant::now());
                m.slideshow_generation = m.generation;
                m.slideshow_failures = 0;
                SetTimer(Some(self.hwnd), SLIDESHOW, SLIDESHOW_INTERVAL_MS, None);
            }
        }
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

    pub(crate) unsafe fn act(&mut self, action: Action) {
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
        if action == Retry {
            if !self.m.files.is_empty() {
                self.m.skipped_notice = None;
                self.load(filmstrip::Follow::Ensure);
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
    pub(crate) unsafe fn key(&mut self, key: u16, repeat: bool) -> bool {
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
                }
                // Chrome may already be visible, in which case show_chrome
                // returns early. Paint and accessibility state must still
                // follow the new focus before the next input or timer.
                uia::update_snapshot(&self.uia, &self.m, self.hwnd);
                redraw(self.hwnd);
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
        let key = VIRTUAL_KEY(key);
        if key == VK_ESCAPE {
            if let Some(action) = escape_action(&self.m) {
                if !repeat {
                    self.act(action);
                }
                return true;
            }
            if self.m.focus.is_some() {
                if !repeat {
                    self.m.focus = None;
                    uia::update_snapshot(&self.uia, &self.m, self.hwnd);
                    redraw(self.hwnd);
                }
                return true;
            }
            return false;
        }
        let action = match key {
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
            VK_F5 => Slideshow,
            VK_L if self.m.live.clip.is_some() => Live,
            VK_P if self.m.gif.animated => Gif,
            VK_M if self.m.live.clip.is_some() => Mute,
            VK_F11 => Full,
            VK_O if GetKeyState(VK_CONTROL.0 as i32) < 0 => Open,
            VK_RETURN if self.m.layout().empty => {
                if self.m.error {
                    Retry
                } else {
                    Open
                }
            }
            _ => return false,
        };
        if !repeat || matches!(action, Prev | Next | In | Out) {
            self.act(action);
        }
        true
    }

    pub(crate) unsafe fn mouse_move(&mut self, p: Point) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slideshow_decode_error_keeps_fullscreen_while_manual_error_exits() {
        assert!(!decode_error_exits_fullscreen(true, true));
        assert!(decode_error_exits_fullscreen(true, false));
        assert!(!decode_error_exits_fullscreen(false, false));
        assert!(!decode_error_exits_fullscreen(false, true));
    }

    #[test]
    fn first_escape_stops_slideshow_second_exits_fullscreen() {
        let mut m = Model {
            saved: Some(WINDOWPLACEMENT::default()),
            slideshow: true,
            ..Default::default()
        };
        assert_eq!(escape_action(&m), Some(Action::Slideshow));
        // stop_slideshow clears only the slideshow flag, leaving saved set.
        m.slideshow = false;
        assert_eq!(escape_action(&m), Some(Action::Full));
        m.saved = None;
        assert_eq!(escape_action(&m), None);
    }
}
