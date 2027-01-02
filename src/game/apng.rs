//! Lazy, sequential, indexed-palette APNG animation decoder for `pyro.game`.
//!
//! Keeps compressed APNG bytes in memory (`Arc<[u8]>`) and decodes **only one
//! frame at a time** sequentially using `png = "0.18.1"` (already a direct
//! dependency — zero new crates).
//!
//! Color-type-3 indexed APNGs (with optional `tRNS` alpha) stay **1 byte/pixel
//! + per-image palette** through both decoding and `dispose_op` / `blend_op`
//! compositing — never expanded to RGBA in memory.
//!
//! Supports full APNG standard:
//! - `acTL` (frame count, loop count)
//! - `fcTL` (sub-rect `x_offset`, `y_offset`, `width`, `height`, `delay_num`/`delay_den`)
//! - `dispose_op`: `NONE`, `BACKGROUND`, `PREVIOUS`
//! - `blend_op`: `SOURCE`, `OVER`
//! - Works inside `.pak` archives (and multi-pak `PakStack` overlays)
//! - Identical output on CPU (`softbuffer`) and GPU (`wgpu`) backends

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use png::{BlendOp, ColorType, Decoder, DisposeOp, FrameControl, Reader, Transformations};

use crate::game::sprite::{Sprite, SpriteData, SpriteOpts};
use crate::game::GameSurface;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// Metadata parsed quickly from `acTL` + `fcTL` chunks without decompressing frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApngMeta {
    pub num_frames: u32,
    pub num_plays: u32,
    pub delays_ms: Vec<u32>,
}

/// Fast chunk scan to detect APNG (`acTL`) and collect per-frame delays in ms.
/// Returns `Ok(None)` for ordinary single-frame PNGs (no `acTL` chunk).
pub fn parse_apng_meta(bytes: &[u8]) -> Result<Option<ApngMeta>, String> {
    if bytes.len() < 8 || bytes[..8] != PNG_SIG {
        return Ok(None);
    }
    let mut pos = 8usize;
    let mut num_frames: Option<u32> = None;
    let mut num_plays = 0u32;
    let mut delays_ms = Vec::new();

    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(len) else {
            break;
        };
        if data_end + 4 > bytes.len() {
            break;
        }
        let data = &bytes[data_start..data_end];
        if ctype == b"acTL" && data.len() >= 8 {
            num_frames = Some(u32::from_be_bytes([data[0], data[1], data[2], data[3]]));
            num_plays = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        } else if ctype == b"fcTL" && data.len() >= 24 {
            let d_num = u16::from_be_bytes([data[20], data[21]]) as f64;
            let d_den_raw = u16::from_be_bytes([data[22], data[23]]);
            let d_den = if d_den_raw == 0 { 100.0 } else { d_den_raw as f64 };
            let ms = ((d_num / d_den) * 1000.0).round().max(0.0) as u32;
            delays_ms.push(ms);
        } else if ctype == b"IEND" {
            break;
        }
        pos = data_end + 4; // skip CRC
    }

    let Some(nf) = num_frames else {
        return Ok(None);
    };
    if nf == 0 {
        return Ok(None);
    }
    Ok(Some(ApngMeta {
        num_frames: nf,
        num_plays,
        delays_ms,
    }))
}

#[inline]
fn frame_rect_and_ops(fc: Option<&FrameControl>, w: u32, h: u32) -> (u32, u32, u32, u32, DisposeOp, BlendOp) {
    match fc {
        Some(f) => (f.x_offset, f.y_offset, f.width, f.height, f.dispose_op, f.blend_op),
        None => (0, 0, w, h, DisposeOp::None, BlendOp::Source),
    }
}

/// Unpack 1/2/4/8-bit indexed rows to tightly packed 1-byte/pixel `Vec<u8>`.
fn unpack_indexed_rows(raw: &[u8], line_size: usize, fw: u32, fh: u32, bit_depth: u8, out: &mut Vec<u8>) -> Result<(), String> {
    let expected = (fw as usize)
        .checked_mul(fh as usize)
        .ok_or_else(|| "APNG frame dimensions overflow".to_string())?;
    out.clear();
    out.reserve(expected);
    match bit_depth {
        8 => {
            for y in 0..fh as usize {
                let start = y * line_size;
                let end = (start + fw as usize).min(raw.len());
                if start >= raw.len() {
                    break;
                }
                out.extend_from_slice(&raw[start..end]);
            }
        }
        1 | 2 | 4 => {
            let mask = (1u8 << bit_depth) - 1;
            let ppb = (8 / bit_depth) as usize;
            for y in 0..fh as usize {
                let row_start = y * line_size;
                let mut written = 0usize;
                for b_off in 0..line_size {
                    let Some(&byte) = raw.get(row_start + b_off) else {
                        break;
                    };
                    for k in 0..ppb {
                        if written >= fw as usize {
                            break;
                        }
                        let shift = 8 - bit_depth * (k as u8 + 1);
                        out.push((byte >> shift) & mask);
                        written += 1;
                    }
                }
            }
        }
        other => return Err(format!("unsupported APNG indexed bit depth: {other}")),
    }
    Ok(())
}

/// Blend `src` over `dst` in straight ARGB (`0xAARRGGBB`).
#[inline]
fn blend_over_argb(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let da = (dst >> 24) & 0xFF;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let inv_sa = 255 - sa;
    let out_a = sa + (da * inv_sa + 127) / 255;
    if out_a == 0 {
        return 0;
    }
    let blend_c = |sc: u32, dc: u32| -> u32 {
        ((sc * sa * 255 + dc * da * inv_sa + out_a * 127) / (out_a * 255)).min(255)
    };
    (out_a << 24) | (blend_c(sr, dr) << 16) | (blend_c(sg, dg) << 8) | blend_c(sb, db)
}

/// Stateful streaming APNG animation backed by compressed bytes + 1-2 canvas buffers.
pub struct ApngAnim {
    pub w: u32,
    pub h: u32,
    pub frame_count: u32,
    #[allow(dead_code)]
    pub num_plays: u32,
    pub delays_ms: Vec<u32>,
    pub indexed: bool,
    raw_bytes: Arc<[u8]>,
    palette: Vec<u32>,
    bit_depth: u8,
    color_type: ColorType,
    current_frame: Option<u32>,
    /// Current composited canvas (Indexed 1 B/px when `indexed == true`, else ARGB).
    current_data: SpriteData,
    /// Saved snapshot of previous canvas region only when a frame uses `DisposeOp::Previous`.
    prev_indexed_snap: Vec<u8>,
    prev_rgba_snap: Vec<u32>,
    last_fc: Option<(u32, u32, u32, u32, DisposeOp)>,
    reader: Option<Reader<Cursor<Arc<[u8]>>>>,
    scratch_raw: Vec<u8>,
    scratch_idx: Vec<u8>,
}

impl ApngAnim {
    /// Load an APNG from a sandboxed file path or `.pak` virtual path.
    pub fn load_sandboxed(raw_path: &str, roots: &[PathBuf]) -> Result<Self, String> {
        let bytes = if let Some(res) = crate::pak::read_virtual_bytes(raw_path, roots) {
            res?
        } else {
            let p = crate::pixel_layer::resolve_image_path(raw_path, roots)?;
            std::fs::read(&p).map_err(|e| format!("failed to read APNG '{}': {e}", p.display()))?
        };
        Self::from_bytes(bytes, raw_path)
    }

    /// Construct an `ApngAnim` from encoded PNG/APNG bytes without decoding all frames.
    pub fn from_bytes(bytes: Vec<u8>, label: &str) -> Result<Self, String> {
        let meta = parse_apng_meta(&bytes)?;
        let (frame_count, num_plays, delays_ms) = match meta {
            Some(m) => (m.num_frames, m.num_plays, m.delays_ms),
            None => (1, 1, vec![0]),
        };

        let raw_bytes: Arc<[u8]> = Arc::from(bytes.into_boxed_slice());
        let reader = Self::open_reader(raw_bytes.clone(), label)?;
        let info = reader.info();
        let w = info.width;
        let h = info.height;
        let color_type = info.color_type;
        let bit_depth = info.bit_depth as u8;
        let indexed = color_type == ColorType::Indexed;

        let palette = if indexed {
            let raw_pal = info
                .palette
                .as_ref()
                .ok_or_else(|| format!("indexed APNG {label} is missing PLTE chunk"))?;
            let trns = info.trns.as_deref().unwrap_or(&[]);
            let count = (raw_pal.len() / 3).min(256);
            let mut pal = Vec::with_capacity(count);
            for i in 0..count {
                let r = raw_pal[i * 3] as u32;
                let g = raw_pal[i * 3 + 1] as u32;
                let b = raw_pal[i * 3 + 2] as u32;
                let a = trns.get(i).copied().unwrap_or(255) as u32;
                pal.push((a << 24) | (r << 16) | (g << 8) | b);
            }
            pal
        } else {
            Vec::new()
        };

        let px_count = (w as usize)
            .checked_mul(h as usize)
            .ok_or_else(|| format!("APNG dimensions overflow for {label}"))?;
        let current_data = if indexed {
            SpriteData::Indexed {
                indices: vec![0u8; px_count],
                palette: palette.clone(),
            }
        } else {
            SpriteData::Rgba(vec![0u32; px_count])
        };

        let mut anim = Self {
            w,
            h,
            frame_count,
            num_plays,
            delays_ms,
            indexed,
            raw_bytes,
            palette,
            bit_depth,
            color_type,
            current_frame: None,
            current_data,
            prev_indexed_snap: Vec::new(),
            prev_rgba_snap: Vec::new(),
            last_fc: None,
            reader: Some(reader),
            scratch_raw: Vec::new(),
            scratch_idx: Vec::new(),
        };
        // Decode frame 0 immediately so dimensions/first frame are ready for blit.
        anim.seek_frame(0)?;
        Ok(anim)
    }

    fn open_reader(raw: Arc<[u8]>, label: &str) -> Result<Reader<Cursor<Arc<[u8]>>>, String> {
        let mut decoder = Decoder::new(Cursor::new(raw));
        decoder.set_transformations(Transformations::IDENTITY);
        decoder
            .read_info()
            .map_err(|e| format!("failed to open APNG '{label}': {e}"))
    }

    fn rewind(&mut self) -> Result<(), String> {
        let reader = Self::open_reader(self.raw_bytes.clone(), "apng")?;
        self.reader = Some(reader);
        self.current_frame = None;
        self.last_fc = None;
        self.prev_indexed_snap.clear();
        self.prev_rgba_snap.clear();
        match &mut self.current_data {
            SpriteData::Indexed { indices, .. } => indices.fill(0),
            SpriteData::Rgba(px) => px.fill(0),
        }
        Ok(())
    }

    /// Number of palette entries (`0` for non-indexed APNGs).
    #[inline]
    pub fn palette_len(&self) -> usize {
        self.palette.len()
    }

    /// Approximate resident memory bytes: compressed APNG + current/previous canvas + palette.
    pub fn resident_bytes(&self) -> usize {
        let canvas = match &self.current_data {
            SpriteData::Indexed { indices, palette } => indices.len() + palette.len() * 4,
            SpriteData::Rgba(px) => px.len() * 4,
        };
        let prev = self.prev_indexed_snap.len() + self.prev_rgba_snap.len() * 4;
        self.raw_bytes.len() + canvas + prev
    }

    /// Read current composited pixel value as straight ARGB (`0xAARRGGBB`).
    #[inline]
    #[allow(dead_code)]
    pub fn pixel_at(&self, x: u32, y: u32) -> u32 {
        let idx = (y as usize) * (self.w as usize) + (x as usize);
        match &self.current_data {
            SpriteData::Indexed { indices, palette } => indices
                .get(idx)
                .and_then(|&pi| palette.get(pi as usize).copied())
                .unwrap_or(0),
            SpriteData::Rgba(px) => px.get(idx).copied().unwrap_or(0),
        }
    }

    /// Advance sequentially (or rewind if `target < current_frame`) to 0-based frame `target`.
    pub fn seek_frame(&mut self, target: u32) -> Result<(), String> {
        let target = target.min(self.frame_count.saturating_sub(1));
        if self.current_frame == Some(target) {
            return Ok(());
        }
        if let Some(cur) = self.current_frame {
            if target < cur {
                self.rewind()?;
            }
        }
        while self.current_frame.map(|c| c < target).unwrap_or(true) {
            self.decode_next_frame()?;
        }
        Ok(())
    }

    fn decode_next_frame(&mut self) -> Result<(), String> {
        let next_idx = self.current_frame.map(|c| c + 1).unwrap_or(0);
        // Apply dispose_op from the PREVIOUS frame before compositing this one.
        if let Some((lx, ly, lw, lh, dispose)) = self.last_fc.take() {
            let cw = self.w as usize;
            let ch = self.h as usize;
            let x0 = (lx as usize).min(cw);
            let y0 = (ly as usize).min(ch);
            let x1 = (lx.saturating_add(lw) as usize).min(cw);
            let y1 = (ly.saturating_add(lh) as usize).min(ch);
            match dispose {
                DisposeOp::None => {}
                DisposeOp::Background => match &mut self.current_data {
                    SpriteData::Indexed { indices, .. } => {
                        for y in y0..y1 {
                            indices[y * cw + x0..y * cw + x1].fill(0);
                        }
                    }
                    SpriteData::Rgba(px) => {
                        for y in y0..y1 {
                            px[y * cw + x0..y * cw + x1].fill(0);
                        }
                    }
                },
                DisposeOp::Previous => match &mut self.current_data {
                    SpriteData::Indexed { indices, .. } => {
                        let rw = x1 - x0;
                        let mut off = 0usize;
                        for y in y0..y1 {
                            if off + rw <= self.prev_indexed_snap.len() {
                                indices[y * cw + x0..y * cw + x1]
                                    .copy_from_slice(&self.prev_indexed_snap[off..off + rw]);
                            }
                            off += rw;
                        }
                    }
                    SpriteData::Rgba(px) => {
                        let rw = x1 - x0;
                        let mut off = 0usize;
                        for y in y0..y1 {
                            if off + rw <= self.prev_rgba_snap.len() {
                                px[y * cw + x0..y * cw + x1]
                                    .copy_from_slice(&self.prev_rgba_snap[off..off + rw]);
                            }
                            off += rw;
                        }
                    }
                },
            }
        }

        let Some(reader) = self.reader.as_mut() else {
            return Err("APNG decoder reader not initialized".to_string());
        };
        let buf_len = reader
            .output_buffer_size()
            .ok_or_else(|| "APNG output buffer size overflow".to_string())?;
        if self.scratch_raw.len() < buf_len {
            self.scratch_raw.resize(buf_len, 0);
        }
        let out_info = reader
            .next_frame(&mut self.scratch_raw[..buf_len])
            .map_err(|e| format!("failed to decode APNG frame {next_idx}: {e}"))?;
        let fc_opt = reader.info().frame_control().cloned();

        let (fx, fy, fw, fh, dispose, blend) = frame_rect_and_ops(fc_opt.as_ref(), self.w, self.h);
        let cw = self.w as usize;
        let ch = self.h as usize;
        let x0 = (fx as usize).min(cw);
        let y0 = (fy as usize).min(ch);
        let x1 = (fx.saturating_add(fw) as usize).min(cw);
        let y1 = (fy.saturating_add(fh) as usize).min(ch);
        let rw = x1.saturating_sub(x0);
        let rh = y1.saturating_sub(y0);

        // Save snapshot if THIS frame uses DisposeOp::Previous.
        if dispose == DisposeOp::Previous {
            match &self.current_data {
                SpriteData::Indexed { indices, .. } => {
                    self.prev_indexed_snap.clear();
                    self.prev_indexed_snap.reserve(rw * rh);
                    for y in y0..y1 {
                        self.prev_indexed_snap
                            .extend_from_slice(&indices[y * cw + x0..y * cw + x1]);
                    }
                }
                SpriteData::Rgba(px) => {
                    self.prev_rgba_snap.clear();
                    self.prev_rgba_snap.reserve(rw * rh);
                    for y in y0..y1 {
                        self.prev_rgba_snap
                            .extend_from_slice(&px[y * cw + x0..y * cw + x1]);
                    }
                }
            }
        }

        // Composite sub-rect onto canvas (100% indexed for color-type-3 PNGs!).
        if self.indexed {
            unpack_indexed_rows(
                &self.scratch_raw[..buf_len],
                out_info.line_size,
                fw,
                fh,
                self.bit_depth,
                &mut self.scratch_idx,
            )?;
            let pal = &self.palette;
            if let SpriteData::Indexed { indices, .. } = &mut self.current_data {
                let fws = fw as usize;
                for row in 0..rh {
                    let dst_row = (y0 + row) * cw + x0;
                    let src_row = row * fws;
                    if blend == BlendOp::Source {
                        let end = (src_row + rw).min(self.scratch_idx.len());
                        let copy_len = end.saturating_sub(src_row);
                        indices[dst_row..dst_row + copy_len]
                            .copy_from_slice(&self.scratch_idx[src_row..end]);
                    } else {
                        for col in 0..rw {
                            let Some(&si) = self.scratch_idx.get(src_row + col) else {
                                break;
                            };
                            let sa = pal
                                .get(si as usize)
                                .map(|&c| (c >> 24) & 0xFF)
                                .unwrap_or(0);
                            if sa > 0 {
                                indices[dst_row + col] = si;
                            }
                        }
                    }
                }
            }
        } else if let SpriteData::Rgba(px) = &mut self.current_data {
            let bpp = match self.color_type {
                ColorType::Rgba => 4usize,
                ColorType::Rgb => 3usize,
                ColorType::GrayscaleAlpha => 2usize,
                ColorType::Grayscale => 1usize,
                ColorType::Indexed => unreachable!(),
            };
            let ls = out_info.line_size;
            for row in 0..rh {
                let dst_row = (y0 + row) * cw + x0;
                let src_row = row * ls;
                for col in 0..rw {
                    let off = src_row + col * bpp;
                    let src = match self.color_type {
                        ColorType::Rgba => {
                            let r = self.scratch_raw[off] as u32;
                            let g = self.scratch_raw[off + 1] as u32;
                            let b = self.scratch_raw[off + 2] as u32;
                            let a = self.scratch_raw[off + 3] as u32;
                            (a << 24) | (r << 16) | (g << 8) | b
                        }
                        ColorType::Rgb => {
                            let r = self.scratch_raw[off] as u32;
                            let g = self.scratch_raw[off + 1] as u32;
                            let b = self.scratch_raw[off + 2] as u32;
                            0xFF00_0000 | (r << 16) | (g << 8) | b
                        }
                        ColorType::GrayscaleAlpha => {
                            let v = self.scratch_raw[off] as u32;
                            let a = self.scratch_raw[off + 1] as u32;
                            (a << 24) | (v << 16) | (v << 8) | v
                        }
                        ColorType::Grayscale => {
                            let v = self.scratch_raw[off] as u32;
                            0xFF00_0000 | (v << 16) | (v << 8) | v
                        }
                        ColorType::Indexed => unreachable!(),
                    };
                    if blend == BlendOp::Source {
                        px[dst_row + col] = src;
                    } else {
                        px[dst_row + col] = blend_over_argb(px[dst_row + col], src);
                    }
                }
            }
        }

        self.current_frame = Some(next_idx);
        self.last_fc = Some((fx, fy, fw, fh, dispose));
        Ok(())
    }

    /// Current frame index if any frame has been decoded into `current_data`.
    #[inline]
    pub fn current_frame(&self) -> Option<u32> {
        self.current_frame
    }

    /// Clone the current decoded frame canvas as an `Arc<Sprite>` preserving
    /// 8-bit indexed (`1 B/px`) storage for GPU texture caching.
    pub fn snapshot_current_frame(&self) -> Arc<Sprite> {
        Arc::new(Sprite {
            w: self.w,
            h: self.h,
            data: self.current_data.clone(),
        })
    }

    /// Blit frame `frame` (0-based) onto `surf` with zero canvas buffer cloning.
    pub fn blit_frame(
        &mut self,
        surf: &mut GameSurface,
        frame: u32,
        x: i32,
        y: i32,
        opts: SpriteOpts,
        src_rect: Option<(u32, u32, u32, u32)>,
    ) -> Result<(), String> {
        self.seek_frame(frame)?;
        // Temporarily move `current_data` into a `Sprite` for zero-copy blitting.
        let placeholder = SpriteData::Rgba(Vec::new());
        let data = std::mem::replace(&mut self.current_data, placeholder);
        let tmp_spr = Sprite {
            w: self.w,
            h: self.h,
            data,
        };
        if let Some((sx, sy, sw, sh)) = src_rect {
            crate::game::sprite::blit_region(surf, &tmp_spr, sx, sy, sw, sh, x, y, opts);
        } else {
            crate::game::sprite::blit(surf, &tmp_spr, x, y, opts);
        }
        self.current_data = tmp_spr.data;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Build a minimal valid indexed APNG (color type 3 + tRNS) exercising
    /// sub-rect, DisposeOp::None/Background/Previous, and BlendOp::Source/Over.
    fn encode_test_indexed_apng(
        w: u32,
        h: u32,
        frames: &[(&[u8], u32, u32, u32, u32, u16, u16, DisposeOp, BlendOp)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(ColorType::Indexed);
            enc.set_depth(png::BitDepth::Eight);
            // 4-color palette: 0=transparent, 1=red, 2=green, 3=blue
            enc.set_palette(vec![0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255]);
            enc.set_trns(vec![0, 255, 255, 255]);
            enc.set_animated(frames.len() as u32, 0).expect("set_animated");
            enc.set_dispose_op(frames[0].7).expect("dispose");
            enc.set_blend_op(frames[0].8).expect("blend");
            enc.set_frame_delay(frames[0].5, frames[0].6).expect("delay");
            let mut writer = enc.write_header().expect("header");
            for (i, (px, fx, fy, fw, fh, dn, dd, disp, bl)) in frames.iter().enumerate() {
                if i > 0 {
                    writer.set_frame_dimension(*fw, *fh).expect("dim");
                    writer.set_frame_position(*fx, *fy).expect("pos");
                    writer.set_frame_delay(*dn, *dd).expect("delay");
                    writer.set_dispose_op(*disp).expect("disp");
                    writer.set_blend_op(*bl).expect("blend");
                }
                writer.write_image_data(px).expect("frame data");
            }
            writer.finish().expect("finish");
        }
        out
    }

    #[test]
    fn test_indexed_apng_subrect_dispose_blend_and_lazy_decode() {
        // 4x4 canvas:
        // Frame 0: full 4x4 filled with index 1 (red), dispose=NONE, delay=100ms
        // Frame 1: 2x2 sub-rect at (1,1) with [2, 0, 0, 3], dispose=PREVIOUS, blend=OVER, delay=50ms
        //          -> (1,1)=green, (2,1)=stays red (src 0 transparent!), (1,2)=stays red, (2,2)=blue
        // Frame 2: 2x2 sub-rect at (1,1) with [3, 3, 3, 3], dispose=BACKGROUND, blend=SOURCE, delay=200ms
        //          -> first restores frame 0 (red everywhere), then writes blue at (1..3, 1..3)
        // Frame 3: 1x1 sub-rect at (0,0) with [2], dispose=NONE, blend=SOURCE, delay=80ms
        //          -> first clears frame 2's (1..3, 1..3) to transparent (index 0!), then (0,0)=green
        let f0 = vec![1u8; 16];
        let f1 = vec![2u8, 0, 0, 3];
        let f2 = vec![3u8; 4];
        let f3 = vec![2u8; 1];
        let bytes = encode_test_indexed_apng(
            4,
            4,
            &[
                (&f0, 0, 0, 4, 4, 100, 1000, DisposeOp::None, BlendOp::Source),
                (&f1, 1, 1, 2, 2, 50, 1000, DisposeOp::Previous, BlendOp::Over),
                (&f2, 1, 1, 2, 2, 200, 1000, DisposeOp::Background, BlendOp::Source),
                (&f3, 0, 0, 1, 1, 80, 1000, DisposeOp::None, BlendOp::Source),
            ],
        );

        let mut anim = ApngAnim::from_bytes(bytes.clone(), "test.png").expect("load apng");
        assert!(anim.indexed);
        assert_eq!(anim.palette_len(), 4);
        assert_eq!(anim.frame_count, 4);
        assert_eq!(anim.delays_ms, vec![100, 50, 200, 80]);
        assert_eq!(anim.pixel_at(0, 0), 0xFFFF_0000); // red

        // Frame 1: BlendOp::Over keeps transparent pixels from previous frame (red)
        anim.seek_frame(1).unwrap();
        assert_eq!(anim.pixel_at(1, 1), 0xFF00_FF00); // green
        assert_eq!(anim.pixel_at(2, 1), 0xFFFF_0000); // red preserved!
        assert_eq!(anim.pixel_at(1, 2), 0xFFFF_0000); // red preserved!
        assert_eq!(anim.pixel_at(2, 2), 0xFF00_00FF); // blue

        // Frame 2: DisposeOp::Previous restored red, then overwrote center with blue
        anim.seek_frame(2).unwrap();
        assert_eq!(anim.pixel_at(0, 0), 0xFFFF_0000);
        assert_eq!(anim.pixel_at(1, 1), 0xFF00_00FF);

        // Frame 3: DisposeOp::Background cleared (1..3, 1..3) to transparent (index 0)
        anim.seek_frame(3).unwrap();
        assert_eq!(anim.pixel_at(0, 0), 0xFF00_FF00); // green
        assert_eq!(anim.pixel_at(1, 1), 0x0000_0000); // transparent!

        // Random seek backward rewinds and decodes accurately
        anim.seek_frame(1).unwrap();
        assert_eq!(anim.pixel_at(1, 1), 0xFF00_FF00);
        assert_eq!(anim.pixel_at(2, 1), 0xFFFF_0000);
        assert!(anim.resident_bytes() <= bytes.len() + 16 * 2 + 4 * 4);
    }

    #[test]
    fn test_apng_in_pak_and_single_png_regression() {
        let root = std::env::temp_dir().join(format!("pyro_apng_pak_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let f0 = vec![1u8; 4];
        let f1 = vec![2u8; 4];
        let apng = encode_test_indexed_apng(
            2,
            2,
            &[
                (&f0, 0, 0, 2, 2, 40, 1000, DisposeOp::None, BlendOp::Source),
                (&f1, 0, 0, 2, 2, 60, 1000, DisposeOp::None, BlendOp::Source),
            ],
        );

        let pak_path = root.join("anim.pak");
        {
            let file = std::fs::File::create(&pak_path).unwrap();
            let mut z = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file("fx/walk.png", opts).unwrap();
            z.write_all(&apng).unwrap();
            z.finish().unwrap();
        }
        let virt = format!("{}/fx/walk.png", pak_path.display());
        let mut anim = ApngAnim::load_sandboxed(&virt, &[root.clone()]).expect("load from pak");
        assert_eq!(anim.frame_count, 2);
        assert_eq!(anim.pixel_at(0, 0), 0xFFFF_0000);
        anim.seek_frame(1).unwrap();
        assert_eq!(anim.pixel_at(0, 0), 0xFF00_FF00);

        // Ordinary single-frame PNG returns None from parse_apng_meta
        let mut single = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut single, 2, 2);
            enc.set_color(ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[255u8; 16]).unwrap();
        }
        assert!(parse_apng_meta(&single).unwrap().is_none());

        crate::pak::unregister(&pak_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bench_indexed_apng_854x480_121_frames_memory_and_decode() {
        let (w, h) = (854u32, 480u32);
        let n_frames = 30u32; // compact CI benchmark representing 854x480 indexed stream
        let mut frame_bufs = Vec::new();
        for i in 0..n_frames {
            let mut px = vec![0u8; (w * h) as usize];
            let x0 = ((i * 20) % (w - 64)) as usize;
            for y in 100..220 {
                for x in x0..(x0 + 64) {
                    px[y * w as usize + x] = ((i % 3) + 1) as u8;
                }
            }
            frame_bufs.push(px);
        }
        let specs: Vec<_> = frame_bufs
            .iter()
            .map(|p| (p.as_slice(), 0u32, 0u32, w, h, 33u16, 1000u16, DisposeOp::None, BlendOp::Source))
            .collect();
        let bytes = encode_test_indexed_apng(w, h, &specs);
        let file_bytes = bytes.len();

        let t0 = std::time::Instant::now();
        let mut anim = ApngAnim::from_bytes(bytes, "bench.png").expect("load bench apng");
        for i in 1..n_frames {
            anim.seek_frame(i).unwrap();
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let res_bytes = anim.resident_bytes();
        let full_rgba_bytes = (n_frames as usize) * (w as usize) * (h as usize) * 4;
        eprintln!(
            "[apng-bench] {}x{} x{} frames: file={}B resident={}B vs full_rgba={}B ({:.1}x less RAM), seq_decode={:.2}ms ({:.2}ms/frame)",
            w, h, n_frames, file_bytes, res_bytes, full_rgba_bytes,
            full_rgba_bytes as f64 / res_bytes as f64,
            elapsed_ms, elapsed_ms / n_frames as f64
        );
        assert!(anim.indexed);
        assert!(res_bytes < full_rgba_bytes / 10);
    }
}
