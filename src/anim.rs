//! Shared interaction curves for content-level press feedback.
use std::time::Instant;

pub const PRESS_TWEEN_MS: f32 = 90.;
pub const PRESS_TARGET_SCALE: f32 = crate::view::PRESSED_ICON_SCALE;
pub const PRESS_SPRING_DAMPING: f32 = 0.45;
pub const PRESS_SPRING_STIFFNESS: f32 = 1200.;

const SPRING_SETTLE_EPS: f32 = 0.0008;
const SPRING_MAX_SECS: f32 = 0.8;

/// Standard cubic Bezier easing for FastOutSlowIn.
pub fn fast_out_slow_in(progress: f32) -> f32 {
    let x = progress.clamp(0., 1.);
    if x <= 0. {
        return 0.;
    }
    if x >= 1. {
        return 1.;
    }
    cubic_bezier_y(x, 0.4, 0.0, 0.2, 1.0)
}

fn bezier_axis(t: f32, p1: f32, p2: f32) -> f32 {
    let inv = 1. - t;
    3. * inv * inv * t * p1 + 3. * inv * t * t * p2 + t * t * t
}

fn bezier_slope(t: f32, p1: f32, p2: f32) -> f32 {
    let inv = 1. - t;
    3. * inv * inv * p1 + 6. * inv * t * (p2 - p1) + 3. * t * t * (1. - p2)
}

fn cubic_bezier_y(x: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let mut t = x;
    for _ in 0..8 {
        let error = bezier_axis(t, x1, x2) - x;
        if error.abs() < 1e-5 {
            break;
        }
        let slope = bezier_slope(t, x1, x2);
        if slope.abs() < 1e-6 {
            break;
        }
        t = (t - error / slope).clamp(0., 1.);
    }
    if (bezier_axis(t, x1, x2) - x).abs() > 1e-4 {
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..22 {
            t = (lo + hi) / 2.;
            if bezier_axis(t, x1, x2) < x {
                lo = t;
            } else {
                hi = t;
            }
        }
    }
    bezier_axis(t, y1, y2)
}

/// Under-damped spring return from `from` to 1 with zero initial velocity.
pub fn spring_return(from: f32, elapsed_secs: f32) -> f32 {
    let t = elapsed_secs.max(0.);
    let z = PRESS_SPRING_DAMPING;
    let w0 = PRESS_SPRING_STIFFNESS.sqrt();
    let wd = w0 * (1. - z * z).sqrt();
    let decay = (-z * w0 * t).exp();
    let oscillation = (wd * t).cos() + (z * w0 / wd) * (wd * t).sin();
    1. + (from - 1.) * decay * oscillation
}

pub fn spring_envelope(from: f32, elapsed_secs: f32) -> f32 {
    let z = PRESS_SPRING_DAMPING;
    let w0 = PRESS_SPRING_STIFFNESS.sqrt();
    let t = elapsed_secs.max(0.);
    (from - 1.).abs() * (-z * w0 * t).exp() * (1. + z / (1. - z * z).sqrt())
}

#[derive(Clone, Copy, Debug)]
enum PressPhase {
    Rest,
    Down { from: f32, start: Instant },
    Up { from: f32, start: Instant },
}

/// Per-action icon scale. The layout, hit target and outer frame never move.
#[derive(Clone, Copy, Debug)]
pub struct PressFeedback {
    value: f32,
    phase: PressPhase,
}

impl Default for PressFeedback {
    fn default() -> Self {
        Self {
            value: 1.,
            phase: PressPhase::Rest,
        }
    }
}

impl PressFeedback {
    pub fn settle(&mut self) {
        self.value = 1.;
        self.phase = PressPhase::Rest;
    }

    pub fn value(&self) -> f32 {
        self.value
    }
    pub fn active(&self) -> bool {
        !matches!(self.phase, PressPhase::Rest)
    }

    /// Press down: 90 ms FastOutSlowIn toward 0.84 from the currently visible scale.
    pub fn down(&mut self, now: Instant) {
        let _ = self.step(now);
        if matches!(self.phase, PressPhase::Down { .. }) {
            return;
        }
        if (self.value - PRESS_TARGET_SCALE).abs() < 1e-5 {
            return;
        }
        self.phase = PressPhase::Down {
            from: self.value,
            start: now,
        };
    }

    /// Release or cancel: spring back from the currently visible scale with
    /// damping 0.45 and stiffness 1200.
    pub fn release(&mut self, now: Instant) {
        let _ = self.step(now);
        if matches!(self.phase, PressPhase::Up { .. }) {
            return;
        }
        if (self.value - 1.).abs() < 1e-5 {
            self.value = 1.;
            self.phase = PressPhase::Rest;
            return;
        }
        self.phase = PressPhase::Up {
            from: self.value,
            start: now,
        };
    }

    /// Returns true while the icon scale still needs animation frames.
    pub fn step(&mut self, now: Instant) -> bool {
        match self.phase {
            PressPhase::Rest => false,
            PressPhase::Down { from, start } => {
                let elapsed = now.saturating_duration_since(start).as_secs_f32() * 1000.;
                if elapsed >= PRESS_TWEEN_MS {
                    self.value = PRESS_TARGET_SCALE;
                    self.phase = PressPhase::Rest;
                    false
                } else {
                    let eased = fast_out_slow_in(elapsed / PRESS_TWEEN_MS);
                    self.value = from + (PRESS_TARGET_SCALE - from) * eased;
                    true
                }
            }
            PressPhase::Up { from, start } => {
                let secs = now.saturating_duration_since(start).as_secs_f32();
                self.value = spring_return(from, secs);
                if secs >= SPRING_MAX_SECS || spring_envelope(from, secs) < SPRING_SETTLE_EPS {
                    self.value = 1.;
                    self.phase = PressPhase::Rest;
                    false
                } else {
                    true
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn fast_out_slow_in_matches_shared_curve_endpoints_and_monotonic_shape() {
        assert_eq!(fast_out_slow_in(-1.), 0.);
        assert_eq!(fast_out_slow_in(0.), 0.);
        assert_eq!(fast_out_slow_in(1.), 1.);
        assert_eq!(fast_out_slow_in(2.), 1.);
        let mut previous = 0.;
        for i in 1..=20 {
            let value = fast_out_slow_in(i as f32 / 20.);
            assert!(value > previous, "curve must increase monotonically");
            previous = value;
        }
        // FastOutSlowIn accelerates early and settles slowly at the end.
        assert!(fast_out_slow_in(0.5) > 0.5);
        assert!(fast_out_slow_in(0.25) < 0.25);
        assert!((fast_out_slow_in(0.5) - 0.7751).abs() < 0.01);
    }

    #[test]
    fn press_contracts_in_90ms_and_springs_back_with_visible_overshoot() {
        let t0 = Instant::now();
        let mut press = PressFeedback::default();
        press.down(t0);
        assert!(press.active());
        assert_eq!(press.value(), 1.);
        assert!(press.step(at(t0, 45)));
        let expected = 1. + (PRESS_TARGET_SCALE - 1.) * fast_out_slow_in(0.5);
        assert!((press.value() - expected).abs() < 1e-4);
        assert!(!press.step(at(t0, PRESS_TWEEN_MS as u64)));
        assert_eq!(press.value(), PRESS_TARGET_SCALE);
        assert!(!press.active());

        let release_at = at(t0, 90);
        press.release(release_at);
        assert!(press.active());
        let mut peak: f32 = 1.;
        for ms in 0..=500 {
            let now = release_at + Duration::from_millis(ms);
            if press.step(now) {
                peak = peak.max(press.value());
                assert!(ms < 500);
            }
        }
        assert!(
            peak > 1.015 && peak < 1.08,
            "expected damped 2-5% overshoot, got {peak}"
        );
        assert_eq!(press.value(), 1.);
        assert!(!press.active());
        assert!(!press.step(release_at + Duration::from_millis(900)));
        assert_eq!(PRESS_SPRING_DAMPING, 0.45);
        assert_eq!(PRESS_SPRING_STIFFNESS, 1200.);
    }

    #[test]
    fn press_cancel_and_new_down_continue_from_visible_scale() {
        let t0 = Instant::now();
        let mut press = PressFeedback::default();
        press.down(t0);
        press.step(at(t0, 30));
        let visible = press.value();
        assert!(visible < 1. && visible > PRESS_TARGET_SCALE);
        press.release(at(t0, 30));
        assert!(press.active());
        press.step(at(t0, 60));
        let mid_spring = press.value();
        press.down(at(t0, 60));
        assert!(press.active());
        press.step(at(t0, 75));
        // Restarted from the visible spring position, not from 1.0 or 0.84.
        let restarted = intermediate_from(mid_spring, at(t0, 60), at(t0, 75));
        assert!((press.value() - restarted).abs() < 1e-4);
        // Release while fully held at target still animates back.
        press.step(at(t0, 200));
        assert_eq!(press.value(), PRESS_TARGET_SCALE);
        press.release(at(t0, 210));
        assert!(press.active());
        press.step(at(t0, 230));
        assert!(press.value() > PRESS_TARGET_SCALE);
    }

    fn intermediate_from(from: f32, start: Instant, now: Instant) -> f32 {
        let e = fast_out_slow_in(now.duration_since(start).as_secs_f32() * 1000. / PRESS_TWEEN_MS);
        from + (PRESS_TARGET_SCALE - from) * e
    }
}
