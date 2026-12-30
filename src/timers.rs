use super::*;

pub(crate) const TIP: usize = 1;
pub(crate) const SLOW: usize = 2;
pub(crate) const HOLD: usize = 3;
pub(crate) const NOTICE: usize = 4;
pub(crate) const CHROME: usize = 5;
pub(crate) const FADE: usize = 6;
pub(crate) const LIVE_BADGE: usize = 7;
pub(crate) const ANIM: usize = 9;
pub(crate) const INFO_SLOW: usize = 10;
pub(crate) const FILE_NOTICE: usize = 11;
pub(crate) const SORT_SLOW: usize = 12;
pub(crate) const SLIDESHOW: usize = 15;
pub(crate) const SLIDESHOW_INTERVAL_MS: u32 = 4000;
pub(crate) const INFO_REFRESH_DELAY: u32 = 1200;
pub(crate) const HIDE_DELAY: u32 = 3000;

impl App {
    pub(crate) unsafe fn on_timer(&mut self, id: usize) {
        let hwnd = self.hwnd;
        let m = &mut self.m;
        let _ = KillTimer(Some(hwnd), id);
        if id == TIP {
            let target = m.hover();
            let can_show = m.pressed.is_none()
                && !m.photo.active
                && !m.film.is_capturing()
                && !mouse_button_down();
            if let Some(delay) = m.tip.timer(target, can_show, Instant::now()) {
                SetTimer(Some(hwnd), TIP, delay, None);
            }
        } else if id == SLOW {
            m.slow = m.loading;
        } else if id == HOLD
            && m.hold_armed
            && m.photo.active
            && !m.photo.moved
            && !m.photo.long_press
            && !m.live.active()
        {
            m.hold_armed = false;
            m.photo.begin_long_press();
            m.live.start(hwnd, true);
        } else if id == NOTICE {
            m.live.failed = false;
        } else if id == FILE_NOTICE {
            m.file_notice = None;
        } else if id == SORT_SLOW {
            m.sort_slow = m.requested_order.is_some();
        } else if id == CHROME {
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
        } else if id == FADE {
            if m.chrome_fade.step(Instant::now()) {
                SetTimer(Some(hwnd), FADE, 16, None);
            }
        } else if id == LIVE_BADGE {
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
        } else if id == ANIM {
            let now = Instant::now();
            if m.step_animations(now) {
                SetTimer(
                    Some(hwnd),
                    ANIM,
                    if m.zoom_motion.active() || m.info.is_animating() || m.film.is_animating() {
                        10
                    } else {
                        16
                    },
                    None,
                );
            }
        } else if id == INFO_SLOW && m.info.promote_pending() {
            let l = m.layout();
            m.info.sync_layout(l, m.lang);
            m.sync_anim_timer(hwnd);
        } else if id == SLIDESHOW && m.slideshow {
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
}
