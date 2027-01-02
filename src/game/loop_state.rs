//! Deterministic frame loop state & dt accumulator for `pyro.game` (G4a).

use std::cell::RefCell;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

pub const DEFAULT_FPS: u32 = 60;
pub const MAX_DT_SEC: f64 = 0.25;
pub const SLOW_STAGE_MS: f64 = 50.0;

// 0 = uninitialized, 1 = off, 2 = on
static PROFILE_FLAG: AtomicU8 = AtomicU8::new(0);

/// Categories for breaking down `callback` draw time in `FrameProfiler`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum DrawKind {
    Sprite = 0,
    Fill = 1,
    Line = 2,
    Text = 3,
    Dither = 4,
    Other = 5,
}

impl DrawKind {
    pub const COUNT: usize = 6;
    pub const ALL: [Self; Self::COUNT] = [
        Self::Sprite,
        Self::Fill,
        Self::Line,
        Self::Text,
        Self::Dither,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sprite => "sprite",
            Self::Fill => "fill",
            Self::Line => "line",
            Self::Text => "text",
            Self::Dither => "dither",
            Self::Other => "other",
        }
    }
}

/// Per-frame draw call accumulator captured during a `pyro.game` frame callback.
#[derive(Clone, Copy, Debug, Default)]
pub struct DrawBreakdown {
    pub kinds: [StageStats; DrawKind::COUNT],
}

impl DrawBreakdown {
    #[inline]
    pub fn record(&mut self, kind: DrawKind, ms: f64) {
        self.kinds[kind as usize].record(ms);
    }

    #[inline]
    pub fn total_ms(&self) -> f64 {
        let mut sum = 0.0;
        for s in &self.kinds {
            sum += s.sum_ms;
        }
        sum
    }

    #[inline]
    pub fn total_calls(&self) -> u32 {
        let mut n = 0u32;
        for s in &self.kinds {
            n = n.saturating_add(s.count);
        }
        n
    }

    #[inline]
    pub fn merge_from(&mut self, other: &Self) {
        for i in 0..DrawKind::COUNT {
            let dst = &mut self.kinds[i];
            let src = &other.kinds[i];
            dst.count = dst.count.saturating_add(src.count);
            dst.sum_ms += src.sum_ms;
            if src.max_ms > dst.max_ms {
                dst.max_ms = src.max_ms;
            }
        }
    }
}

thread_local! {
    static FRAME_DRAW_ACC: RefCell<DrawBreakdown> = RefCell::new(DrawBreakdown::default());
}

/// Reset the current thread's per-frame draw breakdown accumulator before invoking `on_frame`.
#[inline]
pub fn clear_frame_draw_breakdown() {
    FRAME_DRAW_ACC.with(|c| *c.borrow_mut() = DrawBreakdown::default());
}

/// Take and reset the current thread's per-frame draw breakdown accumulator after `on_frame`.
#[inline]
pub fn take_frame_draw_breakdown() -> DrawBreakdown {
    FRAME_DRAW_ACC.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

/// Record a single draw call duration in the current thread's frame accumulator.
#[inline]
pub fn record_draw_call(kind: DrawKind, ms: f64) {
    FRAME_DRAW_ACC.with(|c| c.borrow_mut().record(kind, ms));
}

/// Time a draw call when profiling is enabled. Single relaxed atomic load when disabled.
#[inline]
pub fn profile_draw<R>(kind: DrawKind, f: impl FnOnce() -> R) -> R {
    if !is_profile_enabled() {
        return f();
    }
    let t0 = Instant::now();
    let out = f();
    record_draw_call(kind, t0.elapsed().as_secs_f64() * 1000.0);
    out
}

/// Whether per-stage game frame loop profiling is enabled (`PYRO_GAME_PROFILE=1` or `pyro.game.profile(true)`).
#[inline]
pub fn is_profile_enabled() -> bool {
    match PROFILE_FLAG.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let on = std::env::var("PYRO_GAME_PROFILE")
                .map(|v| {
                    matches!(
                        v.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    )
                })
                .unwrap_or(false);
            PROFILE_FLAG.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

/// Enable or disable per-stage game frame loop profiling at runtime.
pub fn set_profile_enabled(on: bool) {
    PROFILE_FLAG.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StageStats {
    pub count: u32,
    pub sum_ms: f64,
    pub max_ms: f64,
}

impl StageStats {
    #[inline]
    pub fn record(&mut self, ms: f64) {
        self.count = self.count.saturating_add(1);
        self.sum_ms += ms;
        if ms > self.max_ms {
            self.max_ms = ms;
        }
    }

    #[inline]
    pub fn avg_ms(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum_ms / self.count as f64
        }
    }
}

/// Lightweight per-stage frame loop profiler (zero cost when disabled).
#[derive(Clone, Debug)]
pub struct FrameProfiler {
    window_start: Instant,
    last_frame_start: Option<Instant>,
    pub gap: StageStats,
    pub callback: StageStats,
    pub lua_exec: StageStats,
    pub draw_frame: StageStats,
    pub draw_calls: u32,
    pub draw_kinds: DrawBreakdown,
    pub sync: StageStats,
    pub present_acquire: StageStats,
    pub present_total: StageStats,
    pub editor_redraw: StageStats,
}

impl Default for FrameProfiler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameProfiler {
    pub fn new() -> Self {
        Self {
            window_start: Instant::now(),
            last_frame_start: None,
            gap: StageStats::default(),
            callback: StageStats::default(),
            lua_exec: StageStats::default(),
            draw_frame: StageStats::default(),
            draw_calls: 0,
            draw_kinds: DrawBreakdown::default(),
            sync: StageStats::default(),
            present_acquire: StageStats::default(),
            present_total: StageStats::default(),
            editor_redraw: StageStats::default(),
        }
    }

    pub fn note_frame_start(&mut self, now: Instant) -> Option<f64> {
        let gap_ms = self
            .last_frame_start
            .map(|prev| now.saturating_duration_since(prev).as_secs_f64() * 1000.0);
        self.last_frame_start = Some(now);
        if let Some(g) = gap_ms {
            self.gap.record(g);
            if g >= SLOW_STAGE_MS {
                crate::log_diag(&format!("[pyro.game.prof] SLOW gap={g:.2}ms"));
            }
        }
        gap_ms
    }

    /// Record a `callback` sample split into Lua execution time and per-kind draw calls.
    pub fn record_callback(&mut self, cb_ms: f64, draws: DrawBreakdown) {
        let draw_ms = draws.total_ms();
        let draw_calls = draws.total_calls();
        let lua_ms = (cb_ms - draw_ms).max(0.0);
        self.callback.record(cb_ms);
        self.lua_exec.record(lua_ms);
        self.draw_frame.record(draw_ms);
        self.draw_calls = self.draw_calls.saturating_add(draw_calls);
        self.draw_kinds.merge_from(&draws);
        if cb_ms >= SLOW_STAGE_MS {
            crate::log_diag(&format!(
                "[pyro.game.prof] SLOW callback={cb_ms:.2}ms lua={lua_ms:.2}ms draw={draw_ms:.2}ms(calls={draw_calls}) sprite={:.2} fill={:.2} line={:.2} text={:.2} dither={:.2} other={:.2}",
                draws.kinds[DrawKind::Sprite as usize].sum_ms,
                draws.kinds[DrawKind::Fill as usize].sum_ms,
                draws.kinds[DrawKind::Line as usize].sum_ms,
                draws.kinds[DrawKind::Text as usize].sum_ms,
                draws.kinds[DrawKind::Dither as usize].sum_ms,
                draws.kinds[DrawKind::Other as usize].sum_ms,
            ));
        }
    }

    pub fn record_stage(&mut self, stage: &str, ms: f64) {
        match stage {
            "callback" => self.callback.record(ms),
            "sync" => self.sync.record(ms),
            "present_acquire" => self.present_acquire.record(ms),
            "present_total" => self.present_total.record(ms),
            "editor_redraw" => self.editor_redraw.record(ms),
            _ => {}
        }
        if ms >= SLOW_STAGE_MS {
            crate::log_diag(&format!("[pyro.game.prof] SLOW {stage}={ms:.2}ms"));
        }
    }

    pub fn format_summary(&self) -> String {
        let sp = &self.draw_kinds.kinds[DrawKind::Sprite as usize];
        let fl = &self.draw_kinds.kinds[DrawKind::Fill as usize];
        let ln = &self.draw_kinds.kinds[DrawKind::Line as usize];
        let tx = &self.draw_kinds.kinds[DrawKind::Text as usize];
        let dt = &self.draw_kinds.kinds[DrawKind::Dither as usize];
        let ot = &self.draw_kinds.kinds[DrawKind::Other as usize];
        format!(
            "[pyro.game.prof] 1s summary: frames={} gap(avg={:.2} max={:.2})ms cb(sum={:.2} avg={:.2} max={:.2})ms lua(sum={:.2} avg={:.2} max={:.2})ms draw(calls={} sum={:.2} avg={:.2} max={:.2})ms sprite(n={} sum={:.2} avg={:.2} max={:.2})ms fill(n={} sum={:.2} avg={:.2} max={:.2})ms line(n={} sum={:.2} avg={:.2} max={:.2})ms text(n={} sum={:.2} avg={:.2} max={:.2})ms dither(n={} sum={:.2} avg={:.2} max={:.2})ms other(n={} sum={:.2} avg={:.2} max={:.2})ms sync(avg={:.2} max={:.2})ms acq(avg={:.2} max={:.2})ms pres(n={} avg={:.2} max={:.2})ms redraw(n={} avg={:.2} max={:.2})ms",
            self.callback.count,
            self.gap.avg_ms(),
            self.gap.max_ms,
            self.callback.sum_ms,
            self.callback.avg_ms(),
            self.callback.max_ms,
            self.lua_exec.sum_ms,
            self.lua_exec.avg_ms(),
            self.lua_exec.max_ms,
            self.draw_calls,
            self.draw_frame.sum_ms,
            self.draw_frame.avg_ms(),
            self.draw_frame.max_ms,
            sp.count, sp.sum_ms, sp.avg_ms(), sp.max_ms,
            fl.count, fl.sum_ms, fl.avg_ms(), fl.max_ms,
            ln.count, ln.sum_ms, ln.avg_ms(), ln.max_ms,
            tx.count, tx.sum_ms, tx.avg_ms(), tx.max_ms,
            dt.count, dt.sum_ms, dt.avg_ms(), dt.max_ms,
            ot.count, ot.sum_ms, ot.avg_ms(), ot.max_ms,
            self.sync.avg_ms(),
            self.sync.max_ms,
            self.present_acquire.avg_ms(),
            self.present_acquire.max_ms,
            self.present_total.count,
            self.present_total.avg_ms(),
            self.present_total.max_ms,
            self.editor_redraw.count,
            self.editor_redraw.avg_ms(),
            self.editor_redraw.max_ms,
        )
    }

    pub fn maybe_emit_summary(&mut self, now: Instant) -> Option<String> {
        if now.saturating_duration_since(self.window_start) < Duration::from_secs(1) {
            return None;
        }
        let has_samples = self.callback.count > 0
            || self.present_total.count > 0
            || self.editor_redraw.count > 0;
        let out = if has_samples {
            let line = self.format_summary();
            crate::log_diag(&line);
            Some(line)
        } else {
            None
        };
        self.window_start = now;
        self.gap = StageStats::default();
        self.callback = StageStats::default();
        self.lua_exec = StageStats::default();
        self.draw_frame = StageStats::default();
        self.draw_calls = 0;
        self.draw_kinds = DrawBreakdown::default();
        self.sync = StageStats::default();
        self.present_acquire = StageStats::default();
        self.present_total = StageStats::default();
        self.editor_redraw = StageStats::default();
        out
    }
}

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

    #[test]
    fn test_frame_profiler_summary_and_reset() {
        let prev = is_profile_enabled();
        set_profile_enabled(true);
        assert!(is_profile_enabled());
        set_profile_enabled(false);
        assert!(!is_profile_enabled());
        set_profile_enabled(prev);

        let mut prof = FrameProfiler::new();
        let t0 = Instant::now();
        assert_eq!(prof.note_frame_start(t0), None);
        assert!(prof.note_frame_start(t0 + Duration::from_millis(16)).is_some());
        prof.record_stage("callback", 2.5);
        prof.record_stage("sync", 1.0);
        prof.record_stage("present_acquire", 0.8);
        prof.record_stage("present_total", 3.2);
        prof.record_stage("editor_redraw", 4.0);
        let summary = prof.format_summary();
        assert!(summary.contains("frames=1"));
        assert!(summary.contains("cb(sum=2.50 avg=2.50 max=2.50)ms"));
        assert!(summary.contains("acq(avg=0.80 max=0.80)ms"));
        assert!(summary.contains("pres(n=1 avg=3.20 max=3.20)ms"));
        assert!(summary.contains("redraw(n=1 avg=4.00 max=4.00)ms"));
        assert!(prof.maybe_emit_summary(t0 + Duration::from_millis(500)).is_none());
        assert!(prof.maybe_emit_summary(t0 + Duration::from_millis(1100)).is_some());
        assert_eq!(prof.callback.count, 0);
        assert_eq!(prof.draw_calls, 0);
    }

    #[test]
    fn test_frame_profiler_callback_breakdown_and_reset() {
        let mut prof = FrameProfiler::new();
        let mut d1 = DrawBreakdown::default();
        d1.record(DrawKind::Sprite, 2.0);
        d1.record(DrawKind::Sprite, 1.0);
        d1.record(DrawKind::Fill, 0.5);
        d1.record(DrawKind::Line, 0.25);
        d1.record(DrawKind::Text, 0.75);
        d1.record(DrawKind::Dither, 1.5);
        d1.record(DrawKind::Other, 0.5);
        // total draw = 6.5ms, callback = 8.5ms -> lua = 2.0ms
        prof.record_callback(8.5, d1);

        let mut d2 = DrawBreakdown::default();
        d2.record(DrawKind::Sprite, 4.0);
        // total draw = 4.0ms, callback = 6.0ms -> lua = 2.0ms
        prof.record_callback(6.0, d2);

        let summary = prof.format_summary();
        assert!(summary.contains("frames=2"));
        assert!(summary.contains("cb(sum=14.50 avg=7.25 max=8.50)ms"));
        assert!(summary.contains("lua(sum=4.00 avg=2.00 max=2.00)ms"));
        assert!(summary.contains("draw(calls=8 sum=10.50 avg=5.25 max=6.50)ms"));
        assert!(summary.contains("sprite(n=3 sum=7.00 avg=2.33 max=4.00)ms"));
        assert!(summary.contains("fill(n=1 sum=0.50 avg=0.50 max=0.50)ms"));
        assert!(summary.contains("line(n=1 sum=0.25 avg=0.25 max=0.25)ms"));
        assert!(summary.contains("text(n=1 sum=0.75 avg=0.75 max=0.75)ms"));
        assert!(summary.contains("dither(n=1 sum=1.50 avg=1.50 max=1.50)ms"));
        assert!(summary.contains("other(n=1 sum=0.50 avg=0.50 max=0.50)ms"));

        let t_reset = prof.window_start + Duration::from_millis(1100);
        assert!(prof.maybe_emit_summary(t_reset).is_some());
        assert_eq!(prof.lua_exec.count, 0);
        assert_eq!(prof.draw_frame.count, 0);
        assert_eq!(prof.draw_calls, 0);
        assert_eq!(prof.draw_kinds.total_calls(), 0);
    }
}
