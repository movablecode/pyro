//! Deterministic frame loop state & dt accumulator for `pyro.game` (G4a).

use std::time::{Duration, Instant};

pub const DEFAULT_FPS: u32 = 60;
pub const MAX_DT_SEC: f64 = 0.25;

#[derive(Clone, Debug)]
pub struct GameLoop {
    pub target_fps: u32, // clamped 1..=120, default 60
    pub running: bool,
    pub frame_count: u64,
    pub total_dt: f64, // accumulated seconds passed to callbacks
    pub last_frame_at: Option<Instant>,
    pub accumulator: f64,
}

impl Default for GameLoop {
    fn default() -> Self {
        Self::new(DEFAULT_FPS)
    }
}

impl GameLoop {
    pub fn new(target_fps: u32) -> Self {
        Self {
            target_fps: target_fps.clamp(1, 120),
            running: false,
            frame_count: 0,
            total_dt: 0.0,
            last_frame_at: None,
            accumulator: 0.0,
        }
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.target_fps = fps.clamp(1, 120);
    }

    pub fn start(&mut self) {
        self.running = true;
        self.last_frame_at = None;
        self.accumulator = 0.0;
    }

    pub fn stop(&mut self) {
        self.running = false;
        self.last_frame_at = None;
        self.accumulator = 0.0;
    }

    #[inline]
    pub fn frame_interval(&self) -> f64 {
        1.0 / (self.target_fps.max(1) as f64)
    }

    /// Advance loop by explicit `dt_sec` (for deterministic headless stepping).
    /// Returns `Some(accumulated_dt)` when the loop is running and a frame is ready.
    pub fn step(&mut self, dt_sec: f64) -> Option<f64> {
        if !self.running || !dt_sec.is_finite() || dt_sec <= 0.0 {
            return None;
        }
        let dt = dt_sec.min(MAX_DT_SEC);
        self.accumulator += dt;
        let interval = self.frame_interval();
        if self.accumulator + 1e-9 >= interval {
            let fired = self.accumulator;
            self.accumulator = 0.0;
            self.frame_count += 1;
            self.total_dt += fired;
            return Some(fired);
        }
        None
    }

    /// Advance loop using wall-clock `now`. Returns `Some(dt_sec)` when due.
    pub fn tick_now(&mut self, now: Instant) -> Option<f64> {
        if !self.running {
            return None;
        }
        let dt = match self.last_frame_at {
            None => {
                self.last_frame_at = Some(now);
                return None;
            }
            Some(prev) => {
                self.last_frame_at = Some(now);
                now.saturating_duration_since(prev).as_secs_f64()
            }
        };
        self.step(dt)
    }

    /// Suggested next wake-up instant for `winit` `ControlFlow::WaitUntil`.
    pub fn next_deadline(&self, now: Instant) -> Instant {
        let interval = self.frame_interval();
        let remaining = (interval - self.accumulator).max(0.0);
        now + Duration::from_secs_f64(remaining)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_start_stop_guard() {
        let mut gl = GameLoop::new(60);
        assert!(!gl.running);
        assert_eq!(gl.step(1.0 / 60.0), None);
        gl.start();
        assert!(gl.running);
        assert!(gl.step(1.0 / 60.0).is_some());
        gl.stop();
        assert!(!gl.running);
        assert_eq!(gl.step(1.0 / 60.0), None);
    }

    #[test]
    fn test_accumulator_and_two_frames() {
        let mut gl = GameLoop::new(60);
        gl.start();
        assert_eq!(gl.step(0.008), None);
        let dt1 = gl.step(0.009).expect("frame 1 should fire");
        assert!((dt1 - 0.017).abs() < 1e-6);
        assert_eq!(gl.frame_count, 1);

        let mut gl2 = GameLoop::new(60);
        gl2.start();
        assert!(gl2.step(1.0 / 60.0).is_some());
        assert!(gl2.step(1.0 / 60.0).is_some());
        assert_eq!(gl2.frame_count, 2);
        assert!((gl2.total_dt - (2.0 / 60.0)).abs() < 1e-6);
    }

    #[test]
    fn test_runaway_dt_clamped() {
        let mut gl = GameLoop::new(60);
        gl.start();
        let dt = gl.step(10.0).expect("clamped frame should fire");
        assert!((dt - MAX_DT_SEC).abs() < 1e-9);
    }

    #[test]
    fn test_tick_now_and_next_deadline() {
        let mut gl = GameLoop::new(60);
        let t0 = Instant::now();
        assert_eq!(gl.tick_now(t0), None);
        gl.start();
        // First tick initializes last_frame_at
        assert_eq!(gl.tick_now(t0), None);
        // Short tick accumulates but does not fire
        assert_eq!(gl.tick_now(t0 + Duration::from_millis(8)), None);
        let dl = gl.next_deadline(t0 + Duration::from_millis(8));
        assert!(dl > t0 + Duration::from_millis(8));
        // Next tick crosses 16.67ms threshold and fires
        let dt = gl
            .tick_now(t0 + Duration::from_millis(18))
            .expect("should fire after 18ms");
        assert!((dt - 0.018).abs() < 1e-6);
        assert_eq!(gl.frame_count, 1);
    }
}
