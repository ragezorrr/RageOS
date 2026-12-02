//! Frame-synced easing curves and critically damped spring animations for `rage-ui`.

use std::{collections::HashMap, time::Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Easing {
    Linear,
    InOutCubic,
    OutCubic,
    OutSine,
    InOutQuad,
    OutQuad,
    InQuad,
    Spring,
    SpringSnappy,
}

impl Easing {
    pub fn evaluate(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::InOutCubic => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
                }
            }
            Self::OutCubic => 1.0 - (1.0 - t).powi(3),
            Self::OutSine => (t * std::f32::consts::FRAC_PI_2).sin(),
            Self::InOutQuad => {
                if t < 0.5 {
                    2.0 * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(2) * 0.5
                }
            }
            Self::OutQuad => 1.0 - (1.0 - t).powi(2),
            Self::InQuad => t * t,
            Self::Spring => {
                if t <= 0.0 {
                    0.0
                } else if t >= 1.0 {
                    1.0
                } else {
                    1.0 - (-6.2 * t).exp() * (t * 7.8).cos()
                }
            }
            Self::SpringSnappy => {
                if t <= 0.0 {
                    0.0
                } else if t >= 1.0 {
                    1.0
                } else {
                    1.0 - (-7.5 * t).exp() * (t * 9.2).cos()
                }
            }
        }
    }
}

/// Smoothly interpolated scalar value driven by frame timestamps.
#[derive(Debug, Clone)]
pub struct AnimatedValue {
    pub start_val: f32,
    pub target_val: f32,
    pub start_time: Instant,
    pub duration_ms: f32,
    pub easing: Easing,
}

impl AnimatedValue {
    pub fn settled(value: f32) -> Self {
        Self {
            start_val: value,
            target_val: value,
            start_time: Instant::now(),
            duration_ms: 0.0,
            easing: Easing::Linear,
        }
    }

    pub fn current(&self, now: Instant) -> f32 {
        if self.duration_ms <= 0.0 || (self.target_val - self.start_val).abs() < 0.0005 {
            return self.target_val;
        }
        let elapsed_ms = now.saturating_duration_since(self.start_time).as_secs_f32() * 1000.0;
        let t = (elapsed_ms / self.duration_ms).clamp(0.0, 1.0);
        let e = self.easing.evaluate(t);
        self.start_val + (self.target_val - self.start_val) * e
    }

    pub fn is_active(&self, now: Instant) -> bool {
        if self.duration_ms <= 0.0 || (self.target_val - self.start_val).abs() < 0.0005 {
            return false;
        }
        let elapsed_ms = now.saturating_duration_since(self.start_time).as_secs_f32() * 1000.0;
        elapsed_ms < self.duration_ms
    }

    pub fn animate_to(&mut self, target: f32, duration_ms: f32, easing: Easing, now: Instant) {
        if (self.target_val - target).abs() < 0.0005 {
            return;
        }
        self.start_val = self.current(now);
        self.target_val = target;
        self.start_time = now;
        self.duration_ms = duration_ms.max(0.0);
        self.easing = easing;
    }
}

/// Registry holding keyed widget transitions across frames (toggles, segmented gliders, hover fades).
#[derive(Debug, Default)]
pub struct AnimationState {
    floats: HashMap<String, AnimatedValue>,
}

impl AnimationState {
    /// Reads current animated float or snaps on first encounter; starts animation whenever `target` changes.
    pub fn track(
        &mut self,
        key: &str,
        target: f32,
        duration_ms: f32,
        easing: Easing,
        now: Instant,
    ) -> f32 {
        match self.floats.get_mut(key) {
            Some(entry) => {
                if (entry.target_val - target).abs() > 0.001 {
                    entry.animate_to(target, duration_ms, easing, now);
                }
                entry.current(now)
            }
            None => {
                self.floats
                    .insert(key.to_string(), AnimatedValue::settled(target));
                target
            }
        }
    }

    /// Snaps `key` immediately to `value` without running an animation curve.
    pub fn set_immediate(&mut self, key: &str, value: f32, now: Instant) {
        self.floats.insert(
            key.to_string(),
            AnimatedValue {
                start_val: value,
                target_val: value,
                start_time: now,
                duration_ms: 0.0,
                easing: Easing::Linear,
            },
        );
    }

    pub fn any_active(&self, now: Instant) -> bool {
        self.floats.values().any(|v| v.is_active(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn eases_and_settles_animated_value() {
        let t0 = Instant::now();
        let mut val = AnimatedValue::settled(0.0);
        val.animate_to(1.0, 200.0, Easing::OutCubic, t0);
        assert!(val.is_active(t0 + Duration::from_millis(50)));
        let mid = val.current(t0 + Duration::from_millis(100));
        assert!(mid > 0.5 && mid < 1.0);
        assert!(!val.is_active(t0 + Duration::from_millis(210)));
        assert_eq!(val.current(t0 + Duration::from_millis(250)), 1.0);
    }

    #[test]
    fn spring_curve_overshoots_gently_and_settles_at_one() {
        assert_eq!(Easing::Spring.evaluate(0.0), 0.0);
        assert_eq!(Easing::Spring.evaluate(1.0), 1.0);
        let peak = (1..40)
            .map(|i| Easing::Spring.evaluate(i as f32 / 40.0))
            .fold(0.0_f32, f32::max);
        assert!(peak > 1.01 && peak < 1.15, "unexpected spring peak {peak}");
    }
}
