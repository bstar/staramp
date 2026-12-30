//! STAR/WM title control motion. Keep a clock per button so moving directly
//! between modules lets the old brackets recede while the new ones arrive.
use super::*;

pub(super) fn is_close(action: &str) -> bool {
    action.starts_with("close:")
        || action.starts_with("fold-button:")
        || matches!(
            action,
            "eq-form:cancel" | "eq-library:close" | "filter:close" | "popup:close"
        )
}

#[derive(Default)]
pub(super) struct Motion {
    phases: std::collections::HashMap<String, f32>,
    active: Option<String>,
    last: Option<Instant>,
    pub(super) reduced: bool,
}

impl Motion {
    pub(super) fn new(reduced: bool) -> Self {
        Self {
            reduced,
            ..Self::default()
        }
    }
    pub(super) fn update(&mut self, now: Instant, hover: Option<&str>) {
        let hover = hover.filter(|a| is_close(a));
        if self.reduced {
            self.phases.clear();
        } else if let Some(last) = self.last {
            let dt = now.duration_since(last).as_secs_f32();
            self.phases.retain(|name, t| {
                if Some(name.as_str()) == self.active.as_deref() {
                    *t = (*t + dt / 0.245).min(1.);
                } else {
                    *t = (*t - dt / 0.205).max(0.);
                }
                *t > 0.
            });
        }
        if self.active.as_deref() != hover {
            self.active = hover.map(str::to_owned);
        }
        if let Some(name) = hover {
            if !self.phases.contains_key(name) {
                self.phases
                    .insert(name.into(), if self.reduced { 1. } else { 0. });
            }
        }
        self.last = self
            .phases
            .iter()
            .any(|(name, t)| Some(name.as_str()) != hover || *t < 1.)
            .then_some(now);
    }

    pub(super) fn moving(&self) -> bool {
        self.last.is_some()
    }

    pub(super) fn phase(&self, action: &str) -> f32 {
        self.phases.get(action).copied().unwrap_or_default()
    }
}

impl Rack<'_> {
    pub(super) fn close_button(&self, s: &mut Surface, rect: R, c: &Colors, action: &str) {
        native::close_button(
            s,
            rect,
            c,
            action,
            self.close_motion.phase(action),
            self.skin.pressed.as_deref() == Some(action),
            self.skins.then_some(self.density),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reversal_and_reduced_motion() {
        let mut motion = Motion::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let a = "close:app";
        let b = "popup:close";
        motion.update(start, Some(a));
        motion.update(at(122), Some(b));
        assert!((motion.phase(a) - 0.5).abs() < 0.01);
        motion.update(at(170), Some(b));
        assert!(motion.phase(a) > 0. && motion.phase(a) < 0.5 && motion.phase(b) > 0.);
        motion.update(at(370), Some(b));
        assert_eq!((motion.phase(a), motion.phase(b)), (0., 1.));
        assert!(!motion.moving());
        motion.update(at(380), None);
        motion.update(at(586), None);
        assert!(!motion.moving());
        assert_eq!(motion.phase(b), 0.);
        motion.reduced = true;
        motion.update(at(587), Some(a));
        assert_eq!(motion.phase(a), 1.);
        assert!(!motion.moving());
    }
}
