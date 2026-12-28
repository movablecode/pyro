//! Lazy audio engine for pyro plugins (cpal + built-in PCM16 WAV decoder).
//!
//! Design goals:
//! - **Zero startup cost**: registering `pyro.sound.*` opens no device and
//!   spawns no thread. The output stream is created lazily on the first
//!   `play`/`music`/`ambient` call.
//! - **Fail-open**: if no audio device is available, stream setup fails, or
//!   the `audio` Cargo feature is disabled, `play()` returns `Ok(false)` and
//!   the game keeps running without panicking.
//! - **Minimal scope**: PCM 16-bit mono/stereo WAV at 22050/44100/48000 Hz,
//!   4 channels (`music`:1, `ambient`:1, `sfx`:8, `voice`:1), fade-in/out.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum concurrent voices on the `sfx` channel.
pub const MAX_SFX_VOICES: usize = 8;
/// Supported WAV sample rates.
pub const SUPPORTED_RATES: [u32; 3] = [22_050, 44_100, 48_000];
/// Maximum WAV file size accepted by `load` (32 MiB).
pub const MAX_WAV_BYTES: u64 = 32 * 1024 * 1024;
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

    pub fn max_voices(self) -> usize {
        match self {
            Self::Sfx => MAX_SFX_VOICES,
            Self::Music | Self::Ambient | Self::Voice => 1,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlayOpts {
    pub volume: f32,
    pub fade_sec: f32,
    pub loop_play: bool,
    pub channel: Channel,
}

impl Default for PlayOpts {
    fn default() -> Self {
        Self {
            volume: 1.0,
            fade_sec: 0.0,
            loop_play: false,
            channel: Channel::Sfx,
        }
    }
}

/// Decoded PCM16 WAV converted to interleaved stereo `f32` (`[-1.0, 1.0]`).
#[derive(Clone, Debug)]
pub struct WavClip {
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved stereo samples (`len == frames * 2`).
    pub stereo_f32: Vec<f32>,
}

impl WavClip {
    pub fn frames(&self) -> usize {
        self.stereo_f32.len() / 2
    }
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, String> {
    let b = bytes.get(off..off + 2).ok_or("WAV truncated")?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let b = bytes.get(off..off + 4).ok_or("WAV truncated")?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Decode a PCM 16-bit mono/stereo WAV at 22050, 44100, or 48000 Hz into
/// interleaved stereo `f32` samples.
pub fn decode_wav(bytes: &[u8]) -> Result<WavClip, String> {
    if bytes.len() < 12 {
        return Err("WAV too short".to_string());
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".to_string());
    }

    let mut fmt_ok = false;
    let mut audio_format = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut data_slice: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = read_u32_le(bytes, pos + 4)? as usize;
        pos += 8;
        let end = pos.checked_add(size).ok_or("WAV chunk overflow")?;
        if end > bytes.len() {
            return Err("WAV chunk truncated".to_string());
        }
        let chunk = &bytes[pos..end];
        if id == b"fmt " {
            if chunk.len() < 16 {
                return Err("WAV fmt chunk too short".to_string());
            }
            audio_format = read_u16_le(chunk, 0)?;
            channels = read_u16_le(chunk, 2)?;
            sample_rate = read_u32_le(chunk, 4)?;
            bits_per_sample = read_u16_le(chunk, 14)?;
            fmt_ok = true;
        } else if id == b"data" {
            data_slice = Some(chunk);
        }
        // Chunks are padded to even byte boundaries.
        pos = end + (size & 1);
    }

    if !fmt_ok {
        return Err("WAV missing fmt chunk".to_string());
    }
    if audio_format != 1 {
        return Err(format!("unsupported WAV format {audio_format} (only PCM=1 supported)"));
    }
    if bits_per_sample != 16 {
        return Err(format!("unsupported WAV bit depth {bits_per_sample} (only 16-bit supported)"));
    }
    if channels != 1 && channels != 2 {
        return Err(format!("unsupported WAV channel count {channels} (only mono/stereo supported)"));
    }
    if !SUPPORTED_RATES.contains(&sample_rate) {
        return Err(format!(
            "unsupported WAV sample rate {sample_rate} (supported: 22050, 44100, 48000)"
        ));
    }
    let raw = data_slice.ok_or("WAV missing data chunk")?;
    let frame_bytes = channels as usize * 2;
    let frames = raw.len() / frame_bytes;
    if frames == 0 {
        return Err("WAV has zero audio frames".to_string());
    }

    let mut stereo_f32 = Vec::with_capacity(frames * 2);
    for f in 0..frames {
        let base = f * frame_bytes;
        let l = i16::from_le_bytes([raw[base], raw[base + 1]]) as f32 / 32768.0;
        let r = if channels == 2 {
            i16::from_le_bytes([raw[base + 2], raw[base + 3]]) as f32 / 32768.0
        } else {
            l
        };
        stereo_f32.push(l);
        stereo_f32.push(r);
    }

    Ok(WavClip {
        sample_rate,
        channels,
        stereo_f32,
    })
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
    if meta.len() > MAX_WAV_BYTES {
        return Err(format!("sound file too large (max {} MiB)", MAX_WAV_BYTES >> 20));
    }
    Ok(canon)
}

#[derive(Clone)]
struct Voice {
    plugin_id: String,
    sound_id: String,
    channel: Channel,
    clip: Arc<WavClip>,
    frame_pos: f64,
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

struct MixerState {
    voices: Vec<Voice>,
    channel_volumes: HashMap<Channel, f32>,
    clips: HashMap<(String, String), Arc<WavClip>>,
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
            output_rate: DEFAULT_MIX_RATE,
            next_seq: 1,
        }
    }

    fn channel_vol(&self, ch: Channel) -> f32 {
        self.channel_volumes.get(&ch).copied().unwrap_or(1.0)
    }

    fn push_voice(&mut self, mut v: Voice) {
        let cap = v.channel.max_voices();
        if cap == 1 {
            self.voices.retain(|old| old.channel != v.channel);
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
                    self.voices.remove(idx);
                }
            }
        }
        v.seq = self.next_seq;
        self.next_seq += 1;
        v.step = v.clip.sample_rate as f64 / self.output_rate.max(1) as f64;
        self.voices.push(v);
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
            let mut mix_l = 0.0_f32;
            let mut mix_r = 0.0_f32;
            let mut i = 0;
            while i < self.voices.len() {
                let ch_vol = self.channel_vol(self.voices[i].channel);
                let v = &mut self.voices[i];
                let src_frames = v.clip.frames();
                if src_frames == 0 {
                    self.voices.swap_remove(i);
                    continue;
                }
                let idx = v.frame_pos as usize;
                if idx >= src_frames {
                    if v.loop_play {
                        v.frame_pos %= src_frames as f64;
                    } else {
                        self.voices.swap_remove(i);
                        continue;
                    }
                }
                let g = v.current_gain(ch_vol);
                let pos = v.frame_pos;
                let i0 = (pos as usize).min(src_frames - 1);
                let i1 = if v.loop_play {
                    (i0 + 1) % src_frames
                } else {
                    (i0 + 1).min(src_frames - 1)
                };
                let frac = (pos - pos.floor()) as f32;
                let sl = v.clip.stereo_f32[i0 * 2] * (1.0 - frac) + v.clip.stereo_f32[i1 * 2] * frac;
                let sr = v.clip.stereo_f32[i0 * 2 + 1] * (1.0 - frac) + v.clip.stereo_f32[i1 * 2 + 1] * frac;
                mix_l += sl * g;
                mix_r += sr * g;

                v.frame_pos += v.step;
                if v.fade_in_elapsed < v.fade_in_total {
                    v.fade_in_elapsed += 1;
                }
                if v.fading_out {
                    v.fade_out_elapsed += 1;
                    if v.fade_out_elapsed >= v.fade_out_total {
                        self.voices.swap_remove(i);
                        continue;
                    }
                }
                if v.loop_play && v.frame_pos >= src_frames as f64 {
                    v.frame_pos %= src_frames as f64;
                } else if !v.loop_play && v.frame_pos >= src_frames as f64 {
                    self.voices.swap_remove(i);
                    continue;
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
/// Prevents headless CI runners (WASAPI/ALSA) from crashing during device init.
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

// `cpal::Stream` is kept behind a Mutex on the global singleton; we only drop
// or create it under that lock.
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
                        if let Ok(mut st) = mixer_cb.lock() {
                            st.render_interleaved(data, channels);
                        }
                    },
                    err_fn,
                    None,
                ),
                cpal::SampleFormat::I16 => device.build_output_stream(
                    &config,
                    move |data: &mut [i16], _| {
                        let mut tmp = vec![0.0_f32; data.len()];
                        if let Ok(mut st) = mixer_cb.lock() {
                            st.render_interleaved(&mut tmp, channels);
                        }
                        for (dst, src) in data.iter_mut().zip(tmp.iter()) {
                            *dst = (src.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                        }
                    },
                    err_fn,
                    None,
                ),
                cpal::SampleFormat::U16 => device.build_output_stream(
                    &config,
                    move |data: &mut [u16], _| {
                        let mut tmp = vec![0.0_f32; data.len()];
                        if let Ok(mut st) = mixer_cb.lock() {
                            st.render_interleaved(&mut tmp, channels);
                        }
                        for (dst, src) in data.iter_mut().zip(tmp.iter()) {
                            *dst = ((src.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32) as u16;
                        }
                    },
                    err_fn,
                    None,
                ),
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

/// Returns whether audio output is currently available (without forcing stream
/// creation if not yet started, or probing cleanly when initialized).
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

/// Register and decode a WAV file for `(plugin_id, id)`.
pub fn load(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    rel_path: &str,
) -> Result<(), String> {
    if id.trim().is_empty() {
        return Err("sound id is empty".to_string());
    }
    let dir = plugin_dir.ok_or("plugin directory unavailable")?;
    let bytes = if crate::pak::is_pak_path(dir) && dir.is_file() {
        let archive = crate::pak::get_registered(dir)
            .ok_or_else(|| format!("pak archive not registered: {}", dir.display()))?;
        let norm = crate::pak::normalize_entry_path(rel_path)?;
        let lower = norm.to_ascii_lowercase();
        if !lower.ends_with(".wav") {
            return Err("only .wav audio files are supported".to_string());
        }
        archive.read_bytes(&norm)?
    } else {
        let canon = resolve_sound_path(dir, rel_path)?;
        std::fs::read(&canon).map_err(|e| format!("sound read failed: {e}"))?
    };
    let clip = Arc::new(decode_wav(&bytes)?);
    let eng = engine();
    let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    st.clips.insert((plugin_id.to_string(), id.to_string()), clip);
    Ok(())
}

/// Unregister a previously loaded sound clip.
pub fn unload(plugin_id: &str, id: &str) -> bool {
    let eng = engine();
    let Ok(mut st) = eng.mixer.lock() else {
        return false;
    };
    st.voices
        .retain(|v| !(v.plugin_id == plugin_id && v.sound_id == id));
    st.clips
        .remove(&(plugin_id.to_string(), id.to_string()))
        .is_some()
}

fn get_or_autoload_clip(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
) -> Result<Arc<WavClip>, String> {
    let eng = engine();
    {
        let st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
        if let Some(c) = st.clips.get(&(plugin_id.to_string(), id.to_string())) {
            return Ok(c.clone());
        }
    }
    // Convention fallback: `assets/sfx/<id>.wav` inside the plugin directory.
    let rel = format!("assets/sfx/{id}.wav");
    load(plugin_id, plugin_dir, id, &rel)?;
    let st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    st.clips
        .get(&(plugin_id.to_string(), id.to_string()))
        .cloned()
        .ok_or_else(|| format!("sound clip missing: {id}"))
}

fn start_playback(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    opts: PlayOpts,
) -> Result<bool, String> {
    let clip = get_or_autoload_clip(plugin_id, plugin_dir, id)?;
    let eng = engine();
    let started = {
        let Ok(mut backend) = eng.backend.lock() else {
            return Ok(false);
        };
        backend.ensure_started(&eng.mixer)
    };
    if !started {
        // Fail-open: no audio device or audio feature disabled.
        return Ok(false);
    }
    let mut st = eng.mixer.lock().map_err(|_| "audio mixer poisoned".to_string())?;
    let fade_frames = (opts.fade_sec.max(0.0) * st.output_rate as f32).round() as usize;
    st.push_voice(Voice {
        plugin_id: plugin_id.to_string(),
        sound_id: id.to_string(),
        channel: opts.channel,
        clip,
        frame_pos: 0.0,
        step: 1.0,
        volume: opts.volume.clamp(0.0, 1.0),
        loop_play: opts.loop_play,
        fade_in_elapsed: 0,
        fade_in_total: fade_frames,
        fade_out_elapsed: 0,
        fade_out_total: 0,
        fading_out: false,
        seq: 0,
    });
    Ok(true)
}

pub fn play(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    opts: PlayOpts,
) -> Result<bool, String> {
    start_playback(plugin_id, plugin_dir, id, opts)
}

pub fn music(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    mut opts: PlayOpts,
) -> Result<bool, String> {
    opts.channel = Channel::Music;
    start_playback(plugin_id, plugin_dir, id, opts)
}

pub fn ambient(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    id: &str,
    mut opts: PlayOpts,
) -> Result<bool, String> {
    opts.channel = Channel::Ambient;
    start_playback(plugin_id, plugin_dir, id, opts)
}

/// Stop voices by channel name (`"sfx" | "music" | "ambient" | "voice"`) or sound id.
pub fn stop(plugin_id: &str, which: &str) {
    let eng = engine();
    let Ok(mut st) = eng.mixer.lock() else {
        return;
    };
    if let Some(ch) = Channel::parse(which) {
        st.voices
            .retain(|v| !(v.plugin_id == plugin_id && v.channel == ch));
    } else {
        st.voices
            .retain(|v| !(v.plugin_id == plugin_id && v.sound_id == which));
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
/// If no plugins retain clips or active voices, shuts down the output stream.
pub fn release_plugin(plugin_id: &str) {
    let eng = engine();
    let should_shutdown = {
        let Ok(mut st) = eng.mixer.lock() else {
            return;
        };
        st.voices.retain(|v| v.plugin_id != plugin_id);
        st.clips.retain(|(pid, _), _| pid != plugin_id);
        st.voices.is_empty() && st.clips.is_empty()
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
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes()); // bits
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..(frames * channels as usize) {
            let s = ((i as f32 * 0.1).sin() * 16000.0) as i16;
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    #[test]
    fn wav_decode_supported_rates_and_channels() {
        for rate in SUPPORTED_RATES {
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
        assert!(decode_wav(&make_pcm16_wav(16_000, 1, 32)).is_err());
        assert!(decode_wav(&make_pcm16_wav(44_100, 4, 32)).is_err());
        let mut float_wav = make_pcm16_wav(44_100, 1, 16);
        float_wav[20] = 3; // IEEE float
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
        let rs = resample_stereo(&src, 22_050, 44_100);
        assert_eq!(rs.len() / 2, 8);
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
                clip: clip.clone(),
                frame_pos: 0.0,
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
        // Oldest voices (s0..s3) evicted; newest (s11) retained.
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
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sfx = dir.join("assets").join("sfx");
        std::fs::create_dir_all(&sfx).unwrap();
        let wav = sfx.join("beep.wav");
        std::fs::write(&wav, make_pcm16_wav(44_100, 1, 128)).unwrap();

        assert!(resolve_sound_path(&dir, "assets/sfx/beep.wav").is_ok());
        assert!(resolve_sound_path(&dir, "../etc/passwd").is_err());
        assert!(resolve_sound_path(&dir, "/etc/passwd").is_err());

        // Auto-probe assets/sfx/<id>.wav and fail-open without panicking.
        let res = play("test_audio_plug", Some(&dir), "beep", PlayOpts::default());
        assert!(res.is_ok(), "play must not error on valid WAV: {res:?}");
        release_plugin("test_audio_plug");
        let _ = std::fs::remove_dir_all(&dir);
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
}
