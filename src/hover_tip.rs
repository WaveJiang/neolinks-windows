//! Delayed, suppressible tooltip state for mouse-driven desktop controls.
use crate::view::{Action, Point};
use std::time::Instant;

pub const TIP_DELAY_MS: u32 = 1100;
const STILL_RADIUS: f32 = 4.;

#[derive(Default, Debug)]
pub struct HoverTip {
    target: Option<Action>,
    anchor: Point,
    since: Option<Instant>,
    visible: bool,
}

impl HoverTip {
    pub fn armed(&self) -> bool {
        self.since.is_some()
    }
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// A click cancels a pending or visible hint for this exact target. Merely
    /// moving within the clicked button cannot arm it again.
    pub fn suppress(&mut self, target: Option<Action>, point: Point) {
        self.target = target;
        self.anchor = point;
        self.since = None;
        self.visible = false;
    }

    pub fn observe(
        &mut self,
        target: Option<Action>,
        point: Point,
        surface_changed: bool,
        now: Instant,
    ) -> bool {
        let moves = (point.0 - self.anchor.0).hypot(point.1 - self.anchor.1);
        if target == self.target
            && !surface_changed
            && (target.is_none() || self.since.is_none() || moves <= STILL_RADIUS)
        {
            return false;
        }
        self.target = target;
        self.anchor = point;
        self.since = target.map(|_| now);
        self.visible = false;
        true
    }

    /// A queued timer from an earlier hover must not show the next hint early.
    /// Return a remaining delay if the current hover is not yet ready.
    pub fn timer(&mut self, target: Option<Action>, can_show: bool, now: Instant) -> Option<u32> {
        if !can_show || target != self.target {
            self.suppress(target, self.anchor);
            return None;
        }
        let start = self.since?;
        let elapsed = now.saturating_duration_since(start).as_millis();
        if elapsed < TIP_DELAY_MS as u128 {
            return Some(TIP_DELAY_MS - elapsed as u32);
        }
        self.since = None;
        self.visible = target.is_some();
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    fn at(now: Instant, ms: u64) -> Instant {
        now + Duration::from_millis(ms)
    }

    #[test]
    fn requires_sustained_hover_and_restarts_on_significant_motion() {
        let now = Instant::now();
        let mut tip = HoverTip::default();
        assert!(tip.observe(Some(Action::In), Point(10., 10.), false, now));
        assert_eq!(tip.timer(Some(Action::In), true, at(now, 420)), Some(680));
        assert!(!tip.visible());
        assert!(!tip.observe(Some(Action::In), Point(12., 10.), false, at(now, 500)));
        assert!(tip.observe(Some(Action::In), Point(18., 10.), false, at(now, 800)));
        assert_eq!(tip.timer(Some(Action::In), true, at(now, 1100)), Some(800));
        assert_eq!(tip.timer(Some(Action::In), true, at(now, 1900)), None);
        assert!(tip.visible());
    }

    #[test]
    fn clicking_hides_and_blocks_until_leaving_the_control() {
        let now = Instant::now();
        let mut tip = HoverTip::default();
        tip.observe(Some(Action::In), Point(10., 10.), false, now);
        tip.timer(Some(Action::In), true, at(now, 1100));
        assert!(tip.visible());
        tip.suppress(Some(Action::In), Point(10., 10.));
        assert!(!tip.visible());
        assert!(!tip.armed());
        assert!(!tip.observe(Some(Action::In), Point(20., 10.), false, at(now, 1500)));
        assert_eq!(tip.timer(Some(Action::In), true, at(now, 3000)), None);
        assert!(!tip.visible());
        tip.observe(None, Point(100., 10.), false, at(now, 3100));
        tip.observe(Some(Action::In), Point(10., 10.), false, at(now, 3200));
        tip.timer(Some(Action::In), true, at(now, 4300));
        assert!(tip.visible());
    }

    #[test]
    fn pressed_mouse_and_stale_timer_do_not_show_hints() {
        let now = Instant::now();
        let mut tip = HoverTip::default();
        tip.observe(Some(Action::Fit), Point(10., 10.), false, now);
        tip.observe(Some(Action::Rotate), Point(100., 10.), false, at(now, 800));
        assert_eq!(
            tip.timer(Some(Action::Rotate), true, at(now, 1100)),
            Some(800)
        );
        assert_eq!(tip.timer(Some(Action::Rotate), false, at(now, 2500)), None);
        assert!(!tip.visible());
        tip.observe(None, Point(500., 0.), false, at(now, 2600));
        assert!(!tip.armed());
    }
}
