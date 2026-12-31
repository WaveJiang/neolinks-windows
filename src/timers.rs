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
pub(crate) const SLIDESHOW_FAILURE_DELAY_MS: u32 = 600;
pub(crate) const SLIDESHOW_POLL_MS: u32 = 250;
pub(crate) const INFO_REFRESH_DELAY: u32 = 1200;
pub(crate) const HIDE_DELAY: u32 = 3000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SlideshowStep {
    Stop,
    AllFailed { failures: usize },
    Skip { failures: usize, next: usize },
    Wait,
    StartDwell,
    Advance { next: usize },
    Reschedule { delay_ms: u32 },
}

/// Pure timer decision for the slideshow state machine, kept separate from
/// Win32 timer side effects so the failure/slow/live rules are unit-testable.
#[allow(clippy::too_many_arguments)]
pub(crate) fn slideshow_step(
    len: usize,
    index: usize,
    error: bool,
    failures: usize,
    busy: bool,
    ready: bool,
    elapsed: Option<std::time::Duration>,
    interval_ms: u32,
) -> SlideshowStep {
    if len <= 1 {
        return SlideshowStep::Stop;
    }
    if error {
        let failures = failures + 1;
        return if failures >= len {
            SlideshowStep::AllFailed { failures }
        } else {
            SlideshowStep::Skip {
                failures,
                next: (index + 1) % len,
            }
        };
    }
    if busy || !ready {
        return SlideshowStep::Wait;
    }
    let Some(elapsed) = elapsed else {
        return SlideshowStep::StartDwell;
    };
    let interval = std::time::Duration::from_millis(interval_ms as u64);
    if elapsed >= interval {
        SlideshowStep::Advance {
            next: (index + 1) % len,
        }
    } else {
        let remaining = (interval - elapsed).as_millis().max(1) as u32;
        SlideshowStep::Reschedule {
            delay_ms: remaining.max(16),
        }
    }
}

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
            m.skipped_notice = None;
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
            let len = m.files.len();
            let now = Instant::now();
            let same_generation = m.slideshow_generation == m.generation;
            let elapsed = if same_generation {
                m.slideshow_started
                    .map(|started| now.saturating_duration_since(started))
            } else {
                None
            };
            let step = slideshow_step(
                len,
                m.index,
                m.error,
                m.slideshow_failures,
                m.live.active() || m.loading,
                m.image_ready(),
                elapsed,
                SLIDESHOW_INTERVAL_MS,
            );
            match step {
                SlideshowStep::Stop => self.stop_slideshow(),
                SlideshowStep::AllFailed { failures } => {
                    // Every candidate in one full pass failed: stop on the
                    // current error card instead of cycling forever.
                    m.slideshow = false;
                    m.slideshow_started = None;
                    m.slideshow_failures = failures;
                    m.skipped_notice = None;
                    m.file_notice = Some(strings::SLIDESHOW_ALL_FAILED[m.lang]);
                    SetTimer(Some(hwnd), FILE_NOTICE, 3200, None);
                }
                SlideshowStep::Skip { failures, next } => {
                    let name = m
                        .files
                        .get(m.index)
                        .and_then(|path| path.file_name())
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    m.slideshow_failures = failures;
                    m.skipped_notice =
                        Some(format!("{} {}", strings::SLIDESHOW_SKIPPED[m.lang], name));
                    SetTimer(Some(hwnd), FILE_NOTICE, 1600, None);
                    m.index = next;
                    m.slideshow_started = None;
                    self.load(filmstrip::Follow::Center);
                    if self.m.slideshow {
                        self.m.slideshow_generation = self.m.generation;
                    }
                }
                SlideshowStep::Wait => {
                    // Slow normal decodes, preview frames and a playing Live clip
                    // are not failures. Wait, then restart a full dwell if needed.
                    m.slideshow_started = None;
                    SetTimer(Some(hwnd), SLIDESHOW, SLIDESHOW_POLL_MS, None);
                }
                SlideshowStep::StartDwell => {
                    m.slideshow_generation = m.generation;
                    m.slideshow_started = Some(now);
                    SetTimer(Some(hwnd), SLIDESHOW, SLIDESHOW_INTERVAL_MS, None);
                }
                SlideshowStep::Advance { next } => {
                    m.index = next;
                    m.slideshow_failures = 0;
                    m.slideshow_started = None;
                    self.load(filmstrip::Follow::Center);
                    if self.m.slideshow {
                        self.m.slideshow_generation = self.m.generation;
                    }
                }
                SlideshowStep::Reschedule { delay_ms } => {
                    SetTimer(Some(hwnd), SLIDESHOW, delay_ms.max(16), None);
                }
            }
        }
        redraw(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn slideshow_skips_bad_image_then_advances_after_full_dwell() {
        // Current image B is the corrupt one: count the failure and move to C.
        assert_eq!(
            slideshow_step(4, 1, true, 0, false, false, None, SLIDESHOW_INTERVAL_MS),
            SlideshowStep::Skip {
                failures: 1,
                next: 2
            }
        );
        // Newly loaded C gets its own full dwell, never inheriting A's elapsed time.
        assert_eq!(
            slideshow_step(4, 2, false, 0, false, true, None, SLIDESHOW_INTERVAL_MS),
            SlideshowStep::StartDwell
        );
        assert_eq!(
            slideshow_step(
                4,
                2,
                false,
                0,
                false,
                true,
                Some(Duration::from_millis(3000)),
                SLIDESHOW_INTERVAL_MS
            ),
            SlideshowStep::Reschedule { delay_ms: 1000 }
        );
        assert_eq!(
            slideshow_step(
                4,
                2,
                false,
                0,
                false,
                true,
                Some(Duration::from_millis(4000)),
                SLIDESHOW_INTERVAL_MS
            ),
            SlideshowStep::Advance { next: 3 }
        );
    }

    #[test]
    fn slideshow_all_bad_stops_after_one_pass() {
        for failures in 0..3 {
            let step = slideshow_step(
                4,
                failures,
                true,
                failures,
                false,
                false,
                None,
                SLIDESHOW_INTERVAL_MS,
            );
            assert!(matches!(step, SlideshowStep::Skip { .. }));
        }
        assert_eq!(
            slideshow_step(4, 3, true, 3, false, false, None, SLIDESHOW_INTERVAL_MS),
            SlideshowStep::AllFailed { failures: 4 }
        );
        assert_eq!(
            slideshow_step(1, 0, true, 99, false, false, None, SLIDESHOW_INTERVAL_MS),
            SlideshowStep::Stop
        );
    }

    #[test]
    fn slideshow_does_not_treat_slow_or_live_as_failure() {
        // Loading/slow normal decode, preview frame or a playing Live clip waits.
        assert_eq!(
            slideshow_step(4, 1, false, 0, true, false, None, SLIDESHOW_INTERVAL_MS),
            SlideshowStep::Wait
        );
        assert_eq!(
            slideshow_step(
                4,
                1,
                false,
                0,
                true,
                true,
                Some(Duration::from_secs(10)),
                SLIDESHOW_INTERVAL_MS
            ),
            SlideshowStep::Wait
        );
        assert_eq!(
            slideshow_step(
                4,
                1,
                false,
                0,
                false,
                false,
                Some(Duration::from_secs(10)),
                SLIDESHOW_INTERVAL_MS
            ),
            SlideshowStep::Wait
        );
    }
}
