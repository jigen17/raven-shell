//! Easing curves, Tween, Spring, frame clock — pure math, nothing renders here.

use std::time::Instant;

pub type Easing = fn(f32) -> f32;

pub fn linear(t: f32) -> f32 {
    t
}

pub fn ease_in_quad(t: f32) -> f32 {
    t * t
}

pub fn ease_out_quad(t: f32) -> f32 {
    1.0 - (1.0 - t) * (1.0 - t)
}

pub fn ease_in_out_quad(t: f32) -> f32 {
    if t < 0.5 {
        2.0 * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
    }
}

pub fn ease_in_cubic(t: f32) -> f32 {
    t * t * t
}

pub fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

pub fn ease_in_out_cubic(t: f32) -> f32 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

pub fn ease_out_quart(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(4)
}

pub fn ease_out_expo(t: f32) -> f32 {
    if t >= 1.0 {
        1.0
    } else {
        1.0 - 2.0f32.powf(-10.0 * t)
    }
}

pub fn ease_in_out_sine(t: f32) -> f32 {
    -((std::f32::consts::PI * t).cos() - 1.0) / 2.0
}

pub fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    1.0 + C3 * (t - 1.0).powi(3) + C1 * (t - 1.0).powi(2)
}

/// A finite tween from one value to another with an easing curve.
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f32,
    to: f32,
    pub duration: f32,
    elapsed: f32,
    ease: Easing,
}

impl Tween {
    pub fn new(from: f32, to: f32, duration: f32) -> Self {
        Self {
            from,
            to,
            duration: duration.max(1e-6),
            elapsed: 0.0,
            ease: ease_out_cubic,
        }
    }

    pub fn with_easing(mut self, ease: Easing) -> Self {
        self.ease = ease;
        self
    }

    pub fn set_endpoints(&mut self, from: f32, to: f32) {
        self.from = from;
        self.to = to;
    }

    /// Advance by `dt` seconds and return the eased value.
    pub fn advance(&mut self, dt: f32) -> f32 {
        self.elapsed += dt;
        self.value()
    }

    pub fn done(&self) -> bool {
        self.elapsed >= self.duration
    }

    /// Raw clamped progress before easing.
    pub fn progress(&self) -> f32 {
        (self.elapsed / self.duration).clamp(0.0, 1.0)
    }

    pub fn value(&self) -> f32 {
        let t = self.progress();
        self.from + (self.to - self.from) * (self.ease)(t)
    }

    pub fn reset(&mut self) {
        self.elapsed = 0.0;
    }
}

/// Underdamped/critically-tunable spring, semi-implicit Euler per step.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    pub fn at(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
            stiffness: 170.0,
            damping: 26.0,
        }
    }

    pub fn with_tuning(mut self, stiffness: f32, damping: f32) -> Self {
        self.stiffness = stiffness;
        self.damping = damping;
        self
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn step(&mut self, dt: f32) -> f32 {
        let dt = dt.min(1.0 / 30.0);
        let accel = self.stiffness * (self.target - self.value) - self.damping * self.velocity;
        self.velocity += accel * dt;
        self.value += self.velocity * dt;
        self.value
    }

    pub fn settled(&self) -> bool {
        (self.target - self.value).abs() < 1e-3 && self.velocity.abs() < 1e-3
    }
}

/// Seconds since creation; restartable.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    start: Instant,
}

impl Clock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
        }
    }

    pub fn elapsed(&self) -> f32 {
        self.start.elapsed().as_secs_f32()
    }

    pub fn restart(&mut self) {
        self.start = Instant::now();
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easings_are_well_formed() {
        for ease in [
            linear as Easing,
            ease_in_quad,
            ease_out_quad,
            ease_in_out_quad,
            ease_in_cubic,
            ease_out_cubic,
            ease_in_out_cubic,
            ease_out_quart,
            ease_out_expo,
            ease_in_out_sine,
            ease_out_back,
        ] {
            assert!((ease(0.0) - 0.0).abs() < 0.05, "start");
            assert!((ease(1.0) - 1.0).abs() < 1e-3, "end");
        }
    }

    #[test]
    fn tween_reaches_target_and_stops() {
        let mut tw = Tween::new(10.0, 20.0, 1.0);
        assert!(!tw.done());
        for _ in 0..30 {
            tw.advance(1.0 / 60.0);
        }
        assert!((tw.value() - 18.75).abs() < 1e-3, "mid {}", tw.value());
        for _ in 0..60 {
            tw.advance(1.0 / 60.0);
        }
        assert!(tw.done());
        assert_eq!(tw.value(), 20.0);
    }

    #[test]
    fn spring_converges_to_target() {
        let mut s = Spring::at(0.0).with_tuning(170.0, 26.0);
        s.set_target(1.0);
        for _ in 0..600 {
            s.step(1.0 / 60.0);
        }
        assert!(s.settled(), "value={} vel={}", s.value, s.velocity);
        assert!((s.value - 1.0).abs() < 0.01);
    }
}
