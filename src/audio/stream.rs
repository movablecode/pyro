//! Background streaming decoder with a bounded stereo `f32` ring buffer.
//!
//! Used by `music` and `ambient` channels (or any `stream = true` playback)
//! so full songs are never decoded into RAM. One stream holds a 1-second
//! 48 kHz stereo `f32` ring buffer (~375 KiB) plus decoder state (< 256 KiB)
//! and a 64 KiB file reader buffer (~0.7 MiB total).

use super::decoder::open_decoder_from_path;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

/// Ring buffer capacity in stereo frames (1.0 s at 48 kHz ≈ 375 KiB).
pub const STREAM_RING_FRAMES: usize = 48_000;
/// Maximum file size allowed for streamed audio (256 MiB).
pub const MAX_STREAM_BYTES: u64 = 256 * 1024 * 1024;
/// Decode chunk size per worker iteration (stereo frames).
const DECODE_CHUNK_FRAMES: usize = 1_024;

#[derive(Clone, Debug)]
pub struct StreamConfig {
    pub path: PathBuf,
    pub loop_play: bool,
    pub loop_start_sec: Option<f64>,
    pub loop_end_sec: Option<f64>,
}

struct RingBuf {
    /// Interleaved stereo samples (`len == cap_frames * 2`).
    buf: Vec<f32>,
    cap_frames: usize,
    read_frame: usize,
    write_frame: usize,
    len_frames: usize,
}

impl RingBuf {
    fn new(cap_frames: usize) -> Self {
        Self {
            buf: vec![0.0_f32; cap_frames * 2],
            cap_frames,
            read_frame: 0,
            write_frame: 0,
            len_frames: 0,
        }
    }

    fn free_frames(&self) -> usize {
        self.cap_frames.saturating_sub(self.len_frames)
    }

    fn push_interleaved(&mut self, src: &[f32]) -> usize {
        let frames = (src.len() / 2).min(self.free_frames());
        for f in 0..frames {
            let wi = self.write_frame * 2;
            self.buf[wi] = src[f * 2];
            self.buf[wi + 1] = src[f * 2 + 1];
            self.write_frame = (self.write_frame + 1) % self.cap_frames;
        }
        self.len_frames += frames;
        frames
    }

    fn pop_frame(&mut self) -> Option<(f32, f32)> {
        if self.len_frames == 0 {
            return None;
        }
        let ri = self.read_frame * 2;
        let pair = (self.buf[ri], self.buf[ri + 1]);
        self.read_frame = (self.read_frame + 1) % self.cap_frames;
        self.len_frames -= 1;
        Some(pair)
    }
}

struct StreamShared {
    ring: Mutex<RingBuf>,
    wake: Condvar,
    stop: AtomicBool,
    eof: AtomicBool,
    errored: AtomicBool,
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
    /// Start a background streaming decoder for `cfg`.
    pub fn spawn(cfg: StreamConfig) -> Result<Self, String> {
        let mut decoder = open_decoder_from_path(&cfg.path)?;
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
            ring: Mutex::new(RingBuf::new(STREAM_RING_FRAMES)),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            errored: AtomicBool::new(false),
            frames_consumed: AtomicU64::new(0),
            loop_count: AtomicU64::new(0),
        });

        let worker_shared = Arc::clone(&shared);
        let worker_path = cfg.path.clone();
        let loop_play = cfg.loop_play;
        let handle = std::thread::Builder::new()
            .name("pyro-audio-stream".to_string())
            .spawn(move || {
                let mut chunk = vec![0.0_f32; DECODE_CHUNK_FRAMES * 2];
                let mut logical_frame: u64 = 0;

                // If caller requested starting at a non-zero loop_start, seek there?
                // Normally playback starts at frame 0 (playing intro), then loops back
                // to `loop_start_frame` once `loop_end_frame` is reached.
                while !worker_shared.stop.load(Ordering::Relaxed) {
                    let free = {
                        let Ok(ring) = worker_shared.ring.lock() else {
                            break;
                        };
                        ring.free_frames()
                    };
                    if free < DECODE_CHUNK_FRAMES {
                        let Ok(guard) = worker_shared.ring.lock() else {
                            break;
                        };
                        let _ = worker_shared
                            .wake
                            .wait_timeout(guard, std::time::Duration::from_millis(15));
                        continue;
                    }

                    let mut want = DECODE_CHUNK_FRAMES.min(free);
                    if let Some(end) = loop_end_frame {
                        if loop_play && logical_frame >= end {
                            if let Err(e) = decoder.seek_frame(loop_start_frame) {
                                eprintln!(
                                    "[pyro.sound] stream loop seek failed ({}): {e}",
                                    worker_path.display()
                                );
                                worker_shared.errored.store(true, Ordering::Relaxed);
                                worker_shared.eof.store(true, Ordering::Relaxed);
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
                                    eprintln!(
                                        "[pyro.sound] stream loop seek failed ({}): {e}",
                                        worker_path.display()
                                    );
                                    worker_shared.errored.store(true, Ordering::Relaxed);
                                    worker_shared.eof.store(true, Ordering::Relaxed);
                                    break;
                                }
                                logical_frame = loop_start_frame;
                                worker_shared.loop_count.fetch_add(1, Ordering::Relaxed);
                            } else {
                                worker_shared.eof.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                        Ok(n) => {
                            logical_frame += n as u64;
                            if let Ok(mut ring) = worker_shared.ring.lock() {
                                ring.push_interleaved(&chunk[..n * 2]);
                            }
                        }
                        Err(e) => {
                            eprintln!(
                                "[pyro.sound] stream decode error ({}): {e}",
                                worker_path.display()
                            );
                            worker_shared.errored.store(true, Ordering::Relaxed);
                            worker_shared.eof.store(true, Ordering::Relaxed);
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

    /// Wait briefly until the ring buffer has some initial data pre-buffered
    /// (useful for deterministic tests and avoiding initial startup silence).
    pub fn wait_prebuffer(&self, min_frames: usize, timeout: std::time::Duration) {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            if let Ok(ring) = self.shared.ring.lock() {
                if ring.len_frames >= min_frames || self.shared.eof.load(Ordering::Relaxed) {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Pull one interpolated stereo frame at step `src_rate / out_rate`.
    /// Returns `None` only when EOF has been reached and the ring buffer is empty.
    pub fn next_frame(&mut self, step: f64) -> Option<(f32, f32)> {
        if !self.has_curr {
            if let Ok(mut ring) = self.shared.ring.try_lock() {
                if let Some(p) = ring.pop_frame() {
                    self.prev = p;
                    self.curr = ring.pop_frame().unwrap_or(p);
                    self.has_curr = true;
                    self.shared.frames_consumed.fetch_add(1, Ordering::Relaxed);
                } else if self.shared.eof.load(Ordering::Relaxed) {
                    return None;
                } else {
                    return Some((0.0, 0.0));
                }
            } else {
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
            if let Ok(mut ring) = self.shared.ring.try_lock() {
                if let Some(next) = ring.pop_frame() {
                    self.prev = self.curr;
                    self.curr = next;
                    self.shared.frames_consumed.fetch_add(1, Ordering::Relaxed);
                    if ring.len_frames < STREAM_RING_FRAMES / 2 {
                        wake = true;
                    }
                } else if self.shared.eof.load(Ordering::Relaxed) {
                    self.has_curr = false;
                    return Some(out);
                } else {
                    // Underrun: hold last sample smoothly without panicking.
                    self.frac = 0.0;
                    wake = true;
                    break;
                }
            } else {
                break;
            }
        }
        if wake {
            self.shared.wake.notify_one();
        }
        Some(out)
    }

    pub fn position_sec(&self) -> f64 {
        let frames = self.shared.frames_consumed.load(Ordering::Relaxed);
        frames as f64 / self.sample_rate.max(1) as f64
    }

    pub fn errored(&self) -> bool {
        self.shared.errored.load(Ordering::Relaxed)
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
