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
    /// Real elapsed seconds accumulated since the last fired frame (returned as dt).
    pub since_fire: f64,
    /// Absolute instant the next frame is scheduled for (drift-free cadence).
    pub next_frame_at: Option<Instant>,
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
            since_fire: 0.0,
            next_frame_at: None,
        }
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.target_fps = fps.clamp(1, 120);
    }

    pub fn start(&mut self) {
        self.running = true;
        self.last_frame_at = None;
        self.accumulator = 0.0;
        self.since_fire = 0.0;
        self.next_frame_at = None;
    }

    pub fn stop(&mut self) {
        self.running = false;
        self.last_frame_at = None;
        self.accumulator = 0.0;
        self.since_fire = 0.0;
        self.next_frame_at = None;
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
        self.since_fire += dt;
        let interval = self.frame_interval();
        if self.accumulator + 1e-9 >= interval {
            let fired = std::mem::take(&mut self.since_fire);
            // Discard catch-up debt so a single stall cannot trigger rapid
            // back-to-back burst frames; preserve only sub-interval phase.
            let rem = (self.accumulator - interval).max(0.0);
            self.accumulator = if rem >= interval { 0.0 } else { rem };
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
                self.next_frame_at = Some(now + Duration::from_secs_f64(self.frame_interval()));
                return None;
            }
            Some(prev) => {
                self.last_frame_at = Some(now);
                now.saturating_duration_since(prev).as_secs_f64()
            }
        };
        let out = self.step(dt);
        if out.is_some() {
            // Schedule the NEXT frame from the previously scheduled instant, not
            // from `now`, so callback+draw time is not added to the interval.
            // If we fell far behind, re-anchor to now instead of bursting.
            let interval = Duration::from_secs_f64(self.frame_interval());
            let next = match self.next_frame_at {
                Some(prev_due) => {
                    let cand = prev_due + interval;
                    if cand + interval < now {
                        now + interval
                    } else {
                        cand
                    }
                }
                None => now + interval,
            };
            self.next_frame_at = Some(next);
        }
        out
    }

    /// Suggested next wake-up instant for `winit` `ControlFlow::WaitUntil`.
    pub fn next_deadline(&self, now: Instant) -> Instant {
        if let Some(due) = self.next_frame_at {
            return if due > now { due } else { now };
        }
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
    fn test_hitch_does_not_double_count_dt() {
        let mut gl = GameLoop::new(60);
        gl.start();
        // Single 0.4s hitch (clamped to MAX_DT_SEC = 0.25s).
        let hitch_dt = gl.step(0.4).expect("hitch frame should fire");
        assert!((hitch_dt - MAX_DT_SEC).abs() < 1e-9);
        assert_eq!(gl.since_fire, 0.0);
        // Catch-up debt must be discarded so the next sub-interval wake does NOT burst.
        assert_eq!(gl.accumulator, 0.0);
        assert_eq!(gl.step(0.007), None);

        // Following 60 normal 60fps frames must report ~1/60s each, NOT stay stuck at ~0.23s.
        let frame_dt = 1.0 / 60.0;
        let mut sum = hitch_dt;
        for i in 0..60 {
            let dt = if i == 0 {
                // Remaining part of the first frame after the 7ms wake.
                gl.step(frame_dt - 0.007).expect("first normal frame should fire")
            } else {
                gl.step(frame_dt).expect("normal frame should fire")
            };
            assert!(
                (dt - frame_dt).abs() < 1e-6,
                "frame {i}: expected dt≈{frame_dt:.6}, got {dt:.6}"
            );
            sum += dt;
        }
        let expected_total = MAX_DT_SEC + 60.0 * frame_dt;
        assert!((sum - expected_total).abs() < 1e-6, "sum={sum} expected={expected_total}");
        assert!((gl.total_dt - expected_total).abs() < 1e-6);

        // start() and stop() must reset since_fire.
        gl.stop();
        assert_eq!(gl.since_fire, 0.0);
        gl.start();
        assert_eq!(gl.since_fire, 0.0);
        assert_eq!(gl.step(0.008), None);
        assert!((gl.since_fire - 0.008).abs() < 1e-9);
        gl.stop();
        assert_eq!(gl.since_fire, 0.0);
    }

    #[test]
    fn test_next_deadline_follows_schedule_not_now() {
        let mut gl = GameLoop::new(60);
        let t0 = Instant::now();
        gl.start();
        assert_eq!(gl.tick_now(t0), None);
        // First frame due 16.67ms after t0; wake 5ms late (callback+draw time).
        let fire = t0 + Duration::from_millis(22);
        assert!(gl.tick_now(fire).is_some());
        let d2 = gl.next_deadline(fire);
        // Still on the original cadence (t0+33.3ms), NOT fire+16.67ms.
        let cadence = t0 + Duration::from_micros(33_333);
        assert!(d2 <= cadence + Duration::from_millis(1), "d2={:?}", d2 - t0);
        assert!(d2 < fire + Duration::from_millis(16));
    }

    #[test]
    fn test_steady_60fps_not_stretched_by_late_wakes() {
        let mut gl = GameLoop::new(60);
        let t0 = Instant::now();
        gl.start();
        gl.tick_now(t0);
        // 60 frames over 1 second, each wake 5ms late: must still fire 60 times.
        let mut now = t0;
        for _ in 0..60 {
            now = now + Duration::from_millis(16) + Duration::from_millis(5);
            let _ = gl.tick_now(now);
        }
        assert!(gl.frame_count >= 55, "frame_count={}", gl.frame_count);
    }

    #[test]
    fn test_far_behind_reanchors_without_burst() {
        let mut gl = GameLoop::new(60);
        let t0 = Instant::now();
        gl.start();
        gl.tick_now(t0);
        let late = t0 + Duration::from_secs(2);
        assert!(gl.tick_now(late).is_some());
        let d = gl.next_deadline(late);
        assert!(d <= late + Duration::from_millis(17), "d={:?}", d - late);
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
