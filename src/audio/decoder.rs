//! Audio decoder abstraction (PCM16 WAV + pure-Rust Ogg Opus).
//!
//! Format selection is magic-byte first (`RIFF....WAVE`, `OggS` + `OpusHead`).
//! All decoders output interleaved stereo `f32` samples in `[-1.0, 1.0]`
//! (mono is duplicated to `L = R = s`).

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

/// Minimum accepted sample rate (Hz) for WAV and resampler.
pub const MIN_SAMPLE_RATE: u32 = 8_000;
/// Maximum accepted sample rate (Hz) for WAV and resampler.
pub const MAX_SAMPLE_RATE: u32 = 96_000;
/// Internal Opus decode sample rate (RFC 7845).
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
/// Pre-roll frames (80 ms at 48 kHz) discarded after seeking in an Opus stream
/// so MDCT/SILK state converges cleanly (RFC 7845).
#[cfg(feature = "audio-opus")]
const OPUS_PREROLL_FRAMES: u64 = 3_840;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioInfo {
    /// Decoder output sample rate (Hz). Opus always decodes at 48,000 Hz.
    pub sample_rate: u32,
    /// Original stream channel count (1 or 2).
    pub channels: u16,
    /// Logical total frames (after removing `pre_skip`), if known.
    pub total_frames: Option<u64>,
    /// Leading encoder delay frames removed before logical frame 0.
    pub pre_skip: u64,
}

impl AudioInfo {
    pub fn duration_sec(&self) -> Option<f64> {
        let frames = self.total_frames?;
        if self.sample_rate == 0 {
            return None;
        }
        Some(frames as f64 / self.sample_rate as f64)
    }
}

pub trait AudioDecoder: Send {
    fn info(&self) -> AudioInfo;
    /// Decode interleaved stereo `f32` frames into `out` (`out.len() >= 2`).
    /// Returns number of stereo frames written (`0` on EOF).
    fn read_stereo_f32(&mut self, out: &mut [f32]) -> Result<usize, String>;
    /// Seek to logical frame `frame` (0 = first frame after `pre_skip`).
    fn seek_frame(&mut self, frame: u64) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    Wav,
    Opus,
    Unknown,
}

/// Detect audio container/codec by magic bytes (with optional extension hint).
pub fn detect_format(header: &[u8]) -> AudioFormat {
    if header.len() >= 12 && &header[0..4] == b"RIFF" && &header[8..12] == b"WAVE" {
        return AudioFormat::Wav;
    }
    if header.len() >= 4 && &header[0..4] == b"OggS" {
        // Scan header window for the Opus identification packet signature.
        if header.windows(8).any(|w| w == b"OpusHead") {
            return AudioFormat::Opus;
        }
        // Fallback: might be an Ogg Opus whose OpusHead starts slightly later.
        return AudioFormat::Unknown;
    }
    AudioFormat::Unknown
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, String> {
    let b = bytes.get(off..off + 2).ok_or("WAV truncated")?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let b = bytes.get(off..off + 4).ok_or("WAV truncated")?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Parsed WAV metadata referencing the PCM `data` slice offsets.
struct WavHeader {
    sample_rate: u32,
    channels: u16,
    data_offset: usize,
    data_len: usize,
    total_frames: usize,
}

fn parse_wav_header(bytes: &[u8]) -> Result<WavHeader, String> {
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
    let mut data_offset = 0usize;
    let mut data_len = 0usize;
    let mut data_ok = false;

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
            data_offset = pos;
            data_len = size;
            data_ok = true;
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
        return Err(format!(
            "unsupported WAV bit depth {bits_per_sample} (only 16-bit supported)"
        ));
    }
    if channels != 1 && channels != 2 {
        return Err(format!(
            "unsupported WAV channel count {channels} (only mono/stereo supported)"
        ));
    }
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(format!(
            "unsupported WAV sample rate {sample_rate} (supported: {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE} Hz)"
        ));
    }
    if !data_ok {
        return Err("WAV missing data chunk".to_string());
    }
    let frame_bytes = channels as usize * 2;
    let total_frames = data_len / frame_bytes;
    if total_frames == 0 {
        return Err("WAV has zero audio frames".to_string());
    }

    Ok(WavHeader {
        sample_rate,
        channels,
        data_offset,
        data_len: total_frames * frame_bytes,
        total_frames,
    })
}

/// PCM16 WAV decoder implementing `AudioDecoder`.
pub struct WavDecoder {
    bytes: Vec<u8>,
    header: WavHeader,
    frame_pos: usize,
}

impl WavDecoder {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        let header = parse_wav_header(&bytes)?;
        Ok(Self {
            bytes,
            header,
            frame_pos: 0,
        })
    }
}

impl AudioDecoder for WavDecoder {
    fn info(&self) -> AudioInfo {
        AudioInfo {
            sample_rate: self.header.sample_rate,
            channels: self.header.channels,
            total_frames: Some(self.header.total_frames as u64),
            pre_skip: 0,
        }
    }

    fn read_stereo_f32(&mut self, out: &mut [f32]) -> Result<usize, String> {
        let out_frames = out.len() / 2;
        if out_frames == 0 || self.frame_pos >= self.header.total_frames {
            return Ok(0);
        }
        let avail = self.header.total_frames - self.frame_pos;
        let to_read = out_frames.min(avail);
        let ch = self.header.channels as usize;
        let frame_bytes = ch * 2;
        let start = self.header.data_offset + self.frame_pos * frame_bytes;
        let end = start + to_read * frame_bytes;
        let slice = self
            .bytes
            .get(start..end)
            .ok_or_else(|| "WAV data truncated".to_string())?;

        for f in 0..to_read {
            let base = f * frame_bytes;
            let l = i16::from_le_bytes([slice[base], slice[base + 1]]) as f32 / 32768.0;
            let r = if ch == 2 {
                i16::from_le_bytes([slice[base + 2], slice[base + 3]]) as f32 / 32768.0
            } else {
                l
            };
            out[f * 2] = l;
            out[f * 2 + 1] = r;
        }
        self.frame_pos += to_read;
        Ok(to_read)
    }

    fn seek_frame(&mut self, frame: u64) -> Result<(), String> {
        self.frame_pos = (frame as usize).min(self.header.total_frames);
        Ok(())
    }
}

/// Decoded audio clip stored as interleaved stereo `f32` (`[-1.0, 1.0]`).
#[derive(Clone, Debug)]
pub struct AudioClip {
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved stereo samples (`len == frames * 2`).
    pub stereo_f32: Vec<f32>,
}

impl AudioClip {
    pub fn frames(&self) -> usize {
        self.stereo_f32.len() / 2
    }

    pub fn byte_len(&self) -> usize {
        self.stereo_f32.len() * std::mem::size_of::<f32>()
    }

    pub fn duration_sec(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.frames() as f64 / self.sample_rate as f64
    }
}

/// Decode a PCM16 WAV buffer into an `AudioClip`.
pub fn decode_wav(bytes: &[u8]) -> Result<AudioClip, String> {
    let header = parse_wav_header(bytes)?;
    let ch = header.channels as usize;
    let frame_bytes = ch * 2;
    let raw = &bytes[header.data_offset..header.data_offset + header.data_len];
    let mut stereo_f32 = Vec::with_capacity(header.total_frames * 2);
    for f in 0..header.total_frames {
        let base = f * frame_bytes;
        let l = i16::from_le_bytes([raw[base], raw[base + 1]]) as f32 / 32768.0;
        let r = if ch == 2 {
            i16::from_le_bytes([raw[base + 2], raw[base + 3]]) as f32 / 32768.0
        } else {
            l
        };
        stereo_f32.push(l);
        stereo_f32.push(r);
    }
    Ok(AudioClip {
        sample_rate: header.sample_rate,
        channels: header.channels,
        stereo_f32,
    })
}

#[cfg(feature = "audio-opus")]
mod opus_impl {
    use super::{AudioDecoder, AudioInfo, OPUS_PREROLL_FRAMES, OPUS_SAMPLE_RATE};
    use ogg::PacketReader;
    use rusty_opus::OpusDecoder;
    use std::io::{Read, Seek, SeekFrom};

    /// Parse `OpusHead` packet (RFC 7845 section 5.1).
    pub struct OpusHead {
        pub channels: u16,
        pub pre_skip: u64,
        pub gain_linear: f32,
    }

    pub fn parse_opus_head(pkt: &[u8]) -> Result<OpusHead, String> {
        if pkt.len() < 19 || &pkt[0..8] != b"OpusHead" {
            return Err("invalid OpusHead packet".to_string());
        }
        let version = pkt[8];
        if version & 0xF0 != 0 {
            return Err(format!("unsupported OpusHead version {version}"));
        }
        let channels = pkt[9] as u16;
        if channels != 1 && channels != 2 {
            return Err(format!(
                "unsupported Opus channel count {channels} (only mono/stereo supported)"
            ));
        }
        let pre_skip = u16::from_le_bytes([pkt[10], pkt[11]]) as u64;
        let output_gain_q8 = i16::from_le_bytes([pkt[16], pkt[17]]);
        let gain_linear = if output_gain_q8 == 0 {
            1.0
        } else {
            10.0_f32.powf(output_gain_q8 as f32 / (20.0 * 256.0))
        };
        Ok(OpusHead {
            channels,
            pre_skip,
            gain_linear,
        })
    }

    /// Scan the tail of an Ogg stream to find the last page's `granule_position`.
    pub fn scan_last_granule<R: Read + Seek>(reader: &mut R) -> Option<u64> {
        let len = reader.seek(SeekFrom::End(0)).ok()?;
        let tail_len = len.min(65_536);
        let start = len - tail_len;
        reader.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = vec![0u8; tail_len as usize];
        reader.read_exact(&mut buf).ok()?;
        // Search backwards for the last valid `OggS` page capture pattern.
        let mut i = buf.len().saturating_sub(27);
        loop {
            if &buf[i..i + 4] == b"OggS" && buf[i + 4] == 0 {
                let gp = u64::from_le_bytes([
                    buf[i + 6],
                    buf[i + 7],
                    buf[i + 8],
                    buf[i + 9],
                    buf[i + 10],
                    buf[i + 11],
                    buf[i + 12],
                    buf[i + 13],
                ]);
                if gp != u64::MAX && gp > 0 {
                    let _ = reader.seek(SeekFrom::Start(0));
                    return Some(gp);
                }
            }
            if i == 0 {
                break;
            }
            i -= 1;
        }
        let _ = reader.seek(SeekFrom::Start(0));
        None
    }

    pub struct OpusOggDecoder<R: Read + Seek + Send> {
        reader: PacketReader<R>,
        decoder: OpusDecoder,
        head: OpusHead,
        total_frames: Option<u64>,
        /// Reusable decode buffer (max Opus frame = 120 ms = 5760 frames @ 48kHz).
        pcm_buf: Vec<f32>,
        /// Decoded interleaved stereo frames ready to drain.
        pending: Vec<f32>,
        pending_pos: usize,
        /// Number of decoded frames left to discard (for pre_skip or seek pre-roll).
        skip_remaining: u64,
        /// Current logical frame emitted to caller (0 = start after pre_skip).
        logical_frame: u64,
        eof: bool,
    }

    impl<R: Read + Seek + Send> OpusOggDecoder<R> {
        pub fn new(mut inner: R) -> Result<Self, String> {
            let last_gp = scan_last_granule(&mut inner);
            inner
                .seek(SeekFrom::Start(0))
                .map_err(|e| format!("opus seek failed: {e}"))?;
            let mut reader = PacketReader::new(inner);

            // Packet 1: OpusHead
            let head_pkt = reader
                .read_packet()
                .map_err(|e| format!("invalid Ogg stream: {e}"))?
                .ok_or_else(|| "empty Ogg Opus stream".to_string())?;
            let head = parse_opus_head(&head_pkt.data)?;

            // Packet 2: OpusTags (optional check, must be skipped)
            if let Some(tags_pkt) = reader
                .read_packet()
                .map_err(|e| format!("invalid Ogg tags packet: {e}"))?
            {
                if !tags_pkt.data.starts_with(b"OpusTags") {
                    // Malformed stream missing OpusTags; reject cleanly.
                    return Err("Ogg Opus missing OpusTags header".to_string());
                }
            }

            let decoder = OpusDecoder::new(OPUS_SAMPLE_RATE as i32, head.channels as usize)
                .map_err(|e| format!("Opus decoder init failed: {e:?}"))?;
            let total_frames = last_gp.map(|gp| gp.saturating_sub(head.pre_skip));
            let skip_remaining = head.pre_skip;

            Ok(Self {
                reader,
                decoder,
                head,
                total_frames,
                pcm_buf: vec![0.0_f32; 5_760 * 2],
                pending: Vec::with_capacity(5_760 * 2),
                pending_pos: 0,
                skip_remaining,
                logical_frame: 0,
                eof: false,
            })
        }

        fn reset_to_start(&mut self) -> Result<(), String> {
            self.reader
                .seek_bytes(SeekFrom::Start(0))
                .map_err(|e| format!("opus seek start failed: {e}"))?;
            let _head = self
                .reader
                .read_packet()
                .map_err(|e| format!("opus header re-read failed: {e}"))?
                .ok_or_else(|| "empty Ogg Opus stream on seek".to_string())?;
            let _tags = self
                .reader
                .read_packet()
                .map_err(|e| format!("opus tags re-read failed: {e}"))?;
            self.decoder = OpusDecoder::new(OPUS_SAMPLE_RATE as i32, self.head.channels as usize)
                .map_err(|e| format!("Opus decoder reset failed: {e:?}"))?;
            self.pending.clear();
            self.pending_pos = 0;
            self.skip_remaining = self.head.pre_skip;
            self.logical_frame = 0;
            self.eof = false;
            Ok(())
        }

        fn decode_next_packet(&mut self) -> Result<bool, String> {
            loop {
                let Some(pkt) = self
                    .reader
                    .read_packet()
                    .map_err(|e| format!("Ogg read error: {e}"))?
                else {
                    self.eof = true;
                    return Ok(false);
                };
                if pkt.data.is_empty()
                    || pkt.data.starts_with(b"OpusHead")
                    || pkt.data.starts_with(b"OpusTags")
                {
                    continue;
                }
                let ch = self.head.channels as usize;
                let n = self
                    .decoder
                    .decode(&pkt.data, 5_760, &mut self.pcm_buf)
                    .map_err(|e| format!("Opus decode error: {e:?}"))?;
                if n == 0 {
                    continue;
                }

                // Apply pre-skip / seek pre-roll discard.
                let skip = (self.skip_remaining as usize).min(n);
                self.skip_remaining -= skip as u64;
                if skip == n {
                    continue;
                }

                let gain = self.head.gain_linear;
                self.pending.clear();
                self.pending_pos = 0;
                let usable = n - skip;
                self.pending.reserve(usable * 2);
                for f in skip..n {
                    let (l, r) = if ch == 2 {
                        (self.pcm_buf[f * 2] * gain, self.pcm_buf[f * 2 + 1] * gain)
                    } else {
                        let s = self.pcm_buf[f] * gain;
                        (s, s)
                    };
                    if !l.is_finite() || !r.is_finite() {
                        return Err("Opus decoder produced non-finite sample".to_string());
                    }
                    self.pending.push(l);
                    self.pending.push(r);
                }
                return Ok(true);
            }
        }
    }

    impl<R: Read + Seek + Send> AudioDecoder for OpusOggDecoder<R> {
        fn info(&self) -> AudioInfo {
            AudioInfo {
                sample_rate: OPUS_SAMPLE_RATE,
                channels: self.head.channels,
                total_frames: self.total_frames,
                pre_skip: self.head.pre_skip,
            }
        }

        fn read_stereo_f32(&mut self, out: &mut [f32]) -> Result<usize, String> {
            let max_frames = out.len() / 2;
            if max_frames == 0 || self.eof {
                return Ok(0);
            }
            let mut written = 0usize;
            while written < max_frames {
                if let Some(total) = self.total_frames {
                    if self.logical_frame >= total {
                        self.eof = true;
                        break;
                    }
                }
                let pending_frames = (self.pending.len() / 2).saturating_sub(self.pending_pos);
                if pending_frames == 0 {
                    if !self.decode_next_packet()? {
                        break;
                    }
                    continue;
                }
                let mut take = (max_frames - written).min(pending_frames);
                if let Some(total) = self.total_frames {
                    let rem = total.saturating_sub(self.logical_frame) as usize;
                    take = take.min(rem);
                }
                let src_start = self.pending_pos * 2;
                let dst_start = written * 2;
                let sample_count = take * 2;
                out[dst_start..dst_start + sample_count]
                    .copy_from_slice(&self.pending[src_start..src_start + sample_count]);
                self.pending_pos += take;
                written += take;
                self.logical_frame += take as u64;
            }
            Ok(written)
        }

        fn seek_frame(&mut self, target_frame: u64) -> Result<(), String> {
            let clamped = match self.total_frames {
                Some(total) => target_frame.min(total),
                None => target_frame,
            };
            if clamped == 0 {
                return self.reset_to_start();
            }

            let target_gp = clamped.saturating_add(self.head.pre_skip);
            let preroll_gp = target_gp.saturating_sub(OPUS_PREROLL_FRAMES);

            // Attempt Ogg granule seek to preroll position.
            let seek_ok = self.reader.seek_absgp(None, preroll_gp).is_ok();
            if !seek_ok {
                // Fallback: restart from frame 0 and decode forward.
                self.reset_to_start()?;
                let mut discard = [0.0_f32; 1024];
                while self.logical_frame < clamped {
                    let need = ((clamped - self.logical_frame) as usize).min(512);
                    let n = self.read_stereo_f32(&mut discard[..need * 2])?;
                    if n == 0 {
                        break;
                    }
                }
                return Ok(());
            }

            // Reset decoder state and decode forward through pre-roll to `clamped`.
            self.decoder = OpusDecoder::new(OPUS_SAMPLE_RATE as i32, self.head.channels as usize)
                .map_err(|e| format!("Opus decoder reset failed: {e:?}"))?;
            self.pending.clear();
            self.pending_pos = 0;
            self.eof = false;

            // Buffer decoded packets for each Ogg page so multi-packet pages
            // derive exact per-packet granule positions from the page's ending absgp
            // (RFC 3533 / RFC 7845: absgp_page applies to the LAST packet completing on a page).
            let mut cur_gp: Option<u64> = None;
            let mut page_packets: Vec<(Vec<f32>, usize)> = Vec::new();
            let mut page_frames_total: u64 = 0;
            loop {
                let Some(pkt) = self
                    .reader
                    .read_packet()
                    .map_err(|e| format!("Ogg seek read error: {e}"))?
                else {
                    self.eof = true;
                    self.logical_frame = self.total_frames.unwrap_or(clamped);
                    return Ok(());
                };
                if pkt.data.is_empty()
                    || pkt.data.starts_with(b"OpusHead")
                    || pkt.data.starts_with(b"OpusTags")
                {
                    continue;
                }
                let page_gp = pkt.absgp_page();
                let is_last_in_page = pkt.last_in_page();
                let ch = self.head.channels as usize;
                let n = self
                    .decoder
                    .decode(&pkt.data, 5_760, &mut self.pcm_buf)
                    .map_err(|e| format!("Opus seek decode error: {e:?}"))?;
                if n == 0 {
                    continue;
                }
                let gain = self.head.gain_linear;
                let mut pkt_pcm = Vec::with_capacity(n * 2);
                for f in 0..n {
                    let (l, r) = if ch == 2 {
                        (self.pcm_buf[f * 2] * gain, self.pcm_buf[f * 2 + 1] * gain)
                    } else {
                        let s = self.pcm_buf[f] * gain;
                        (s, s)
                    };
                    pkt_pcm.push(l);
                    pkt_pcm.push(r);
                }

                if let Some(gp) = cur_gp.as_mut() {
                    let end_gp = gp.saturating_add(n as u64);
                    *gp = end_gp;
                    if end_gp >= target_gp {
                        let overshoot = (end_gp - target_gp).min(n as u64) as usize;
                        let start = n.saturating_sub(overshoot);
                        self.pending.clear();
                        self.pending_pos = 0;
                        self.pending.extend_from_slice(&pkt_pcm[start * 2..]);
                        self.skip_remaining = 0;
                        self.logical_frame = clamped;
                        return Ok(());
                    }
                } else {
                    page_frames_total = page_frames_total.saturating_add(n as u64);
                    page_packets.push((pkt_pcm, n));
                    if is_last_in_page && page_gp > 0 && page_gp != u64::MAX {
                        let mut base_gp = page_gp.saturating_sub(page_frames_total);
                        cur_gp = Some(page_gp);
                        self.pending.clear();
                        self.pending_pos = 0;
                        for (pcm, frames) in page_packets.drain(..) {
                            let pkt_end = base_gp.saturating_add(frames as u64);
                            base_gp = pkt_end;
                            if pkt_end >= target_gp {
                                let overshoot = (pkt_end - target_gp).min(frames as u64) as usize;
                                let start = frames.saturating_sub(overshoot);
                                if self.pending.is_empty() {
                                    self.pending.extend_from_slice(&pcm[start * 2..]);
                                } else {
                                    self.pending.extend_from_slice(&pcm);
                                }
                            }
                        }
                        if !self.pending.is_empty() {
                            self.skip_remaining = 0;
                            self.logical_frame = clamped;
                            return Ok(());
                        }
                        page_frames_total = 0;
                    }
                }
            }
        }
    }
}

/// Open a streaming decoder directly from disk by probing magic bytes.
pub fn open_decoder_from_path(path: &Path) -> Result<Box<dyn AudioDecoder>, String> {
    let mut file = File::open(path).map_err(|e| format!("sound open failed: {e}"))?;
    let mut header = [0u8; 256];
    let n = file
        .read(&mut header)
        .map_err(|e| format!("sound header read failed: {e}"))?;
    let fmt = detect_format(&header[..n]);
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("sound seek failed: {e}"))?;

    match fmt {
        AudioFormat::Wav => {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)
                .map_err(|e| format!("sound read failed: {e}"))?;
            Ok(Box::new(WavDecoder::from_bytes(bytes)?))
        }
        AudioFormat::Opus => {
            #[cfg(feature = "audio-opus")]
            {
                let dec = opus_impl::OpusOggDecoder::new(BufReader::with_capacity(64 * 1024, file))?;
                Ok(Box::new(dec))
            }
            #[cfg(not(feature = "audio-opus"))]
            {
                Err("opus decoder feature disabled".to_string())
            }
        }
        AudioFormat::Unknown => Err(format!(
            "unsupported audio format: {}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
        )),
    }
}

/// Zero-copy `Read + Seek` cursor over a shared `Arc<[u8]>` buffer (for `.pak` streaming).
pub struct ArcCursor {
    data: std::sync::Arc<[u8]>,
    pos: usize,
}

impl ArcCursor {
    pub fn new(data: std::sync::Arc<[u8]>) -> Self {
        Self { data, pos: 0 }
    }
}

impl Read for ArcCursor {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let avail = self.data.len().saturating_sub(self.pos);
        let n = buf.len().min(avail);
        if n > 0 {
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
        }
        Ok(n)
    }
}

impl Seek for ArcCursor {
    fn seek(&mut self, style: SeekFrom) -> std::io::Result<u64> {
        let len = self.data.len() as i64;
        let next = match style {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(n) => len.saturating_add(n),
            SeekFrom::Current(n) => (self.pos as i64).saturating_add(n),
        };
        if next < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid seek to a negative position",
            ));
        }
        self.pos = (next as usize).min(self.data.len());
        Ok(self.pos as u64)
    }
}

/// Open a streaming decoder directly over shared compressed bytes (`Arc<[u8]>`, e.g. from `.pak`).
pub fn open_decoder_from_arc_bytes(
    bytes: std::sync::Arc<[u8]>,
) -> Result<Box<dyn AudioDecoder>, String> {
    let hdr_len = bytes.len().min(256);
    let fmt = detect_format(&bytes[..hdr_len]);
    match fmt {
        AudioFormat::Wav => Ok(Box::new(WavDecoder::from_bytes(bytes.to_vec())?)),
        AudioFormat::Opus => {
            #[cfg(feature = "audio-opus")]
            {
                let dec = opus_impl::OpusOggDecoder::new(ArcCursor::new(bytes))?;
                Ok(Box::new(dec))
            }
            #[cfg(not(feature = "audio-opus"))]
            {
                Err("opus decoder feature disabled".to_string())
            }
        }
        AudioFormat::Unknown => Err("unsupported audio format".to_string()),
    }
}

/// Open a decoder from an in-memory byte buffer.
pub fn open_decoder_from_bytes(bytes: Vec<u8>) -> Result<Box<dyn AudioDecoder>, String> {
    let fmt = detect_format(&bytes[..bytes.len().min(256)]);
    match fmt {
        AudioFormat::Wav => Ok(Box::new(WavDecoder::from_bytes(bytes)?)),
        AudioFormat::Opus => {
            #[cfg(feature = "audio-opus")]
            {
                let dec = opus_impl::OpusOggDecoder::new(Cursor::new(bytes))?;
                Ok(Box::new(dec))
            }
            #[cfg(not(feature = "audio-opus"))]
            {
                Err("opus decoder feature disabled".to_string())
            }
        }
        AudioFormat::Unknown => Err("unsupported audio format".to_string()),
    }
}

/// Decode an entire audio file from bytes (WAV or Opus) into an `AudioClip`.
pub fn decode_clip_bytes(bytes: &[u8]) -> Result<AudioClip, String> {
    let fmt = detect_format(&bytes[..bytes.len().min(256)]);
    match fmt {
        AudioFormat::Wav => decode_wav(bytes),
        AudioFormat::Opus => {
            #[cfg(feature = "audio-opus")]
            {
                let mut dec = opus_impl::OpusOggDecoder::new(Cursor::new(bytes))?;
                let info = dec.info();
                let est = info.total_frames.unwrap_or(OPUS_SAMPLE_RATE as u64) as usize;
                let mut out = Vec::with_capacity(est * 2);
                let mut chunk = [0.0_f32; 2048];
                loop {
                    let n = dec.read_stereo_f32(&mut chunk)?;
                    if n == 0 {
                        break;
                    }
                    out.extend_from_slice(&chunk[..n * 2]);
                }
                if out.is_empty() {
                    return Err("Opus stream has zero audio frames".to_string());
                }
                Ok(AudioClip {
                    sample_rate: info.sample_rate,
                    channels: info.channels,
                    stereo_f32: out,
                })
            }
            #[cfg(not(feature = "audio-opus"))]
            {
                Err("opus decoder feature disabled".to_string())
            }
        }
        AudioFormat::Unknown => Err("unsupported audio format".to_string()),
    }
}

/// Probe duration in seconds from container headers without decoding all audio.
pub fn probe_duration_from_path(path: &Path) -> Option<f64> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 256];
    let n = file.read(&mut header).ok()?;
    match detect_format(&header[..n]) {
        AudioFormat::Wav => {
            let mut bytes = Vec::new();
            file.seek(SeekFrom::Start(0)).ok()?;
            file.read_to_end(&mut bytes).ok()?;
            let h = parse_wav_header(&bytes).ok()?;
            Some(h.total_frames as f64 / h.sample_rate as f64)
        }
        AudioFormat::Opus => {
            #[cfg(feature = "audio-opus")]
            {
                file.seek(SeekFrom::Start(0)).ok()?;
                let last_gp = opus_impl::scan_last_granule(&mut file)?;
                file.seek(SeekFrom::Start(0)).ok()?;
                let mut reader = ogg::PacketReader::new(file);
                let head_pkt = reader.read_packet().ok()??;
                let head = opus_impl::parse_opus_head(&head_pkt.data).ok()?;
                let frames = last_gp.saturating_sub(head.pre_skip);
                Some(frames as f64 / OPUS_SAMPLE_RATE as f64)
            }
            #[cfg(not(feature = "audio-opus"))]
            {
                None
            }
        }
        AudioFormat::Unknown => None,
    }
}
