//! Lazy audio engine for pyro plugins (cpal + PCM16 WAV + pure-Rust Ogg Opus).
//!
//! Design goals:
//! - **Zero startup cost**: registering `pyro.sound.*` opens no device and
//!   spawns no thread. The output stream is created lazily on the first
//!   `play`/`music`/`ambient`/`voice` call.
//! - **Fail-open**: if no audio device is available, stream setup fails, or
//!   the `audio` Cargo feature is disabled, `play()` returns `Ok(false)` and
//!   the game keeps running without panicking.
//! - **Format flexibility**: PCM 16-bit WAV (8–96 kHz mono/stereo) and Ogg Opus
//!   (any sample rate/bitrate, decoded at 48 kHz mono/stereo).
//! - **Low runtime RAM**: `music`/`ambient` stream through a 1 s ring buffer
//!   (~0.7 MiB per stream); `voice` clips use a bounded LRU cache (16 MiB default).

pub mod decoder;
pub mod stream;

pub use decoder::{
    decode_clip_bytes, decode_wav, detect_format, open_decoder_from_path,
    probe_duration_from_path, AudioClip, AudioDecoder, AudioFormat,
};
pub use stream::{StreamConfig, StreamHandle, StreamSource, MAX_STREAM_BYTES};

/// Backward-compatible alias for `AudioClip`.
pub type WavClip = AudioClip;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum concurrent voices on the `sfx` channel.
pub const MAX_SFX_VOICES: usize = 8;
/// Maximum file size accepted for in-memory clip decoding (32 MiB).
pub const MAX_WAV_BYTES: u64 = 32 * 1024 * 1024;
/// Default bounded LRU cache limit for `voice` clips (16 MiB).
pub const DEFAULT_VOICE_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// Default mixer rate when no device has been opened yet.
pub const DEFAULT_MIX_RATE: u32 = 44_100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    Sfx,
    Music,
    Ambient,
    Voice,
}

impl Channel {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sfx" => Some(Self::Sfx),
            "music" => Some(Self::Music),
            "ambient" => Some(Self::Ambient),
            "voice" => Some(Self::Voice),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sfx => "sfx",
            Self::Music => "music",
            Self::Ambient => "ambient",
            Self::Voice => "voice",
        }
    }

    pub fn max_voices(self) -> usize {
        match self {
            Self::Sfx => MAX_SFX_VOICES,
            Self::Music | Self::Ambient | Self::Voice => 1,
        }
    }

    /// Default relative asset directory for auto-discovery.
    pub fn default_dir(self) -> &'static str {
        match self {
            Self::Sfx => "assets/sfx",
            Self::Music => "assets/music",
            Self::Ambient => "assets/ambient",
            Self::Voice => "assets/voice",
        }
    }

    /// Preferred file extensions for auto-discovery, in probe order.
    pub fn default_extensions(self) -> &'static [&'static str] {
        match self {
            Self::Sfx => &["wav", "opus", "ogg"],
            Self::Music | Self::Ambient | Self::Voice => &["opus", "ogg", "wav"],
        }
    }

    /// Whether this channel streams by default.
    pub fn default_stream(self) -> bool {
        matches!(self, Self::Music | Self::Ambient)
    }
}

#[derive(Clone, Debug)]
pub struct PlayOpts {
    pub volume: f32,
    pub fade_sec: f32,
    pub crossfade_sec: f32,
    pub loop_play: bool,
    pub loop_start_sec: Option<f64>,
    pub loop_end_sec: Option<f64>,
    pub stream: Option<bool>,
    pub channel: Channel,
}

impl Default for PlayOpts {
    fn default() -> Self {
        Self {
            volume: 1.0,
            fade_sec: 0.0,
            crossfade_sec: 0.0,
            loop_play: false,
            loop_start_sec: None,
            loop_end_sec: None,
            stream: None,
            channel: Channel::Sfx,
        }
    }
}

/// Statistics for the bounded `voice` LRU cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheStats {
    pub used_bytes: usize,
    pub limit_bytes: usize,
    pub entries: usize,
}

/// Reason a voice ended, delivered via [`drain_events`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    Ended,
    Stopped,
    Replaced,
    Error,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ended => "ended",
            Self::Stopped => "stopped",
            Self::Replaced => "replaced",
            Self::Error => "error",
        }
    }
}

/// Event emitted when a voice ends (natural completion, stop, replace, or error).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioEvent {
    pub plugin_id: String,
    pub sound_id: String,
    pub channel: Channel,
    pub reason: EndReason,
    pub error: Option<String>,
    pub seq: u64,
}

/// Automatic BGM ducking configuration (default `enabled = false`).
#[derive(Clone, Debug)]
pub struct DuckConfig {
    pub enabled: bool,
    pub gain: f32,
    pub attack_sec: f32,
    pub release_sec: f32,
    pub channels: Vec<Channel>,
}

impl Default for DuckConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            gain: 0.35,
            attack_sec: 0.15,
            release_sec: 0.35,
            channels: vec![Channel::Music],
        }
    }
}

/// Pure linear fade gain calculation (`[0.0, 1.0]`).
#[inline]
pub fn fade_gain(elapsed_frames: usize, total_fade_frames: usize, fading_in: bool) -> f32 {
    if total_fade_frames == 0 {
        return if fading_in { 1.0 } else { 0.0 };
    }
    let t = (elapsed_frames as f32 / total_fade_frames as f32).clamp(0.0, 1.0);
    if fading_in { t } else { 1.0 - t }
}

/// Linearly resample interleaved stereo `f32` from `src_rate` to `dst_rate`.
pub fn resample_stereo(src: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if src_rate == dst_rate || src.len() < 2 {
        return src.to_vec();
    }
    let src_frames = src.len() / 2;
    let ratio = src_rate as f64 / dst_rate as f64;
    let dst_frames = ((src_frames as f64 / ratio).round() as usize).max(1);
    let mut out = Vec::with_capacity(dst_frames * 2);
    for i in 0..dst_frames {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let i0 = idx.min(src_frames - 1);
        let i1 = (idx + 1).min(src_frames - 1);
        let l = src[i0 * 2] * (1.0 - frac) + src[i1 * 2] * frac;
        let r = src[i0 * 2 + 1] * (1.0 - frac) + src[i1 * 2 + 1] * frac;
        out.push(l);
        out.push(r);
    }
    out
}

/// Sandbox policy: resolve `rel_path` strictly inside `plugin_dir`.
pub fn resolve_sound_path(plugin_dir: &Path, rel_path: &str) -> Result<PathBuf, String> {
    resolve_sound_path_with_limit(plugin_dir, rel_path, MAX_WAV_BYTES)
}

/// Sandbox policy with configurable max file size.
pub fn resolve_sound_path_with_limit(
    plugin_dir: &Path,
    rel_path: &str,
    max_bytes: u64,
) -> Result<PathBuf, String> {
    let rel = rel_path.trim();
    if rel.is_empty() || rel.contains('\0') {
        return Err("sound path is empty or invalid".to_string());
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err("sound path must be relative to the plugin directory".to_string());
    }
    let root = std::fs::canonicalize(plugin_dir)
        .map_err(|_| "plugin directory unavailable".to_string())?;
    let canon = std::fs::canonicalize(root.join(p))
        .map_err(|_| format!("sound file not found: {rel}"))?;
    if !canon.starts_with(&root) {
        return Err("permission denied: sound path escapes plugin directory".to_string());
    }
    let meta = std::fs::metadata(&canon).map_err(|e| format!("sound unreadable: {e}"))?;
    if !meta.is_file() {
        return Err("sound path is not a regular file".to_string());
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "sound file too large (max {} MiB)",
            max_bytes >> 20
        ));
    }
    Ok(canon)
}

/// Auto-discover a sound file for `(channel, id)` under `plugin_dir`.
pub fn discover_sound_path(
    plugin_dir: &Path,
    channel: Channel,
    id: &str,
) -> Result<PathBuf, String> {
    let dir = channel.default_dir();
    let exts = channel.default_extensions();
    let max_bytes = if channel.default_stream() {
        MAX_STREAM_BYTES
    } else {
        MAX_WAV_BYTES
    };
    for ext in exts {
        let rel = format!("{dir}/{id}.{ext}");
        if let Ok(p) = resolve_sound_path_with_limit(plugin_dir, &rel, max_bytes) {
            return Ok(p);
        }
    }
    Err(format!(
        "sound file not found for {id} in {dir} (tried .{})",
        exts.join(", .")
    ))
}

enum VoiceSource {
    Clip {
        clip: Arc<AudioClip>,
        frame_pos: f64,
        loop_start: usize,
        loop_end: usize,
    },
    Stream(Box<StreamHandle>),
}

struct Voice {
    plugin_id: String,
    sound_id: String,
    channel: Channel,
    source: VoiceSource,
    step: f64,
    volume: f32,
    loop_play: bool,
    fade_in_elapsed: usize,
    fade_in_total: usize,
    fade_out_elapsed: usize,
    fade_out_total: usize,
    fading_out: bool,
    seq: u64,
}

impl Voice {
    fn source_sample_rate(&self) -> u32 {
        match &self.source {
            VoiceSource::Clip { clip, .. } => clip.sample_rate,
            VoiceSource::Stream(s) => s.sample_rate,
        }
    }

    fn position_sec(&self) -> f64 {
        match &self.source {
            VoiceSource::Clip { clip, frame_pos, .. } => {
                *frame_pos / clip.sample_rate.max(1) as f64
            }
            VoiceSource::Stream(s) => s.position_sec(),
        }
    }

    fn duration_sec(&self) -> Option<f64> {
        match &self.source {
            VoiceSource::Clip { clip, .. } => Some(clip.duration_sec()),
            VoiceSource::Stream(s) => s.duration_sec,
        }
    }

    fn errored(&self) -> bool {
        match &self.source {
            VoiceSource::Clip { .. } => false,
            VoiceSource::Stream(s) => s.errored(),
        }
    }

    fn end_event(&self, reason: EndReason) -> AudioEvent {
        AudioEvent {
            plugin_id: self.plugin_id.clone(),
            sound_id: self.sound_id.clone(),
            channel: self.channel,
            reason,
            error: if reason == EndReason::Error {
                Some("stream decode error".to_string())
            } else {
                None
            },
            seq: self.seq,
        }
    }

    fn current_gain(&self, ch_vol: f32) -> f32 {
        let fin = if self.fade_in_total > 0 {
            fade_gain(self.fade_in_elapsed, self.fade_in_total, true)
        } else {
            1.0
        };
        let fout = if self.fading_out {
            fade_gain(self.fade_out_elapsed, self.fade_out_total, false)
        } else {
            1.0
        };
        (self.volume * ch_vol * fin * fout).clamp(0.0, 2.0)
    }
}

struct CachedClip {
    clip: Arc<AudioClip>,
    is_voice: bool,
    bytes: usize,
    last_used: u64,
}

struct MixerState {
    voices: Vec<Voice>,
    channel_volumes: HashMap<Channel, f32>,
    clips: HashMap<(String, String), CachedClip>,
    /// Registered file paths for streamed or lazy-reloaded assets.
    paths: HashMap<(String, String), PathBuf>,
    /// Shared compressed bytes for streaming tracks loaded from `.pak` archives.
    pak_streams: HashMap<(String, String), Arc<[u8]>>,
    events: Vec<AudioEvent>,
    duck: DuckConfig,
    duck_env: f32,
    voice_cache_bytes: usize,
    voice_cache_limit: usize,
    cache_clock: u64,
    output_rate: u32,
    next_seq: u64,
}

impl MixerState {
    fn new() -> Self {
        let mut channel_volumes = HashMap::new();
        for ch in [Channel::Sfx, Channel::Music, Channel::Ambient, Channel::Voice] {
            channel_volumes.insert(ch, 1.0);
        }
        Self {
            voices: Vec::new(),
            channel_volumes,
            clips: HashMap::new(),
            paths: HashMap::new(),
            pak_streams: HashMap::new(),
            events: Vec::new(),
            duck: DuckConfig::default(),
            duck_env: 1.0,
            voice_cache_bytes: 0,
            voice_cache_limit: DEFAULT_VOICE_CACHE_BYTES,
            cache_clock: 1,
            output_rate: DEFAULT_MIX_RATE,
            next_seq: 1,
        }
    }

    fn channel_vol(&self, ch: Channel) -> f32 {
        let base = self.channel_volumes.get(&ch).copied().unwrap_or(1.0);
        if self.duck.enabled && self.duck.channels.contains(&ch) {
            base * self.duck_env
        } else {
            base
        }
    }

    fn step_duck_envelope(&mut self) {
        if !self.duck.enabled {
            self.duck_env = 1.0;
            return;
        }
        let voice_active = self.voices.iter().any(|v| v.channel == Channel::Voice);
        let target = if voice_active {
            self.duck.gain.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let span = (1.0 - self.duck.gain.clamp(0.0, 1.0)).max(0.001);
        let sr = self.output_rate.max(1) as f32;
        if self.duck_env > target {
            let step = if self.duck.attack_sec <= 0.0 {
                1.0
            } else {
                span / (self.duck.attack_sec * sr)
            };
            self.duck_env = (self.duck_env - step).max(target);
        } else if self.duck_env < target {
            let step = if self.duck.release_sec <= 0.0 {
                1.0
            } else {
                span / (self.duck.release_sec * sr)
            };
            self.duck_env = (self.duck_env + step).min(target);
        }
    }

    fn touch_clip(&mut self, key: &(String, String)) -> Option<Arc<AudioClip>> {
        self.cache_clock += 1;
        let clk = self.cache_clock;
        if let Some(entry) = self.clips.get_mut(key) {
            entry.last_used = clk;
            return Some(entry.clip.clone());
        }
        None
    }

    fn insert_clip(&mut self, key: (String, String), clip: Arc<AudioClip>, is_voice: bool) {
        let bytes = clip.byte_len();
        if let Some(old) = self.clips.remove(&key) {
            if old.is_voice {
                self.voice_cache_bytes = self.voice_cache_bytes.saturating_sub(old.bytes);
            }
        }
        self.cache_clock += 1;
        if is_voice {
            self.voice_cache_bytes += bytes;
        }
        self.clips.insert(
            key,
            CachedClip {
                clip,
                is_voice,
                bytes,
                last_used: self.cache_clock,
            },
        );
        self.evict_voice_cache();
    }

    fn evict_voice_cache(&mut self) {
        while self.voice_cache_bytes > self.voice_cache_limit {
            let victim = self
                .clips
                .iter()
                .filter(|(_, c)| c.is_voice)
                .min_by_key(|(_, c)| c.last_used)
                .map(|(k, _)| k.clone());
            let Some(key) = victim else {
                break;
            };
            if let Some(removed) = self.clips.remove(&key) {
                self.voice_cache_bytes = self.voice_cache_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    fn cache_stats(&self) -> CacheStats {
        let entries = self.clips.values().filter(|c| c.is_voice).count();
        CacheStats {
            used_bytes: self.voice_cache_bytes,
            limit_bytes: self.voice_cache_limit,
            entries,
        }
    }

    fn push_voice(&mut self, v: Voice) -> u64 {
        self.push_voice_with_crossfade(v, 0)
    }

    fn push_voice_with_crossfade(&mut self, mut v: Voice, crossfade_frames: usize) -> u64 {
        let cap = v.channel.max_voices();
        if cap == 1 {
            if v.channel == Channel::Music && crossfade_frames > 0 {
                // Keep at most one outgoing Music deck fading out during a 2-deck crossfade.
                let mut idx = 0;
                while idx < self.voices.len() {
                    if self.voices[idx].channel == Channel::Music {
                        if self.voices[idx].fading_out {
                            let old = self.voices.swap_remove(idx);
                            self.events.push(old.end_event(EndReason::Replaced));
                            continue;
                        } else {
                            self.voices[idx].fading_out = true;
                            self.voices[idx].fade_out_elapsed = 0;
                            self.voices[idx].fade_out_total = crossfade_frames;
                        }
                    }
                    idx += 1;
                }
            } else {
                let mut idx = 0;
                while idx < self.voices.len() {
                    if self.voices[idx].channel == v.channel {
                        let old = self.voices.swap_remove(idx);
                        self.events.push(old.end_event(EndReason::Replaced));
                    } else {
                        idx += 1;
                    }
                }
            }
        } else {
            let count = self.voices.iter().filter(|old| old.channel == v.channel).count();
            if count >= cap {
                if let Some((idx, _)) = self
                    .voices
                    .iter()
                    .enumerate()
                    .filter(|(_, old)| old.channel == v.channel)
                    .min_by_key(|(_, old)| old.seq)
                {
                    let old = self.voices.remove(idx);
                    self.events.push(old.end_event(EndReason::Replaced));
                }
            }
        }
        v.seq = self.next_seq;
        self.next_seq += 1;
        let seq = v.seq;
        v.step = v.source_sample_rate() as f64 / self.output_rate.max(1) as f64;
        self.voices.push(v);
        seq
    }

    fn render_interleaved(&mut self, out: &mut [f32], out_channels: usize) {
        for s in out.iter_mut() {
            *s = 0.0;
        }
        if out_channels == 0 || self.voices.is_empty() {
            return;
        }
        let frames = out.len() / out_channels;
        for f in 0..frames {
            self.step_duck_envelope();
            let mut mix_l = 0.0_f32;
            let mut mix_r = 0.0_f32;
            let mut i = 0;
            while i < self.voices.len() {
                let ch_vol = self.channel_vol(self.voices[i].channel);
                let v = &mut self.voices[i];
                let g = v.current_gain(ch_vol);

                let sample = match &mut v.source {
                    VoiceSource::Clip {
                        clip,
                        frame_pos,
                        loop_start,
                        loop_end,
                    } => {
                        let src_frames = clip.frames();
                        let end = (*loop_end).min(src_frames);
                        let start = (*loop_start).min(end.saturating_sub(1));
                        let span = end.saturating_sub(start);
                        if src_frames == 0 || span == 0 {
                            None
                        } else if !v.loop_play && *frame_pos >= src_frames as f64 {
                            None
                        } else {
                            if v.loop_play && *frame_pos >= end as f64 {
                                *frame_pos =
                                    start as f64 + ((*frame_pos - end as f64) % span as f64);
                            }
                            let pos = *frame_pos;
                            let i0 = (pos as usize).min(src_frames - 1);
                            let i1 = if v.loop_play && i0 + 1 >= end {
                                start
                            } else {
                                (i0 + 1).min(src_frames - 1)
                            };
                            let frac = (pos - pos.floor()) as f32;
                            let sl = clip.stereo_f32[i0 * 2] * (1.0 - frac)
                                + clip.stereo_f32[i1 * 2] * frac;
                            let sr = clip.stereo_f32[i0 * 2 + 1] * (1.0 - frac)
                                + clip.stereo_f32[i1 * 2 + 1] * frac;
                            *frame_pos += v.step;
                            if v.loop_play && *frame_pos >= end as f64 {
                                *frame_pos =
                                    start as f64 + ((*frame_pos - end as f64) % span as f64);
                            }
                            Some((sl, sr))
                        }
                    }
                    VoiceSource::Stream(handle) => handle.next_frame(v.step),
                };

                let Some((sl, sr)) = sample else {
                    let removed = self.voices.swap_remove(i);
                    let reason = if removed.errored() {
                        EndReason::Error
                    } else {
                        EndReason::Ended
                    };
                    self.events.push(removed.end_event(reason));
                    continue;
                };

                mix_l += sl * g;
                mix_r += sr * g;

                if v.fade_in_elapsed < v.fade_in_total {
                    v.fade_in_elapsed += 1;
                }
                if v.fading_out {
                    v.fade_out_elapsed += 1;
                    if v.fade_out_elapsed >= v.fade_out_total {
                        let removed = self.voices.swap_remove(i);
                        self.events.push(removed.end_event(EndReason::Stopped));
                        continue;
                    }
                }
                if !v.loop_play {
                    if let VoiceSource::Clip { clip, frame_pos, .. } = &v.source {
                        if *frame_pos >= clip.frames() as f64 {
                            let removed = self.voices.swap_remove(i);
                            self.events.push(removed.end_event(EndReason::Ended));
                            continue;
                        }
                    }
                }
                i += 1;
            }
            if out_channels == 1 {
                out[f] = ((mix_l + mix_r) * 0.5).clamp(-1.0, 1.0);
            } else {
                out[f * out_channels] = mix_l.clamp(-1.0, 1.0);
                out[f * out_channels + 1] = mix_r.clamp(-1.0, 1.0);
            }
        }
    }
}

/// Returns true when audio hardware probing/opening is disabled — always true
/// under `cargo test` (`cfg!(test)`) or when `PYRO_AUDIO_DISABLE=1|true`.
#[inline]
pub fn audio_disabled() -> bool {
    if cfg!(test) {
        return true;
    }
    std::env::var("PYRO_AUDIO_DISABLE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

struct AudioBackend {
    #[cfg(feature = "audio")]
    stream: Option<cpal::Stream>,
    tried_init: bool,
    available: bool,
}

unsafe impl Send for AudioBackend {}

impl AudioBackend {
    fn new() -> Self {
        Self {
            #[cfg(feature = "audio")]
            stream: None,
            tried_init: false,
            available: false,
        }
    }

    fn ensure_started(&mut self, mixer: &Arc<Mutex<MixerState>>) -> bool {
        if audio_disabled() {
            self.available = false;
            return false;
        }
        if self.tried_init {
            return self.available;
        }
        self.tried_init = true;
        #[cfg(feature = "audio")]
        {
            use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
            let host = cpal::default_host();
            let Some(device) = host.default_output_device() else {
                self.available = false;
                return false;
            };
            let Ok(supported) = device.default_output_config() else {
                self.available = false;
                return false;
            };
            let sample_rate = supported.sample_rate().0;
            let channels = supported.channels() as usize;
            if let Ok(mut st) = mixer.lock() {
                st.output_rate = sample_rate;
            }
            let mixer_cb = Arc::clone(mixer);
            let config: cpal::StreamConfig = supported.clone().into();
            let err_fn = |err| eprintln!("[pyro.sound] stream error: {err}");
            let stream_res = match supported.sample_format() {
                cpal::SampleFormat::F32 => device.build_output_stream(
                    &config,
                    move |data: &mut [f32], _| {
                        if let Ok(mut st) = mixer_cb.try_lock() {
                            st.render_interleaved(data, channels);
                        } else {
                            data.fill(0.0);
                        }
                    },
                    err_fn,
                    None,
                ),
                cpal::SampleFormat::I16 => {
                    let mut scratch = vec![0.0_f32; 4096];
                    device.build_output_stream(
                        &config,
                        move |data: &mut [i16], _| {
                            if scratch.len() < data.len() {
                                data.fill(0);
                                return;
                            }
                            let buf = &mut scratch[..data.len()];
                            if let Ok(mut st) = mixer_cb.try_lock() {
                                st.render_interleaved(buf, channels);
                            } else {
                                buf.fill(0.0);
                            }
                            for (dst, src) in data.iter_mut().zip(buf.iter()) {
                                *dst = (src.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                            }
                        },
                        err_fn,
                        None,
                    )
                }
                cpal::SampleFormat::U16 => {
                    let mut scratch = vec![0.0_f32; 4096];
                    device.build_output_stream(
                        &config,
                        move |data: &mut [u16], _| {
                            if scratch.len() < data.len() {
                                data.fill(u16::MAX / 2);
                                return;
                            }
                            let buf = &mut scratch[..data.len()];
                            if let Ok(mut st) = mixer_cb.try_lock() {
                                st.render_interleaved(buf, channels);
                            } else {
                                buf.fill(0.0);
                            }
                            for (dst, src) in data.iter_mut().zip(buf.iter()) {
                                *dst = ((src.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32)
                                    as u16;
                            }
                        },
                        err_fn,
                        None,
                    )
                }
                _ => return false,
            };
            if let Ok(stream) = stream_res {
                if stream.play().is_ok() {
                    self.stream = Some(stream);
                    self.available = true;
                    return true;
                }
            }
            self.available = false;
            return false;
        }
        #[cfg(not(feature = "audio"))]
        {
            let _ = mixer;
            self.available = false;
            false
        }
    }

    fn shutdown(&mut self) {
        #[cfg(feature = "audio")]
        {
            self.stream = None;
        }
        self.tried_init = false;
        self.available = false;
    }
}

struct AudioEngine {
    mixer: Arc<Mutex<MixerState>>,
    backend: Mutex<AudioBackend>,
}

fn engine() -> &'static AudioEngine {
    static ENGINE: OnceLock<AudioEngine> = OnceLock::new();
    ENGINE.get_or_init(|| AudioEngine {
        mixer: Arc::new(Mutex::new(MixerState::new())),
        backend: Mutex::new(AudioBackend::new()),
    })
}

/// Returns whether audio output is currently available.
pub fn available() -> bool {
    if audio_disabled() {
        return false;
    }
    let eng = engine();
    let Ok(backend) = eng.backend.lock() else {
        return false;
    };
    if backend.tried_init {
        return backend.available;
    }
    #[cfg(feature = "audio")]
    {
        use cpal::traits::HostTrait;
        cpal::default_host().default_output_device().is_some()
    }
    #[cfg(not(feature = "audio"))]
    {
        false
    }
}

/// Register and decode (or register for streaming) an audio file for `(plugin_id, id)`.
pub fn load(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    rel_path: &str,
) -> Result<(), String> {
    load_with_opts(plugin_id, plugin_dir, id, rel_path, None)
}

/// Register an audio file with optional explicit `stream` override.
pub fn load_with_opts(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    rel_path: &str,
    stream_override: Option<bool>,
) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err("sound id is empty".to_string());
    }
    let dir = plugin_dir.ok_or("plugin directory unavailable")?;
    let inferred_stream = stream_override.unwrap_or_else(|| {
        let lower = rel_path.to_ascii_lowercase();
        lower.contains("/music/") || lower.contains("/ambient/")
    });
    if crate::pak::is_pak_path(dir) && dir.is_file() {
        let norm = crate::pak::normalize_entry_path(rel_path)?;
        let lower = norm.to_ascii_lowercase();
        if !(lower.ends_with(".wav") || lower.ends_with(".opus") || lower.ends_with(".ogg")) {
            return Err("only .wav, .opus, and .ogg audio files are supported".to_string());
        }
        let bytes = if let Some(stack) = crate::pak::get_stack(plugin_id)
            .or_else(|| crate::pak::get_stack_for_pak_path(dir))
        {
            stack.read_bytes(&norm)?
        } else {
            let archive = crate::pak::get_registered(dir)
                .ok_or_else(|| format!("pak archive not registered: {}", dir.display()))?;
            archive.read_bytes(&norm)?
        };
        let key = (plugin_id.to_string(), id.to_string());
        if inferred_stream {
            // Keep compressed bytes in Arc<[u8]> and stream on a background thread (no full PCM decode).
            let data: Arc<[u8]> = Arc::from(bytes);
            let _dec = decoder::open_decoder_from_arc_bytes(Arc::clone(&data))?;
            let eng = engine();
            let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
            st.pak_streams.insert(key, data);
            return Ok(());
        }
        let is_voice = lower.contains("/voice/");
        let clip = Arc::new(decode_clip_bytes(&bytes)?);
        let eng = engine();
        let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
        st.insert_clip(key, clip, is_voice);
        return Ok(());
    }
    let max_bytes = if inferred_stream {
        MAX_STREAM_BYTES
    } else {
        MAX_WAV_BYTES
    };
    let canon = resolve_sound_path_with_limit(dir, rel_path, max_bytes)?;
    let key = (plugin_id.to_string(), id.to_string());

    if inferred_stream {
        // Validate format/header without loading the full PCM into RAM.
        let _dec = open_decoder_from_path(&canon)?;
        let eng = engine();
        let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
        st.paths.insert(key, canon);
        return Ok(());
    }

    let bytes = std::fs::read(&canon).map_err(|e| format!("sound read failed: {e}"))?;
    let clip = Arc::new(decode_clip_bytes(&bytes)?);
    let is_voice = rel_path.to_ascii_lowercase().contains("/voice/");
    let eng = engine();
    let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    st.paths.insert(key.clone(), canon);
    st.insert_clip(key, clip, is_voice);
    Ok(())
}

/// Unregister a previously loaded sound clip or stream path.
pub fn unload(plugin_id: &str, id: &str) -> bool {
    let eng = engine();
    let Ok(mut st) = eng.mixer.lock() else {
        return false;
    };
    st.voices
        .retain(|v| !(v.plugin_id == plugin_id && v.sound_id == id));
    let key = (plugin_id.to_string(), id.to_string());
    let removed_path = st.paths.remove(&key).is_some() || st.pak_streams.remove(&key).is_some();
    let removed_clip = if let Some(old) = st.clips.remove(&key) {
        if old.is_voice {
            st.voice_cache_bytes = st.voice_cache_bytes.saturating_sub(old.bytes);
        }
        true
    } else {
        false
    };
    removed_clip || removed_path
}

/// Return current bounded `voice` LRU cache statistics.
pub fn cache_stats() -> CacheStats {
    let eng = engine();
    let Ok(st) = eng.mixer.lock() else {
        return CacheStats {
            used_bytes: 0,
            limit_bytes: DEFAULT_VOICE_CACHE_BYTES,
            entries: 0,
        };
    };
    st.cache_stats()
}

/// Override the `voice` LRU cache byte limit (primarily for testing).
pub fn set_voice_cache_limit(limit_bytes: usize) {
    let eng = engine();
    if let Ok(mut st) = eng.mixer.lock() {
        st.voice_cache_limit = limit_bytes;
        st.evict_voice_cache();
    }
}

fn resolve_or_discover_path(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    channel: Channel,
) -> Result<PathBuf, String> {
    let key = (plugin_id.to_string(), id.to_string());
    let eng = engine();
    if let Ok(st) = eng.mixer.lock() {
        if let Some(p) = st.paths.get(&key) {
            return Ok(p.clone());
        }
    }
    let dir = plugin_dir.ok_or("plugin directory unavailable")?;
    discover_sound_path(dir, channel, id)
}

fn get_or_autoload_clip(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    channel: Channel,
) -> Result<Arc<AudioClip>, String> {
    let key = (plugin_id.to_string(), id.to_string());
    let eng = engine();
    if let Ok(mut st) = eng.mixer.lock() {
        if let Some(c) = st.touch_clip(&key) {
            return Ok(c);
        }
    }
    let path = resolve_or_discover_path(plugin_id, plugin_dir, id, channel)?;
    let bytes = std::fs::read(&path).map_err(|e| format!("sound read failed: {e}"))?;
    let clip = Arc::new(decode_clip_bytes(&bytes)?);
    let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    let is_voice = channel == Channel::Voice;
    st.paths.insert(key.clone(), path);
    st.insert_clip(key, clip.clone(), is_voice);
    Ok(clip)
}

fn start_playback_with_seq(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    opts: PlayOpts,
) -> Result<Option<u64>, String> {
    let is_pak = plugin_dir.is_some_and(|d| crate::pak::is_pak_path(d) && d.is_file());
    let use_stream = opts.stream.unwrap_or_else(|| opts.channel.default_stream());
    let pak_stream_data = if is_pak {
        let eng = engine();
        eng.mixer
            .lock()
            .ok()
            .and_then(|st| st.pak_streams.get(&(plugin_id.to_string(), id.to_string())).cloned())
    } else {
        None
    };
    let source = if let Some(data) = pak_stream_data {
        let handle = StreamHandle::spawn(StreamConfig {
            source: StreamSource::Bytes {
                label: format!("pak:{id}"),
                data,
            },
            loop_play: opts.loop_play,
            loop_start_sec: opts.loop_start_sec,
            loop_end_sec: opts.loop_end_sec,
        })?;
        VoiceSource::Stream(Box::new(handle))
    } else if use_stream && !is_pak {
        let path = resolve_or_discover_path(plugin_id, plugin_dir, id, opts.channel)?;
        let handle = StreamHandle::spawn(StreamConfig {
            source: StreamSource::Path(path),
            loop_play: opts.loop_play,
            loop_start_sec: opts.loop_start_sec,
            loop_end_sec: opts.loop_end_sec,
        })?;
        VoiceSource::Stream(Box::new(handle))
    } else {
        let clip = get_or_autoload_clip(plugin_id, plugin_dir, id, opts.channel)?;
        let sr = clip.sample_rate as f64;
        let frames = clip.frames();
        let loop_start = opts
            .loop_start_sec
            .map(|s| (s.max(0.0) * sr).round() as usize)
            .unwrap_or(0)
            .min(frames.saturating_sub(1));
        let loop_end = opts
            .loop_end_sec
            .map(|s| (s.max(0.0) * sr).round() as usize)
            .unwrap_or(frames)
            .clamp(loop_start + 1, frames);
        VoiceSource::Clip {
            clip,
            frame_pos: 0.0,
            loop_start,
            loop_end,
        }
    };

    let eng = engine();
    let started = {
        let Ok(mut backend) = eng.backend.lock() else {
            return Ok(None);
        };
        backend.ensure_started(&eng.mixer)
    };
    if !started {
        return Ok(None);
    }
    let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    let fade_frames = (opts.fade_sec.max(0.0) * st.output_rate as f32).round() as usize;
    let crossfade_frames = if opts.channel == Channel::Music {
        (opts.crossfade_sec.max(0.0) * st.output_rate as f32).round() as usize
    } else {
        0
    };
    let seq = st.push_voice_with_crossfade(
        Voice {
            plugin_id: plugin_id.to_string(),
            sound_id: id.to_string(),
            channel: opts.channel,
            source,
            step: 1.0,
            volume: opts.volume.clamp(0.0, 1.0),
            loop_play: opts.loop_play,
            fade_in_elapsed: 0,
            fade_in_total: fade_frames.max(crossfade_frames),
            fade_out_elapsed: 0,
            fade_out_total: 0,
            fading_out: false,
            seq: 0,
        },
        crossfade_frames,
    );
    Ok(Some(seq))
}

pub fn play(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    opts: PlayOpts,
) -> Result<bool, String> {
    start_playback_with_seq(plugin_id, plugin_dir, id, opts).map(|s| s.is_some())
}

pub fn play_with_seq(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    opts: PlayOpts,
) -> Result<Option<u64>, String> {
    start_playback_with_seq(plugin_id, plugin_dir, id, opts)
}

pub fn music(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    mut opts: PlayOpts,
) -> Result<bool, String> {
    opts.channel = Channel::Music;
    if opts.stream.is_none() {
        opts.stream = Some(true);
    }
    start_playback_with_seq(plugin_id, plugin_dir, id, opts).map(|s| s.is_some())
}

pub fn music_with_seq(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    mut opts: PlayOpts,
) -> Result<Option<u64>, String> {
    opts.channel = Channel::Music;
    if opts.stream.is_none() {
        opts.stream = Some(true);
    }
    start_playback_with_seq(plugin_id, plugin_dir, id, opts)
}

pub fn ambient(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    mut opts: PlayOpts,
) -> Result<bool, String> {
    opts.channel = Channel::Ambient;
    if opts.stream.is_none() {
        opts.stream = Some(true);
    }
    start_playback_with_seq(plugin_id, plugin_dir, id, opts).map(|s| s.is_some())
}

pub fn ambient_with_seq(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    mut opts: PlayOpts,
) -> Result<Option<u64>, String> {
    opts.channel = Channel::Ambient;
    if opts.stream.is_none() {
        opts.stream = Some(true);
    }
    start_playback_with_seq(plugin_id, plugin_dir, id, opts)
}

pub fn voice_with_seq(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    mut opts: PlayOpts,
) -> Result<Option<u64>, String> {
    opts.channel = Channel::Voice;
    opts.loop_play = false;
    if opts.stream.is_none() {
        opts.stream = Some(false);
    }
    start_playback_with_seq(plugin_id, plugin_dir, id, opts)
}

/// Drain pending voice-end events for safe execution on the main Lua thread.
pub fn drain_events() -> Vec<AudioEvent> {
    let eng = engine();
    let Ok(mut st) = eng.mixer.lock() else {
        return Vec::new();
    };
    std::mem::take(&mut st.events)
}

/// Configure automatic BGM ducking when `voice` is active.
pub fn set_duck(cfg: DuckConfig) -> Result<(), String> {
    if !cfg.gain.is_finite() || !cfg.attack_sec.is_finite() || !cfg.release_sec.is_finite() {
        return Err("duck parameters must be finite numbers".to_string());
    }
    if cfg.attack_sec < 0.0 || cfg.release_sec < 0.0 {
        return Err("duck attack/release must be non-negative".to_string());
    }
    let eng = engine();
    let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    let enabled = cfg.enabled;
    st.duck = DuckConfig {
        enabled: cfg.enabled,
        gain: cfg.gain.clamp(0.0, 1.0),
        attack_sec: cfg.attack_sec,
        release_sec: cfg.release_sec,
        channels: if cfg.channels.is_empty() {
            vec![Channel::Music]
        } else {
            cfg.channels
        },
    };
    if !enabled {
        st.duck_env = 1.0;
    }
    Ok(())
}

/// Query current ducking configuration.
pub fn get_duck() -> DuckConfig {
    let eng = engine();
    eng.mixer
        .lock()
        .map(|st| st.duck.clone())
        .unwrap_or_default()
}

/// Return duration in seconds for an active channel, cached clip, or discoverable file.
pub fn duration(plugin_id: &str, plugin_dir: Option<&Path>, id_or_channel: &str) -> Option<f64> {
    let ch = Channel::parse(id_or_channel);
    let eng = engine();
    if let Ok(st) = eng.mixer.lock() {
        if let Some(c) = ch {
            if let Some(v) = st
                .voices
                .iter()
                .rev()
                .find(|v| v.plugin_id == plugin_id && v.channel == c)
            {
                return v.duration_sec();
            }
        }
        if let Some(c) = st.clips.get(&(plugin_id.to_string(), id_or_channel.to_string())) {
            return Some(c.clip.duration_sec());
        }
        if let Some(p) = st.paths.get(&(plugin_id.to_string(), id_or_channel.to_string())) {
            return probe_duration_from_path(p);
        }
    }
    let dir = plugin_dir?;
    for c in [Channel::Voice, Channel::Music, Channel::Ambient, Channel::Sfx] {
        if let Ok(p) = discover_sound_path(dir, c, id_or_channel) {
            return probe_duration_from_path(&p);
        }
    }
    None
}

/// Return current playback position in seconds for a channel or sound id.
pub fn position(plugin_id: &str, channel_or_id: &str) -> Option<f64> {
    let ch = Channel::parse(channel_or_id);
    let eng = engine();
    let st = eng.mixer.lock().ok()?;
    let v = st.voices.iter().rev().find(|v| {
        v.plugin_id == plugin_id
            && match ch {
                Some(c) => v.channel == c,
                None => v.sound_id == channel_or_id,
            }
    })?;
    Some(v.position_sec())
}

/// Return whether a voice is currently active on the given channel or sound id.
pub fn is_playing(plugin_id: &str, channel_or_id: &str) -> bool {
    let ch = Channel::parse(channel_or_id);
    let eng = engine();
    let Ok(st) = eng.mixer.lock() else {
        return false;
    };
    st.voices.iter().any(|v| {
        v.plugin_id == plugin_id
            && match ch {
                Some(c) => v.channel == c,
                None => v.sound_id == channel_or_id,
            }
    })
}

/// Seek an active voice (by channel name or sound id) to `sec` seconds.
pub fn seek(plugin_id: &str, channel_or_id: &str, sec: f64) -> Result<(), String> {
    if !sec.is_finite() || sec < 0.0 {
        return Err("seek position must be a non-negative finite number".to_string());
    }
    let ch = Channel::parse(channel_or_id);
    let eng = engine();
    let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    let Some(v) = st.voices.iter_mut().rev().find(|v| {
        v.plugin_id == plugin_id
            && match ch {
                Some(c) => v.channel == c,
                None => v.sound_id == channel_or_id,
            }
    }) else {
        return Err(format!("no active voice for seek: {channel_or_id}"));
    };
    match &mut v.source {
        VoiceSource::Stream(h) => h.seek_sec(sec),
        VoiceSource::Clip {
            clip,
            frame_pos,
            ..
        } => {
            let max_frame = clip.frames().saturating_sub(1) as f64;
            *frame_pos = (sec * clip.sample_rate as f64).clamp(0.0, max_frame);
            Ok(())
        }
    }
}

/// Stop voices by channel name (`"sfx" | "music" | "ambient" | "voice"`) or sound id.
pub fn stop(plugin_id: &str, which: &str) {
    let eng = engine();
    let Ok(mut st) = eng.mixer.lock() else {
        return;
    };
    let ch = Channel::parse(which);
    let mut i = 0;
    while i < st.voices.len() {
        let matched = st.voices[i].plugin_id == plugin_id
            && match ch {
                Some(c) => st.voices[i].channel == c,
                None => st.voices[i].sound_id == which,
            };
        if matched {
            let removed = st.voices.swap_remove(i);
            st.events.push(removed.end_event(EndReason::Stopped));
        } else {
            i += 1;
        }
    }
}

/// Set master volume (`0.0..=1.0`) for a channel.
pub fn set_volume(which: &str, vol: f32) -> Result<(), String> {
    let ch = Channel::parse(which)
        .ok_or_else(|| format!("unknown audio channel: {which:?} (use sfx, music, ambient, voice)"))?;
    if !vol.is_finite() {
        return Err("volume must be finite".to_string());
    }
    let eng = engine();
    let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    st.channel_volumes.insert(ch, vol.clamp(0.0, 1.0));
    Ok(())
}

/// Stop all voices and drop all cached clips owned by `plugin_id`.
pub fn release_plugin(plugin_id: &str) {
    let eng = engine();
    let should_shutdown = {
        let Ok(mut st) = eng.mixer.lock() else {
            return;
        };
        st.voices.retain(|v| v.plugin_id != plugin_id);
        let removed_voice_bytes: usize = st
            .clips
            .iter()
            .filter(|((pid, _), c)| pid == plugin_id && c.is_voice)
            .map(|(_, c)| c.bytes)
            .sum();
        st.voice_cache_bytes = st.voice_cache_bytes.saturating_sub(removed_voice_bytes);
        st.clips.retain(|(pid, _), _| pid != plugin_id);
        st.paths.retain(|(pid, _), _| pid != plugin_id);
        st.pak_streams.retain(|(pid, _), _| pid != plugin_id);
        st.voices.is_empty() && st.clips.is_empty() && st.paths.is_empty() && st.pak_streams.is_empty()
    };
    if should_shutdown {
        if let Ok(mut backend) = eng.backend.lock() {
            backend.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pcm16_wav(rate: u32, channels: u16, frames: usize) -> Vec<u8> {
        let byte_rate = rate * channels as u32 * 2;
        let block_align = channels * 2;
        let data_len = (frames * channels as usize * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..(frames * channels as usize) {
            let s = ((i as f32 * 0.1).sin() * 16000.0) as i16;
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    #[test]
    fn wav_decode_arbitrary_rates_including_24k() {
        for rate in [8_000u32, 16_000, 22_050, 24_000, 44_100, 48_000, 96_000] {
            for ch in [1u16, 2u16] {
                let bytes = make_pcm16_wav(rate, ch, 64);
                let clip = decode_wav(&bytes).expect("valid PCM16 WAV must decode");
                assert_eq!(clip.sample_rate, rate);
                assert_eq!(clip.channels, ch);
                assert_eq!(clip.frames(), 64);
            }
        }
    }

    #[test]
    fn wav_decode_rejects_invalid_and_unsupported() {
        assert!(decode_wav(b"not a wav").is_err());
        assert!(decode_wav(&make_pcm16_wav(4_000, 1, 32)).is_err());
        assert!(decode_wav(&make_pcm16_wav(192_000, 1, 32)).is_err());
        assert!(decode_wav(&make_pcm16_wav(44_100, 4, 32)).is_err());
        let mut float_wav = make_pcm16_wav(44_100, 1, 16);
        float_wav[20] = 3;
        assert!(decode_wav(&float_wav).is_err());
        let mut bits8 = make_pcm16_wav(44_100, 1, 16);
        bits8[34] = 8;
        assert!(decode_wav(&bits8).is_err());
        assert!(decode_wav(&make_pcm16_wav(44_100, 1, 0)).is_err());
    }

    #[test]
    fn channel_parse_fade_and_resample() {
        assert_eq!(Channel::parse("sfx"), Some(Channel::Sfx));
        assert_eq!(Channel::parse("MUSIC"), Some(Channel::Music));
        assert_eq!(Channel::parse("ambient"), Some(Channel::Ambient));
        assert_eq!(Channel::parse("voice"), Some(Channel::Voice));
        assert_eq!(Channel::parse("unknown"), None);

        assert_eq!(fade_gain(0, 100, true), 0.0);
        assert!((fade_gain(50, 100, true) - 0.5).abs() < 1e-5);
        assert_eq!(fade_gain(100, 100, true), 1.0);
        assert_eq!(fade_gain(0, 100, false), 1.0);
        assert!((fade_gain(50, 100, false) - 0.5).abs() < 1e-5);
        assert_eq!(fade_gain(100, 100, false), 0.0);

        let src = vec![0.0_f32, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0];
        assert_eq!(resample_stereo(&src, 22_050, 44_100).len() / 2, 8);
        assert_eq!(resample_stereo(&src, 24_000, 48_000).len() / 2, 8);
        assert_eq!(resample_stereo(&src, 24_000, 44_100).len() / 2, 7);
    }

    #[test]
    fn discover_sound_path_checks_channel_dirs_and_exts() {
        let dir = std::env::temp_dir().join(format!(
            "pyro_audio_discover_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets/music")).unwrap();
        std::fs::create_dir_all(dir.join("assets/voice")).unwrap();
        std::fs::create_dir_all(dir.join("assets/sfx")).unwrap();
        std::fs::write(dir.join("assets/music/theme.opus"), b"OggS").unwrap();
        std::fs::write(dir.join("assets/voice/line1.ogg"), b"OggS").unwrap();
        std::fs::write(dir.join("assets/sfx/click.wav"), make_pcm16_wav(24_000, 1, 32)).unwrap();

        assert!(discover_sound_path(&dir, Channel::Music, "theme")
            .unwrap()
            .ends_with("theme.opus"));
        assert!(discover_sound_path(&dir, Channel::Voice, "line1")
            .unwrap()
            .ends_with("line1.ogg"));
        assert!(discover_sound_path(&dir, Channel::Sfx, "click")
            .unwrap()
            .ends_with("click.wav"));
        assert!(discover_sound_path(&dir, Channel::Music, "missing").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_lru_cache_enforces_byte_limit() {
        // AT-7: 1 MiB cap, insert five 512 KiB voice clips -> only latest 2 stay.
        let mut st = MixerState::new();
        st.voice_cache_limit = 1024 * 1024;
        let frames_512k = (512 * 1024) / (2 * 4);
        for i in 0..5 {
            let clip = Arc::new(AudioClip {
                sample_rate: 48_000,
                channels: 1,
                stereo_f32: vec![0.0_f32; frames_512k * 2],
            });
            st.insert_clip(("plug".into(), format!("v{i}")), clip, true);
        }
        let stats = st.cache_stats();
        assert!(
            stats.used_bytes <= 1024 * 1024,
            "cache exceeded 1 MiB: {}",
            stats.used_bytes
        );
        assert_eq!(stats.entries, 2);
        assert!(!st.clips.contains_key(&("plug".into(), "v0".into())));
        assert!(!st.clips.contains_key(&("plug".into(), "v1".into())));
        assert!(!st.clips.contains_key(&("plug".into(), "v2".into())));
        assert!(st.clips.contains_key(&("plug".into(), "v3".into())));
        assert!(st.clips.contains_key(&("plug".into(), "v4".into())));
    }

    #[cfg(feature = "audio-opus")]
    #[test]
    fn opus_decoder_trait_and_magic_detection() {
        let p = Path::new("/models/work/pyro/samples-opus/voice_17k_24k_mono.opus");
        if !p.exists() {
            return;
        }
        let bytes = std::fs::read(p).unwrap();
        assert_eq!(detect_format(&bytes[..64]), AudioFormat::Opus);
        assert_eq!(detect_format(&make_pcm16_wav(24_000, 1, 16)), AudioFormat::Wav);
        assert_eq!(detect_format(b"garbage"), AudioFormat::Unknown);

        let dec = open_decoder_from_path(p).expect("open opus");
        let info = dec.info();
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.channels, 1);
        let dur = info.duration_sec().expect("duration");
        assert!((dur - 3.0).abs() <= 0.05, "dur={dur}");

        let clip = decode_clip_bytes(&bytes).expect("decode clip");
        assert_eq!(clip.sample_rate, 48_000);
        assert!((clip.duration_sec() - 3.0).abs() <= 0.05);
    }

    #[cfg(feature = "audio-opus")]
    #[test]
    fn stream_ring_buffer_and_seamless_loop_opus() {
        // AT-3 & AT-4 check: bounded ring buffer (~375 KiB) + seamless Opus loop.
        assert!(StreamHandle::ring_buffer_bytes() <= 512 * 1024);
        let p = Path::new("/models/work/pyro/samples-opus/music_24k_24k_mono.opus");
        if !p.exists() {
            return;
        }
        let mut handle = StreamHandle::spawn(StreamConfig {
            source: StreamSource::Path(p.to_path_buf()),
            loop_play: true,
            loop_start_sec: Some(2.0),
            loop_end_sec: Some(2.5),
        })
        .expect("spawn stream");
        handle.wait_prebuffer(4_000, std::time::Duration::from_secs(3));

        // Consume in 20 ms chunks, sleeping briefly so the background decoder keeps pace.
        let mut pulled = 0usize;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while handle.loop_count() < 3 && std::time::Instant::now() < deadline {
            for _ in 0..960 {
                let (l, r) = handle.next_frame(1.0).expect("looping stream must not end");
                assert!(l.is_finite() && r.is_finite());
                pulled += 1;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            handle.loop_count() >= 3,
            "expected >= 3 loops, got {} (pulled={pulled})",
            handle.loop_count()
        );
        assert!(!handle.errored());
    }

    #[test]
    fn mixer_enforces_sfx_cap_and_channel_volume() {
        let clip = Arc::new(decode_wav(&make_pcm16_wav(44_100, 2, 256)).unwrap());
        let mut st = MixerState::new();
        for i in 0..12 {
            st.push_voice(Voice {
                plugin_id: "p".into(),
                sound_id: format!("s{i}"),
                channel: Channel::Sfx,
                source: VoiceSource::Clip {
                    clip: clip.clone(),
                    frame_pos: 0.0,
                    loop_start: 0,
                    loop_end: clip.frames(),
                },
                step: 1.0,
                volume: 0.5,
                loop_play: false,
                fade_in_elapsed: 0,
                fade_in_total: 0,
                fade_out_elapsed: 0,
                fade_out_total: 0,
                fading_out: false,
                seq: 0,
            });
        }
        let sfx_count = st.voices.iter().filter(|v| v.channel == Channel::Sfx).count();
        assert_eq!(sfx_count, MAX_SFX_VOICES);
        assert!(!st.voices.iter().any(|v| v.sound_id == "s0"));
        assert!(st.voices.iter().any(|v| v.sound_id == "s11"));

        let mut buf = vec![0.0_f32; 32];
        st.channel_volumes.insert(Channel::Sfx, 0.0);
        st.render_interleaved(&mut buf, 2);
        assert!(buf.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn sandbox_path_and_fail_open_play() {
        let dir = std::env::temp_dir().join(format!(
            "pyro_audio_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sfx = dir.join("assets").join("sfx");
        std::fs::create_dir_all(&sfx).unwrap();
        let wav = sfx.join("beep.wav");
        std::fs::write(&wav, make_pcm16_wav(24_000, 1, 128)).unwrap();

        assert!(resolve_sound_path(&dir, "assets/sfx/beep.wav").is_ok());
        assert!(resolve_sound_path(&dir, "../etc/passwd").is_err());
        assert!(resolve_sound_path(&dir, "/etc/passwd").is_err());

        let res = play("test_audio_plug", Some(&dir), "beep", PlayOpts::default());
        assert!(res.is_ok(), "play must not error on valid 24kHz WAV: {res:?}");
        release_plugin("test_audio_plug");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn voice_events_ended_replaced_and_stopped() {
        // AT-5: ended / replaced / stopped events queued cleanly without Lua thread access.
        let clip = Arc::new(decode_wav(&make_pcm16_wav(44_100, 1, 64)).unwrap());
        let mut st = MixerState::new();
        st.output_rate = 44_100;

        let make_v = |id: &str| Voice {
            plugin_id: "p".into(),
            sound_id: id.into(),
            channel: Channel::Voice,
            source: VoiceSource::Clip {
                clip: clip.clone(),
                frame_pos: 0.0,
                loop_start: 0,
                loop_end: clip.frames(),
            },
            step: 1.0,
            volume: 1.0,
            loop_play: false,
            fade_in_elapsed: 0,
            fade_in_total: 0,
            fade_out_elapsed: 0,
            fade_out_total: 0,
            fading_out: false,
            seq: 0,
        };

        // 1. Push v1 then replace with v2 -> Replaced event for v1.
        st.push_voice(make_v("v1"));
        st.push_voice(make_v("v2"));
        assert_eq!(st.events.len(), 1);
        assert_eq!(st.events[0].sound_id, "v1");
        assert_eq!(st.events[0].reason, EndReason::Replaced);
        st.events.clear();

        // 2. Render past v2 length -> Ended event for v2.
        let mut buf = vec![0.0_f32; 256];
        st.render_interleaved(&mut buf, 2);
        assert_eq!(st.events.len(), 1);
        assert_eq!(st.events[0].sound_id, "v2");
        assert_eq!(st.events[0].reason, EndReason::Ended);
        st.events.clear();

        // 3. Push v3 then remove manually as stop -> Stopped event.
        st.push_voice(make_v("v3"));
        let removed = st.voices.swap_remove(0);
        st.events.push(removed.end_event(EndReason::Stopped));
        assert_eq!(st.events.len(), 1);
        assert_eq!(st.events[0].sound_id, "v3");
        assert_eq!(st.events[0].reason, EndReason::Stopped);
    }

    #[test]
    fn music_ducking_ramps_attack_and_release() {
        // AT-6: duck { enabled=true, gain=0.35, attack=0.15, release=0.35 }.
        let music_clip = Arc::new(decode_wav(&make_pcm16_wav(10_000, 1, 20_000)).unwrap());
        let voice_clip = Arc::new(decode_wav(&make_pcm16_wav(10_000, 1, 20_000)).unwrap());
        let mut st = MixerState::new();
        st.output_rate = 10_000;
        assert!(!st.duck.enabled, "duck must default OFF");
        st.duck = DuckConfig {
            enabled: true,
            gain: 0.35,
            attack_sec: 0.15,
            release_sec: 0.35,
            channels: vec![Channel::Music],
        };

        st.push_voice(Voice {
            plugin_id: "p".into(),
            sound_id: "bgm".into(),
            channel: Channel::Music,
            source: VoiceSource::Clip {
                clip: music_clip.clone(),
                frame_pos: 0.0,
                loop_start: 0,
                loop_end: music_clip.frames(),
            },
            step: 1.0,
            volume: 1.0,
            loop_play: true,
            fade_in_elapsed: 0,
            fade_in_total: 0,
            fade_out_elapsed: 0,
            fade_out_total: 0,
            fading_out: false,
            seq: 0,
        });
        st.push_voice(Voice {
            plugin_id: "p".into(),
            sound_id: "line".into(),
            channel: Channel::Voice,
            source: VoiceSource::Clip {
                clip: voice_clip.clone(),
                frame_pos: 0.0,
                loop_start: 0,
                loop_end: voice_clip.frames(),
            },
            step: 1.0,
            volume: 1.0,
            loop_play: false,
            fade_in_elapsed: 0,
            fade_in_total: 0,
            fade_out_elapsed: 0,
            fade_out_total: 0,
            fading_out: false,
            seq: 0,
        });

        // Render 0.2s (2000 frames @ 10kHz): duck_env should have reached 0.35.
        let mut buf = vec![0.0_f32; 4000];
        st.render_interleaved(&mut buf, 2);
        assert!(
            (st.duck_env - 0.35).abs() < 1e-3,
            "expected duck_env ~0.35, got {}",
            st.duck_env
        );

        // Remove voice, render 0.4s (4000 frames @ 10kHz): duck_env should return to 1.0.
        st.voices.retain(|v| v.channel != Channel::Voice);
        let mut buf2 = vec![0.0_f32; 8000];
        st.render_interleaved(&mut buf2, 2);
        assert!(
            (st.duck_env - 1.0).abs() < 1e-3,
            "expected duck_env ~1.0, got {}",
            st.duck_env
        );
    }

    #[test]
    fn decodes_generated_wav_fixtures() {
        let root = Path::new("tests/fixtures/audio");
        if !root.exists() {
            return;
        }
        let expected = [
            ("mono_22050.wav", 22_050u32, 1u16),
            ("mono_44100.wav", 44_100, 1),
            ("mono_48000.wav", 48_000, 1),
            ("stereo_22050.wav", 22_050, 2),
            ("stereo_44100.wav", 44_100, 2),
            ("stereo_48000.wav", 48_000, 2),
        ];
        for (name, rate, ch) in expected {
            let bytes = std::fs::read(root.join(name)).expect(name);
            let clip = decode_wav(&bytes).expect(name);
            assert_eq!(clip.sample_rate, rate, "{name}");
            assert_eq!(clip.channels, ch, "{name}");
            assert!(clip.frames() > 0, "{name}");
        }
    }

    #[test]
    fn test_stream_seek_wav_and_arc_bytes() {
        let wav_bytes = make_pcm16_wav(48_000, 2, 48_000 * 3); // 3.0s stereo
        let data: Arc<[u8]> = Arc::from(wav_bytes);
        let mut handle = StreamHandle::spawn(StreamConfig {
            source: StreamSource::Bytes {
                label: "pak:test_music.wav".to_string(),
                data,
            },
            loop_play: true,
            loop_start_sec: None,
            loop_end_sec: None,
        })
        .expect("spawn Arc<[u8]> wav stream");
        handle.wait_prebuffer(2_048, std::time::Duration::from_secs(3));
        handle.seek_sec(1.5).expect("seek_sec");
        handle.wait_prebuffer(1_024, std::time::Duration::from_secs(3));
        assert!(
            (handle.position_sec() - 1.5).abs() < 0.1,
            "unexpected position after seek: {}",
            handle.position_sec()
        );
        for _ in 0..256 {
            let (l, r) = handle.next_frame(1.0).expect("stream after seek");
            assert!(l.is_finite() && r.is_finite());
        }
        assert!(!handle.errored());
    }

    #[cfg(feature = "audio-opus")]
    #[test]
    fn test_stream_seek_and_pak_arc_bytes_opus() {
        let p = Path::new("/models/work/pyro/samples-opus/music_24k_24k_mono.opus");
        if !p.exists() {
            return;
        }
        let data: Arc<[u8]> = Arc::from(std::fs::read(p).expect("read opus sample"));
        let mut handle = StreamHandle::spawn(StreamConfig {
            source: StreamSource::Bytes {
                label: "pak:test_music.opus".to_string(),
                data,
            },
            loop_play: true,
            loop_start_sec: None,
            loop_end_sec: None,
        })
        .expect("spawn Arc<[u8]> opus stream");
        handle.wait_prebuffer(2_048, std::time::Duration::from_secs(3));
        handle.seek_sec(2.0).expect("seek_sec");
        handle.wait_prebuffer(1_024, std::time::Duration::from_secs(3));
        assert!(
            (handle.position_sec() - 2.0).abs() < 0.25,
            "unexpected opus position after seek: {}",
            handle.position_sec()
        );
        for _ in 0..512 {
            let (l, r) = handle.next_frame(1.0).expect("opus stream after seek");
            assert!(l.is_finite() && r.is_finite());
        }
        assert!(!handle.errored());
    }
}
