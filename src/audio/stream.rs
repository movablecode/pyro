//! Background streaming decoder with a lock-free SPSC stereo `f32` ring buffer.
//!
//! Used by `music` and `ambient` channels (or any `stream = true` playback)
//! so full songs are never decoded into RAM. Supports both disk files and
//! shared in-memory `.pak` compressed byte buffers (`Arc<[u8]>`).
//!
//! The `cpal` audio callback reads from [`SpscRing`] using only atomic
//! loads/stores — **zero mutexes, zero blocking, zero heap allocation**.

use super::decoder::{open_decoder_from_arc_bytes, open_decoder_from_path};
use std::cell::UnsafeCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

/// Ring buffer capacity in stereo frames (1.0 s at 48 kHz ≈ 375 KiB).
pub const STREAM_RING_FRAMES: usize = 48_000;
/// Maximum file size allowed for streamed audio (256 MiB).
pub const MAX_STREAM_BYTES: u64 = 256 * 1024 * 1024;
/// Decode chunk size per worker iteration (stereo frames).
const DECODE_CHUNK_FRAMES: usize = 1_024;
/// Sentinel meaning "no seek requested".
const SEEK_NONE: u64 = u64::MAX;

/// Input source for a streaming decoder.
#[derive(Clone, Debug)]
pub enum StreamSource {
    Path(PathBuf),
    Bytes { label: String, data: Arc<[u8]> },
}

impl StreamSource {
    pub fn label(&self) -> String {
        match self {
            StreamSource::Path(p) => p.display().to_string(),
            StreamSource::Bytes { label, .. } => label.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct StreamConfig {
    pub source: StreamSource,
    pub loop_play: bool,
    pub loop_start_sec: Option<f64>,
    pub loop_end_sec: Option<f64>,
}

/// Bounded lock-free single-producer / single-consumer ring buffer for interleaved stereo `f32`.
///
/// Safety invariant:
/// - Only the producer thread mutates `write_pos` and writes slots in `[write_pos, read_pos + cap)`.
/// - Only the consumer thread mutates `read_pos` and reads slots in `[read_pos, write_pos)`.
pub struct SpscRing {
    buf: Box<[UnsafeCell<f32>]>,
    cap_frames: usize,
    write_pos: AtomicUsize,
    read_pos: AtomicUsize,
}

unsafe impl Send for SpscRing {}
unsafe impl Sync for SpscRing {}

impl SpscRing {
    pub fn new(cap_frames: usize) -> Self {
        let cap = cap_frames.max(1);
        let mut v = Vec::with_capacity(cap * 2);
        for _ in 0..(cap * 2) {
            v.push(UnsafeCell::new(0.0_f32));
        }
        Self {
            buf: v.into_boxed_slice(),
            cap_frames: cap,
            write_pos: AtomicUsize::new(0),
            read_pos: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub fn len_frames(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Acquire);
        w.wrapping_sub(r).min(self.cap_frames)
    }

    #[inline]
    pub fn free_frames(&self) -> usize {
        self.cap_frames.saturating_sub(self.len_frames())
    }

    /// Producer-only: push up to `src.len() / 2` interleaved stereo frames.
    pub fn push_interleaved(&self, src: &[f32]) -> usize {
        let r = self.read_pos.load(Ordering::Acquire);
        let w = self.write_pos.load(Ordering::Relaxed);
        let used = w.wrapping_sub(r);
        let free = self.cap_frames.saturating_sub(used);
        let frames = (src.len() / 2).min(free);
        for f in 0..frames {
            let slot = (w.wrapping_add(f) % self.cap_frames) * 2;
            unsafe {
                *self.buf[slot].get() = src[f * 2];
                *self.buf[slot + 1].get() = src[f * 2 + 1];
            }
        }
        if frames > 0 {
            self.write_pos.store(w.wrapping_add(frames), Ordering::Release);
        }
        frames
    }

    /// Consumer-only: pop one interleaved stereo frame, or `None` if empty.
    #[inline]
    pub fn pop_frame(&self) -> Option<(f32, f32)> {
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Relaxed);
        if w == r {
            return None;
        }
        let slot = (r % self.cap_frames) * 2;
        let pair = unsafe { (*self.buf[slot].get(), *self.buf[slot + 1].get()) };
        self.read_pos.store(r.wrapping_add(1), Ordering::Release);
        Some(pair)
    }

    /// Consumer-only: discard all currently buffered frames without blocking.
    pub fn drain_all(&self) {
        let w = self.write_pos.load(Ordering::Acquire);
        self.read_pos.store(w, Ordering::Release);
    }
}

struct StreamShared {
    ring: SpscRing,
    /// Used only by the worker thread to sleep lightly when the ring is full.
    wake_mu: Mutex<()>,
    wake: Condvar,
    stop: AtomicBool,
    eof: AtomicBool,
    errored: AtomicBool,
    /// Pending seek target frame (`SEEK_NONE` when idle).
    pending_seek: AtomicU64,
    /// Set by consumer when seeking so consumer drops stale pre-seek frames cleanly.
    flush_pending: AtomicBool,
    /// Total stereo frames consumed from this stream (in source sample rate).
    frames_consumed: AtomicU64,
    /// Total loops completed (useful for diagnostics and tests).
    loop_count: AtomicU64,
}

/// Handle held by a `Voice` on the mixer thread.
pub struct StreamHandle {
    shared: Arc<StreamShared>,
    pub sample_rate: u32,
    pub duration_sec: Option<f64>,
    /// Fractional sample cache for linear interpolation inside the mixer.
    prev: (f32, f32),
    curr: (f32, f32),
    has_curr: bool,
    frac: f64,
    _worker: Option<JoinHandle<()>>,
}

impl StreamHandle {
    /// Start a background streaming decoder for `cfg` (disk path or `.pak` `Arc<[u8]>`).
    pub fn spawn(cfg: StreamConfig) -> Result<Self, String> {
        let label = cfg.source.label();
        let mut decoder = match &cfg.source {
            StreamSource::Path(p) => open_decoder_from_path(p)?,
            StreamSource::Bytes { data, .. } => open_decoder_from_arc_bytes(Arc::clone(data))?,
        };
        let info = decoder.info();
        let sr = info.sample_rate.max(1);
        let duration_sec = info.duration_sec();

        let loop_start_frame = cfg
            .loop_start_sec
            .map(|s| (s.max(0.0) * sr as f64).round() as u64)
            .unwrap_or(0);
        let loop_end_frame = cfg
            .loop_end_sec
            .map(|s| (s.max(0.0) * sr as f64).round() as u64)
            .or(info.total_frames);

        let shared = Arc::new(StreamShared {
            ring: SpscRing::new(STREAM_RING_FRAMES),
            wake_mu: Mutex::new(()),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            errored: AtomicBool::new(false),
            pending_seek: AtomicU64::new(SEEK_NONE),
            flush_pending: AtomicBool::new(false),
            frames_consumed: AtomicU64::new(0),
            loop_count: AtomicU64::new(0),
        });

        let worker_shared = Arc::clone(&shared);
        let loop_play = cfg.loop_play;
        let handle = std::thread::Builder::new()
            .name("pyro-audio-stream".to_string())
            .spawn(move || {
                let mut chunk = vec![0.0_f32; DECODE_CHUNK_FRAMES * 2];
                let mut logical_frame: u64 = 0;

                while !worker_shared.stop.load(Ordering::Relaxed) {
                    // Handle pending seek command first so seeking is responsive even if ring is full.
                    let seek_req = worker_shared.pending_seek.swap(SEEK_NONE, Ordering::AcqRel);
                    if seek_req != SEEK_NONE {
                        let target = match info.total_frames {
                            Some(tot) => seek_req.min(tot),
                            None => seek_req,
                        };
                        match decoder.seek_frame(target) {
                            Ok(()) => {
                                logical_frame = target;
                                worker_shared.eof.store(false, Ordering::Release);
                                worker_shared.errored.store(false, Ordering::Release);
                                worker_shared
                                    .frames_consumed
                                    .store(target, Ordering::Release);
                                worker_shared.flush_pending.store(true, Ordering::Release);
                            }
                            Err(e) => {
                                eprintln!("[pyro.sound] stream seek failed ({label}): {e}");
                                worker_shared.errored.store(true, Ordering::Release);
                            }
                        }
                        continue;
                    }

                    // If consumer hasn't drained stale pre-seek samples yet, wait briefly.
                    if worker_shared.flush_pending.load(Ordering::Acquire) {
                        if let Ok(guard) = worker_shared.wake_mu.lock() {
                            let _ = worker_shared
                                .wake
                                .wait_timeout(guard, std::time::Duration::from_millis(2));
                        }
                        continue;
                    }

                    let free = worker_shared.ring.free_frames();
                    if free < DECODE_CHUNK_FRAMES {
                        if let Ok(guard) = worker_shared.wake_mu.lock() {
                            let _ = worker_shared
                                .wake
                                .wait_timeout(guard, std::time::Duration::from_millis(10));
                        }
                        continue;
                    }

                    let mut want = DECODE_CHUNK_FRAMES.min(free);
                    if let Some(end) = loop_end_frame {
                        if loop_play && logical_frame >= end {
                            if let Err(e) = decoder.seek_frame(loop_start_frame) {
                                eprintln!("[pyro.sound] stream loop seek failed ({label}): {e}");
                                worker_shared.errored.store(true, Ordering::Release);
                                worker_shared.eof.store(true, Ordering::Release);
                                break;
                            }
                            logical_frame = loop_start_frame;
                            worker_shared.loop_count.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        if logical_frame < end {
                            let rem = (end - logical_frame) as usize;
                            want = want.min(rem);
                        }
                    }

                    if want == 0 {
                        want = 1;
                    }

                    match decoder.read_stereo_f32(&mut chunk[..want * 2]) {
                        Ok(0) => {
                            if loop_play {
                                if let Err(e) = decoder.seek_frame(loop_start_frame) {
                                    eprintln!("[pyro.sound] stream loop seek failed ({label}): {e}");
                                    worker_shared.errored.store(true, Ordering::Release);
                                    worker_shared.eof.store(true, Ordering::Release);
                                    break;
                                }
                                logical_frame = loop_start_frame;
                                worker_shared.loop_count.fetch_add(1, Ordering::Relaxed);
                            } else {
                                worker_shared.eof.store(true, Ordering::Release);
                                // Stay parked briefly so a post-EOF seek can revive the stream.
                                while !worker_shared.stop.load(Ordering::Relaxed)
                                    && worker_shared.pending_seek.load(Ordering::Acquire)
                                        == SEEK_NONE
                                {
                                    if let Ok(guard) = worker_shared.wake_mu.lock() {
                                        let _ = worker_shared
                                            .wake
                                            .wait_timeout(guard, std::time::Duration::from_millis(25));
                                    }
                                    break;
                                }
                                if worker_shared.pending_seek.load(Ordering::Acquire) == SEEK_NONE {
                                    break;
                                }
                            }
                        }
                        Ok(n) => {
                            logical_frame += n as u64;
                            worker_shared.ring.push_interleaved(&chunk[..n * 2]);
                        }
                        Err(e) => {
                            eprintln!("[pyro.sound] stream decode error ({label}): {e}");
                            worker_shared.errored.store(true, Ordering::Release);
                            worker_shared.eof.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn audio stream thread: {e}"))?;

        Ok(Self {
            shared,
            sample_rate: sr,
            duration_sec,
            prev: (0.0, 0.0),
            curr: (0.0, 0.0),
            has_curr: false,
            frac: 0.0,
            _worker: Some(handle),
        })
    }

    /// Request a seek to `sec` seconds (non-blocking; processed by the decode worker).
    pub fn seek_sec(&mut self, sec: f64) -> Result<(), String> {
        if !sec.is_finite() || sec < 0.0 {
            return Err("seek position must be a non-negative finite number".to_string());
        }
        let target_sec = match self.duration_sec {
            Some(dur) => sec.min(dur),
            None => sec,
        };
        let target_frame = (target_sec * self.sample_rate as f64).round() as u64;
        self.shared.frames_consumed.store(target_frame, Ordering::Release);
        self.shared.pending_seek.store(target_frame, Ordering::Release);
        self.shared.eof.store(false, Ordering::Release);
        self.has_curr = false;
        self.frac = 0.0;
        self.shared.ring.drain_all();
        self.shared.wake.notify_all();
        Ok(())
    }

    /// Wait briefly until the ring buffer has some initial data pre-buffered
    /// (useful for deterministic tests and avoiding initial startup silence).
    pub fn wait_prebuffer(&self, min_frames: usize, timeout: std::time::Duration) {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            if self.shared.ring.len_frames() >= min_frames
                || self.shared.eof.load(Ordering::Acquire)
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Pull one interpolated stereo frame at step `src_rate / out_rate`.
    /// Completely **lock-free** on the audio callback thread.
    /// Returns `None` only when EOF has been reached and the ring buffer is empty.
    pub fn next_frame(&mut self, step: f64) -> Option<(f32, f32)> {
        if self.shared.flush_pending.swap(false, Ordering::AcqRel) {
            self.shared.ring.drain_all();
            self.has_curr = false;
            self.frac = 0.0;
            self.shared.wake.notify_one();
        }

        if !self.has_curr {
            if let Some(p) = self.shared.ring.pop_frame() {
                self.prev = p;
                self.curr = self.shared.ring.pop_frame().unwrap_or(p);
                self.has_curr = true;
                self.shared.frames_consumed.fetch_add(1, Ordering::Relaxed);
            } else if self.shared.eof.load(Ordering::Acquire) {
                return None;
            } else {
                self.shared.wake.notify_one();
                return Some((0.0, 0.0));
            }
        }

        let t = self.frac as f32;
        let out = (
            self.prev.0 * (1.0 - t) + self.curr.0 * t,
            self.prev.1 * (1.0 - t) + self.curr.1 * t,
        );

        self.frac += step;
        let mut wake = false;
        while self.frac >= 1.0 {
            self.frac -= 1.0;
            if let Some(next) = self.shared.ring.pop_frame() {
                self.prev = self.curr;
                self.curr = next;
                self.shared.frames_consumed.fetch_add(1, Ordering::Relaxed);
                if self.shared.ring.len_frames() < STREAM_RING_FRAMES / 2 {
                    wake = true;
                }
            } else if self.shared.eof.load(Ordering::Acquire) {
                self.has_curr = false;
                return Some(out);
            } else {
                // Underrun: hold last sample smoothly without panicking.
                self.frac = 0.0;
                wake = true;
                break;
            }
        }
        if wake {
            self.shared.wake.notify_one();
        }
        Some(out)
    }

    pub fn position_sec(&self) -> f64 {
        let frames = self.shared.frames_consumed.load(Ordering::Acquire);
        frames as f64 / self.sample_rate.max(1) as f64
    }

    pub fn errored(&self) -> bool {
        self.shared.errored.load(Ordering::Acquire)
    }

    pub fn loop_count(&self) -> u64 {
        self.shared.loop_count.load(Ordering::Relaxed)
    }

    /// Ring buffer byte footprint for diagnostics/tests.
    pub fn ring_buffer_bytes() -> usize {
        STREAM_RING_FRAMES * 2 * std::mem::size_of::<f32>()
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

/// Resolve a file path for streaming using the larger `MAX_STREAM_BYTES` limit.
pub fn resolve_stream_path(plugin_dir: &Path, rel_path: &str) -> Result<PathBuf, String> {
    super::resolve_sound_path_with_limit(plugin_dir, rel_path, MAX_STREAM_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_spsc_ring_push_pop_wrap_and_concurrent() {
        let ring = Arc::new(SpscRing::new(16));
        let input: Vec<f32> = (0..10).flat_map(|i| [i as f32, -(i as f32)]).collect();
        assert_eq!(ring.push_interleaved(&input), 10);
        assert_eq!(ring.len_frames(), 10);
        assert_eq!(ring.free_frames(), 6);
        assert_eq!(ring.pop_frame(), Some((0.0, 0.0)));
        assert_eq!(ring.pop_frame(), Some((1.0, -1.0)));

        // Drain & verify wrap-around
        ring.drain_all();
        assert_eq!(ring.len_frames(), 0);
        assert_eq!(ring.pop_frame(), None);

        let big = Arc::new(SpscRing::new(128));
        let total = 20_000usize;
        let prod_ring = Arc::clone(&big);
        let prod = std::thread::spawn(move || {
            let mut sent = 0usize;
            while sent < total {
                let batch = (total - sent).min(32);
                let mut tmp = Vec::with_capacity(batch * 2);
                for i in 0..batch {
                    let v = (sent + i) as f32;
                    tmp.push(v);
                    tmp.push(-v);
                }
                let n = prod_ring.push_interleaved(&tmp);
                sent += n;
                if n == 0 {
                    std::thread::yield_now();
                }
            }
        });
        let mut got = 0usize;
        while got < total {
            if let Some((l, r)) = big.pop_frame() {
                assert_eq!(l, got as f32);
                assert_eq!(r, -(got as f32));
                got += 1;
            } else {
                std::thread::yield_now();
            }
        }
        prod.join().unwrap();
        assert_eq!(got, total);
    }
}
