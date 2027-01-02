//! Sprite decoding, LRU cache, and software blitting with blend modes for `pyro.game`.
//!
//! Sprite pixels are stored as straight ARGB (`0xAARRGGBB`) packed `u32` values.
//! Destination `GameSurface.fb` stores `0x00RRGGBB` matching `softbuffer 0.4`.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::game::{pack_rgb, BlendMode, GameSurface};

pub const DEFAULT_CACHE_CAP: usize = 128;

/// Pixel storage for a `Sprite`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpriteData {
    /// Full 32-bit straight ARGB (`0xAARRGGBB`) — existing RGBA PNG/WebP path.
    Rgba(Vec<u32>),
    /// 8-bit indexed palette sprite (1 byte/pixel + per-image ARGB palette).
    /// Keeps resident memory ~4x smaller for PNG color-type-3 indexed sprites.
    Indexed {
        indices: Vec<u8>,
        palette: Vec<u32>,
    },
}

/// Sprite pixel buffer: either 32-bit straight ARGB or 8-bit indexed + palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sprite {
    pub w: u32,
    pub h: u32,
    pub data: SpriteData,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpriteOpts {
    pub flip_x: bool,
    pub flip_y: bool,
    pub alpha: f32, // 0.0..=1.0, clamped
    pub sx: f32,    // scale x (>0, default 1.0)
    pub sy: f32,    // scale y (>0, default 1.0)
    pub gain: f32,      // brightness multiplier (>= 0, default 1.0)
    pub tint: [f32; 3], // multiplicative RGB tint (0..=1, default white)
}

impl Default for SpriteOpts {
    fn default() -> Self {
        Self {
            flip_x: false,
            flip_y: false,
            alpha: 1.0,
            sx: 1.0,
            sy: 1.0,
            gain: 1.0,
            tint: [1.0, 1.0, 1.0],
        }
    }
}

/// Q8 fixed-point light multipliers (tint * gain). Identity = 256 per channel.
#[inline]
fn light_q8(opts: &SpriteOpts) -> Option<(u32, u32, u32)> {
    let gain = if opts.gain.is_finite() && opts.gain >= 0.0 {
        opts.gain
    } else {
        1.0
    };
    let t = |i: usize| {
        let v = opts.tint[i];
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            1.0
        }
    };
    let mr = (t(0) * gain * 256.0).round().clamp(0.0, 65535.0) as u32;
    let mg = (t(1) * gain * 256.0).round().clamp(0.0, 65535.0) as u32;
    let mb = (t(2) * gain * 256.0).round().clamp(0.0, 65535.0) as u32;
    if mr == 256 && mg == 256 && mb == 256 {
        None
    } else {
        Some((mr, mg, mb))
    }
}

#[inline]
fn apply_light_q8(px: u32, m: (u32, u32, u32)) -> u32 {
    let (a, r, g, b) = unpack_argb(px);
    let lr = ((r as u32 * m.0 + 128) >> 8).min(255) as u32;
    let lg = ((g as u32 * m.1 + 128) >> 8).min(255) as u32;
    let lb = ((b as u32 * m.2 + 128) >> 8).min(255) as u32;
    ((a as u32) << 24) | (lr << 16) | (lg << 8) | lb
}

/// Bounded LRU cache of decoded sprites keyed by canonical path or `.pak` entry key.
pub struct SpriteCache {
    cap: usize,
    entries: HashMap<String, Arc<Sprite>>,
    order: VecDeque<String>,
}

impl SpriteCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn load_png_sandboxed(
        &mut self,
        raw: &str,
        roots: &[PathBuf],
    ) -> Result<Arc<Sprite>, String> {
        if let Some((pak_path, inner_rel)) = crate::pak::split_pak_path(raw) {
            let norm = crate::pak::normalize_entry_path(&inner_rel)?;
            let supported = Path::new(&norm)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("webp"));
            if !supported {
                return Err("only .png and .webp sprites are supported".to_string());
            }
            let archive = crate::pak::open_or_get_under_roots(&pak_path, roots)?;
            let stack_opt = crate::pak::get_stack_for_pak_path(&archive.canonical_path);
            let (key, bytes) = if let Some(stack) = stack_opt {
                let layer_idx = stack
                    .resolve_entry_layer(&norm)
                    .ok_or_else(|| format!("entry not found in pak stack '{}': {norm}", stack.plugin_name))?;
                let layer_tag = stack
                    .layer_canonical_path(layer_idx)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| format!("layer{layer_idx}"));
                let cache_key = format!("stack:{}#{layer_tag}::{norm}", stack.plugin_name);
                if let Some(existing) = self.entries.get(&cache_key) {
                    let hit = Arc::clone(existing);
                    self.touch(&cache_key);
                    return Ok(hit);
                }
                (cache_key, stack.read_bytes(&norm)?)
            } else {
                let cache_key = format!("{}::{norm}", archive.canonical_path.display());
                if let Some(existing) = self.entries.get(&cache_key) {
                    let hit = Arc::clone(existing);
                    self.touch(&cache_key);
                    return Ok(hit);
                }
                (cache_key, archive.read_bytes(&norm)?)
            };
            let sprite = Arc::new(Sprite::load_from_bytes(&bytes, raw)?);
            self.insert_lru(key, Arc::clone(&sprite));
            return Ok(sprite);
        }

        let canon = crate::pixel_layer::resolve_image_path(raw, roots)?;
        let key = canon.to_string_lossy().into_owned();
        if let Some(existing) = self.entries.get(&key) {
            let hit = Arc::clone(existing);
            self.touch(&key);
            return Ok(hit);
        }
        let sprite = Arc::new(Sprite::load_png(&canon)?);
        self.insert_lru(key, Arc::clone(&sprite));
        Ok(sprite)
    }

    fn insert_lru(&mut self, key: String, sprite: Arc<Sprite>) {
        if self.entries.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, sprite);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|p| p == key) {
            if let Some(k) = self.order.remove(pos) {
                self.order.push_back(k);
            }
        }
    }
}

impl Sprite {
    /// Build a sprite from tightly packed RGBA8 bytes (`len == w * h * 4`).
    pub fn from_rgba(w: u32, h: u32, rgba: &[u8]) -> Result<Self, String> {
        let expected = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "sprite dimensions overflow".to_string())?;
        if rgba.len() != expected {
            return Err(format!(
                "invalid RGBA buffer length: expected {expected}, got {}",
                rgba.len()
            ));
        }
        let mut px = Vec::with_capacity((w as usize) * (h as usize));
        for ch in rgba.chunks_exact(4) {
            let a = ch[3] as u32;
            let r = ch[0] as u32;
            let g = ch[1] as u32;
            let b = ch[2] as u32;
            px.push((a << 24) | (r << 16) | (g << 8) | b);
        }
        Ok(Self {
            w,
            h,
            data: SpriteData::Rgba(px),
        })
    }

    /// Return the straight ARGB (`0xAARRGGBB`) value of flat pixel `idx`.
    #[inline]
    pub fn pixel_at(&self, idx: usize) -> u32 {
        match &self.data {
            SpriteData::Rgba(px) => px.get(idx).copied().unwrap_or(0),
            SpriteData::Indexed { indices, palette } => indices
                .get(idx)
                .and_then(|&pi| palette.get(pi as usize).copied())
                .unwrap_or(0),
        }
    }

    /// `true` if stored as 1 byte/pixel indexed data + per-image palette.
    #[inline]
    pub fn is_indexed(&self) -> bool {
        matches!(self.data, SpriteData::Indexed { .. })
    }

    /// Number of palette entries (`0` for RGBA sprites).
    #[inline]
    pub fn palette_len(&self) -> usize {
        match &self.data {
            SpriteData::Rgba(_) => 0,
            SpriteData::Indexed { palette, .. } => palette.len(),
        }
    }

    /// Approximate resident heap bytes for pixel + palette storage.
    #[inline]
    pub fn resident_bytes(&self) -> usize {
        match &self.data {
            SpriteData::Rgba(px) => px.len() * std::mem::size_of::<u32>(),
            SpriteData::Indexed { indices, palette } => {
                indices.len() + palette.len() * std::mem::size_of::<u32>()
            }
        }
    }

    /// Materialize a temporary straight ARGB buffer (used only by infrequent helpers
    /// such as extracting a palette from a palette PNG).
    pub fn to_argb_vec(&self) -> Vec<u32> {
        match &self.data {
            SpriteData::Rgba(px) => px.clone(),
            SpriteData::Indexed { indices, palette } => indices
                .iter()
                .map(|&pi| palette.get(pi as usize).copied().unwrap_or(0))
                .collect(),
        }
    }

    /// Decode a color-type-3 (indexed) PNG directly into 1-byte-per-pixel + palette
    /// storage **without** expanding to RGBA. Returns `Ok(None)` for non-indexed PNGs.
    pub fn try_load_indexed_png(bytes: &[u8], label: &str) -> Result<Option<Self>, String> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        // CRITICAL: keep palette indexed rather than expanding to RGB/RGBA.
        decoder.set_transformations(png::Transformations::IDENTITY);
        let mut reader = decoder
            .read_info()
            .map_err(|e| format!("failed to read PNG header for {label}: {e}"))?;
        let info = reader.info();
        if info.color_type != png::ColorType::Indexed {
            return Ok(None);
        }
        let w = info.width;
        let h = info.height;
        let bit_depth = info.bit_depth as u8;
        let raw_pal = info
            .palette
            .as_ref()
            .ok_or_else(|| format!("indexed PNG {label} is missing PLTE chunk"))?;
        if raw_pal.len() < 3 {
            return Err(format!("indexed PNG {label} has empty PLTE chunk"));
        }
        let pal_count = (raw_pal.len() / 3).min(256);
        let trns = info.trns.as_deref().unwrap_or(&[]);
        let mut palette = Vec::with_capacity(pal_count);
        for i in 0..pal_count {
            let r = raw_pal[i * 3] as u32;
            let g = raw_pal[i * 3 + 1] as u32;
            let b = raw_pal[i * 3 + 2] as u32;
            let a = trns.get(i).copied().unwrap_or(255) as u32;
            palette.push((a << 24) | (r << 16) | (g << 8) | b);
        }

        let buf_len = reader
            .output_buffer_size()
            .ok_or_else(|| format!("indexed PNG {label} output buffer size overflow"))?;
        let mut raw = vec![0u8; buf_len];
        let frame_info = reader
            .next_frame(&mut raw)
            .map_err(|e| format!("failed to decode indexed PNG frame for {label}: {e}"))?;
        let row_bytes = frame_info.line_size;
        let expected_px = (w as usize)
            .checked_mul(h as usize)
            .ok_or_else(|| format!("sprite dimensions overflow for {label}"))?;

        let indices = match bit_depth {
            8 => {
                if row_bytes == w as usize && raw.len() >= expected_px {
                    raw.truncate(expected_px);
                    raw
                } else {
                    let mut out = Vec::with_capacity(expected_px);
                    for y in 0..h as usize {
                        let start = y * row_bytes;
                        let end = (start + w as usize).min(raw.len());
                        if start >= raw.len() {
                            break;
                        }
                        out.extend_from_slice(&raw[start..end]);
                    }
                    out
                }
            }
            1 | 2 | 4 => {
                let mask = (1u8 << bit_depth) - 1;
                let pixels_per_byte = (8 / bit_depth) as usize;
                let mut out = Vec::with_capacity(expected_px);
                for y in 0..h as usize {
                    let row_start = y * row_bytes;
                    let mut written = 0usize;
                    for b_off in 0..row_bytes {
                        let Some(&byte) = raw.get(row_start + b_off) else {
                            break;
                        };
                        for k in 0..pixels_per_byte {
                            if written >= w as usize {
                                break;
                            }
                            let shift = 8 - bit_depth * (k as u8 + 1);
                            out.push((byte >> shift) & mask);
                            written += 1;
                        }
                    }
                }
                out
            }
            other => {
                return Err(format!(
                    "unsupported indexed PNG bit depth {other} for {label}"
                ));
            }
        };

        Ok(Some(Self {
            w,
            h,
            data: SpriteData::Indexed { indices, palette },
        }))
    }

    /// Decode a PNG or WebP image from encoded bytes (magic-byte detected).
    /// Color-type-3 indexed PNGs stay in 1-byte/pixel + per-image palette storage;
    /// RGBA PNGs and WebP images keep the existing straight-ARGB path unchanged.
    pub fn load_from_bytes(bytes: &[u8], label: &str) -> Result<Self, String> {
        let format = image::guess_format(bytes)
            .map_err(|e| format!("failed to detect image format for {label}: {e}"))?;
        if !matches!(format, image::ImageFormat::Png | image::ImageFormat::WebP) {
            return Err(format!(
                "unsupported sprite format {format:?} for {label} (only PNG/WebP supported)"
            ));
        }
        if format == image::ImageFormat::Png {
            if let Some(indexed) = Self::try_load_indexed_png(bytes, label)? {
                return Ok(indexed);
            }
        }
        let img = image::load_from_memory_with_format(bytes, format)
            .map_err(|e| format!("failed to decode sprite {label}: {e}"))?
            .to_rgba8();
        let (w, h) = img.dimensions();
        Self::from_rgba(w, h, img.as_raw())
    }

    /// Decode a PNG or WebP file from disk into straight ARGB (`0xAARRGGBB`).
    /// Keeps the historical `load_png` name for internal callers; detects format by magic bytes.
    pub fn load_png(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("failed to read sprite {}: {e}", path.display()))?;
        Self::load_from_bytes(&bytes, &path.display().to_string())
    }
}

#[inline]
fn clamp_alpha(a: f32) -> f32 {
    if a.is_nan() {
        0.0
    } else {
        a.clamp(0.0, 1.0)
    }
}

#[inline]
fn is_integer_scale(s: f32) -> bool {
    s.is_finite() && s >= 1.0 && (s - s.round()).abs() < 1e-4
}

#[inline]
fn unpack_argb(px: u32) -> (u8, u8, u8, u8) {
    (
        ((px >> 24) & 0xFF) as u8,
        ((px >> 16) & 0xFF) as u8,
        ((px >> 8) & 0xFF) as u8,
        (px & 0xFF) as u8,
    )
}

#[inline]
fn unpack_rgb(px: u32) -> (u8, u8, u8) {
    (
        ((px >> 16) & 0xFF) as u8,
        ((px >> 8) & 0xFF) as u8,
        (px & 0xFF) as u8,
    )
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

#[inline]
fn sample_bilinear_region(
    sprite: &Sprite,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    fx: f32,
    fy: f32,
) -> u32 {
    let max_x = rx + rw - 1;
    let max_y = ry + rh - 1;
    let x0 = (fx.floor() as i32).clamp(rx as i32, max_x as i32) as u32;
    let y0 = (fy.floor() as i32).clamp(ry as i32, max_y as i32) as u32;
    let x1 = (x0 + 1).min(max_x);
    let y1 = (y0 + 1).min(max_y);
    let tx = (fx - x0 as f32).clamp(0.0, 1.0);
    let ty = (fy - y0 as f32).clamp(0.0, 1.0);

    let sw = sprite.w as usize;
    let p00 = sprite.pixel_at((y0 as usize) * sw + (x0 as usize));
    let p10 = sprite.pixel_at((y0 as usize) * sw + (x1 as usize));
    let p01 = sprite.pixel_at((y1 as usize) * sw + (x0 as usize));
    let p11 = sprite.pixel_at((y1 as usize) * sw + (x1 as usize));

    let ch = |shift: u32| -> u32 {
        let top = lerp_u8(
            ((p00 >> shift) & 0xFF) as u8,
            ((p10 >> shift) & 0xFF) as u8,
            tx,
        );
        let bot = lerp_u8(
            ((p01 >> shift) & 0xFF) as u8,
            ((p11 >> shift) & 0xFF) as u8,
            tx,
        );
        lerp_u8(top, bot, ty) as u32
    };
    (ch(24) << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

#[inline]
fn blend_onto_rgb(dst: u32, src_argb: u32, alpha_mult: f32, mode: BlendMode) -> u32 {
    let (sa_raw, sr, sg, sb) = unpack_argb(src_argb);
    let sa = ((sa_raw as f32) * alpha_mult).round().clamp(0.0, 255.0) as u32;
    match mode {
        BlendMode::None => pack_rgb(sr, sg, sb),
        BlendMode::Alpha => {
            if sa == 0 {
                return dst;
            }
            if sa == 255 {
                return pack_rgb(sr, sg, sb);
            }
            let (dr, dg, db) = unpack_rgb(dst);
            let inv = 255 - sa;
            let r = ((sr as u32 * sa + dr as u32 * inv + 127) / 255) as u8;
            let g = ((sg as u32 * sa + dg as u32 * inv + 127) / 255) as u8;
            let b = ((sb as u32 * sa + db as u32 * inv + 127) / 255) as u8;
            pack_rgb(r, g, b)
        }
        BlendMode::Add => {
            if sa == 0 {
                return dst;
            }
            let (dr, dg, db) = unpack_rgb(dst);
            let r = (dr as u32 + (sr as u32 * sa + 127) / 255).min(255) as u8;
            let g = (dg as u32 + (sg as u32 * sa + 127) / 255).min(255) as u8;
            let b = (db as u32 + (sb as u32 * sa + 127) / 255).min(255) as u8;
            pack_rgb(r, g, b)
        }
        BlendMode::Mul => {
            if sa == 0 {
                return dst;
            }
            let (dr, dg, db) = unpack_rgb(dst);
            let mr = (dr as u32 * sr as u32 + 127) / 255;
            let mg = (dg as u32 * sg as u32 + 127) / 255;
            let mb = (db as u32 * sb as u32 + 127) / 255;
            if sa == 255 {
                return pack_rgb(mr as u8, mg as u8, mb as u8);
            }
            let inv = 255 - sa;
            let r = ((mr * sa + dr as u32 * inv + 127) / 255) as u8;
            let g = ((mg * sa + dg as u32 * inv + 127) / 255) as u8;
            let b = ((mb * sa + db as u32 * inv + 127) / 255) as u8;
            pack_rgb(r, g, b)
        }
    }
}

#[inline]
fn clip_bounds(surf: &GameSurface) -> (i32, i32, i32, i32) {
    let (sw, sh) = (surf.w as i32, surf.h as i32);
    match surf.clip {
        None => (0, 0, sw, sh),
        Some(c) => {
            let x0 = c.x.max(0).min(sw);
            let y0 = c.y.max(0).min(sh);
            let x1 = c.x.saturating_add(c.w as i32).max(x0).min(sw);
            let y1 = c.y.saturating_add(c.h as i32).max(y0).min(sh);
            (x0, y0, x1, y1)
        }
    }
}

/// Blit full sprite onto `surf` at `(x, y)` respecting `surf.blend`, `surf.clip`, and `opts`.
/// Integer scale (`sx`/`sy` close to integer `>= 1`) uses nearest-neighbor; fractional uses bilinear.
pub fn blit(surf: &mut GameSurface, sprite: &Sprite, x: i32, y: i32, opts: SpriteOpts) {
    blit_region(surf, sprite, 0, 0, sprite.w, sprite.h, x, y, opts);
}

/// Blit sub-rectangle `(src_x, src_y, src_w, src_h)` of `sprite` onto `surf` at `(dx, dy)`.
#[allow(clippy::too_many_arguments)]
pub fn blit_region(
    surf: &mut GameSurface,
    sprite: &Sprite,
    src_x: u32,
    src_y: u32,
    src_w: u32,
    src_h: u32,
    dx: i32,
    dy: i32,
    opts: SpriteOpts,
) {
    if sprite.w == 0 || sprite.h == 0 || src_w == 0 || src_h == 0 {
        return;
    }
    if src_x >= sprite.w || src_y >= sprite.h {
        return;
    }
    let rw = src_w.min(sprite.w - src_x);
    let rh = src_h.min(sprite.h - src_y);
    if rw == 0 || rh == 0 {
        return;
    }
    let sx = if opts.sx.is_finite() && opts.sx > 0.0 {
        opts.sx
    } else {
        1.0
    };
    let sy = if opts.sy.is_finite() && opts.sy > 0.0 {
        opts.sy
    } else {
        1.0
    };
    let alpha_mult = clamp_alpha(opts.alpha);
    if alpha_mult <= 0.0 && surf.blend != BlendMode::None {
        return;
    }

    let dst_w = (rw as f32 * sx).round().max(1.0) as i32;
    let dst_h = (rh as f32 * sy).round().max(1.0) as i32;

    let (cx0, cy0, cx1, cy1) = clip_bounds(surf);
    let x0 = dx.max(cx0);
    let y0 = dy.max(cy0);
    let x1 = dx.saturating_add(dst_w).min(cx1);
    let y1 = dy.saturating_add(dst_h).min(cy1);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let use_nearest = surf.sprite_filter == crate::game::SpriteFilterMode::Crisp
        || (is_integer_scale(sx) && is_integer_scale(sy));
    let light = light_q8(&opts);
    let stride = surf.w as usize;
    let sw = sprite.w as usize;
    let mode = surf.blend;

    if use_nearest {
        let isx = sx.round() as u32;
        let isy = sy.round() as u32;
        match &sprite.data {
            SpriteData::Rgba(px_buf) => {
                for py in y0..y1 {
                    let local_y = (py - dy) as u32;
                    let oy = (local_y / isy).min(rh - 1);
                    let sy_idx = src_y + if opts.flip_y { rh - 1 - oy } else { oy };
                    let src_row = (sy_idx as usize) * sw;
                    let dst_row = (py as usize) * stride;
                    for px in x0..x1 {
                        let local_x = (px - dx) as u32;
                        let ox = (local_x / isx).min(rw - 1);
                        let sx_idx = src_x + if opts.flip_x { rw - 1 - ox } else { ox };
                        let mut src_px = px_buf[src_row + (sx_idx as usize)];
                        if let Some(m) = light {
                            src_px = apply_light_q8(src_px, m);
                        }
                        let dst_idx = dst_row + (px as usize);
                        surf.fb[dst_idx] =
                            blend_onto_rgb(surf.fb[dst_idx], src_px, alpha_mult, mode);
                    }
                }
            }
            SpriteData::Indexed { indices, palette } => {
                let pal_len = palette.len();
                for py in y0..y1 {
                    let local_y = (py - dy) as u32;
                    let oy = (local_y / isy).min(rh - 1);
                    let sy_idx = src_y + if opts.flip_y { rh - 1 - oy } else { oy };
                    let src_row = (sy_idx as usize) * sw;
                    let dst_row = (py as usize) * stride;
                    for px in x0..x1 {
                        let local_x = (px - dx) as u32;
                        let ox = (local_x / isx).min(rw - 1);
                        let sx_idx = src_x + if opts.flip_x { rw - 1 - ox } else { ox };
                        let pi = indices[src_row + (sx_idx as usize)] as usize;
                        if pi >= pal_len {
                            continue;
                        }
                        let mut src_px = palette[pi];
                        if (src_px >> 24) == 0 {
                            continue;
                        }
                        if let Some(m) = light {
                            src_px = apply_light_q8(src_px, m);
                        }
                        let dst_idx = dst_row + (px as usize);
                        surf.fb[dst_idx] =
                            blend_onto_rgb(surf.fb[dst_idx], src_px, alpha_mult, mode);
                    }
                }
            }
        }
    } else {
        let x_ratio = if dst_w > 1 {
            (rw - 1) as f32 / (dst_w - 1) as f32
        } else {
            0.0
        };
        let y_ratio = if dst_h > 1 {
            (rh - 1) as f32 / (dst_h - 1) as f32
        } else {
            0.0
        };
        for py in y0..y1 {
            let local_y = (py - dy) as f32;
            let mut fy = local_y * y_ratio;
            if opts.flip_y {
                fy = (rh - 1) as f32 - fy;
            }
            fy += src_y as f32;
            let dst_row = (py as usize) * stride;
            for px in x0..x1 {
                let local_x = (px - dx) as f32;
                let mut fx = local_x * x_ratio;
                if opts.flip_x {
                    fx = (rw - 1) as f32 - fx;
                }
                fx += src_x as f32;
                let mut src_px = sample_bilinear_region(sprite, src_x, src_y, rw, rh, fx, fy);
                if let Some(m) = light {
                    src_px = apply_light_q8(src_px, m);
                }
                let dst_idx = dst_row + (px as usize);
                surf.fb[dst_idx] = blend_onto_rgb(surf.fb[dst_idx], src_px, alpha_mult, mode);
            }
        }
    }
    surf.dirty = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::ClipRect;

    fn sprite_2x2() -> Sprite {
        let rgba = [
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 255, 255, // white
        ];
        Sprite::from_rgba(2, 2, &rgba).unwrap()
    }

    #[test]
    fn test_nearest_2x_scale() {
        let mut s = GameSurface::new(4, 4);
        s.clear([0, 0, 0, 255]);
        let sp = sprite_2x2();
        blit(
            &mut s,
            &sp,
            0,
            0,
            SpriteOpts {
                sx: 2.0,
                sy: 2.0,
                ..Default::default()
            },
        );
        assert_eq!(s.fb[0], 0xFF0000);
        assert_eq!(s.fb[1], 0xFF0000);
        assert_eq!(s.fb[4], 0xFF0000);
        assert_eq!(s.fb[2], 0x00FF00);
        assert_eq!(s.fb[8], 0x0000FF);
        assert_eq!(s.fb[15], 0xFFFFFF);
    }

    #[test]
    fn test_flip_x_and_flip_y() {
        let mut s = GameSurface::new(2, 2);
        let sp = sprite_2x2();
        blit(
            &mut s,
            &sp,
            0,
            0,
            SpriteOpts {
                flip_x: true,
                flip_y: false,
                ..Default::default()
            },
        );
        assert_eq!(s.fb[0], 0x00FF00);
        assert_eq!(s.fb[1], 0xFF0000);

        blit(
            &mut s,
            &sp,
            0,
            0,
            SpriteOpts {
                flip_x: false,
                flip_y: true,
                ..Default::default()
            },
        );
        assert_eq!(s.fb[0], 0x0000FF);
        assert_eq!(s.fb[1], 0xFFFFFF);
    }

    #[test]
    fn test_blend_modes_alpha_add_mul_none() {
        let sp = Sprite::from_rgba(1, 1, &[200, 100, 50, 255]).unwrap();

        // Alpha 0.5 over (0, 0, 0)
        let mut s = GameSurface::new(1, 1);
        s.blend = BlendMode::Alpha;
        s.clear([0, 0, 0, 255]);
        blit(
            &mut s,
            &sp,
            0,
            0,
            SpriteOpts {
                alpha: 0.5,
                ..Default::default()
            },
        );
        let (r, g, b) = unpack_rgb(s.fb[0]);
        assert!((r as i32 - 100).abs() <= 1);
        assert!((g as i32 - 50).abs() <= 1);
        assert!((b as i32 - 25).abs() <= 1);

        // Add over (100, 200, 10) -> (255, 255, 60)
        s.blend = BlendMode::Add;
        s.clear([100, 200, 10, 255]);
        blit(&mut s, &sp, 0, 0, SpriteOpts::default());
        assert_eq!(s.fb[0], pack_rgb(255, 255, 60));

        // Mul (200, 100, 50) over (255, 128, 255) -> (200, 50, 50)
        s.blend = BlendMode::Mul;
        s.clear([255, 128, 255, 255]);
        blit(&mut s, &sp, 0, 0, SpriteOpts::default());
        let (mr, mg, mb) = unpack_rgb(s.fb[0]);
        assert_eq!(mr, 200);
        assert!((mg as i32 - 50).abs() <= 1);
        assert_eq!(mb, 50);

        // None overwrites even with alpha=0
        s.blend = BlendMode::None;
        s.clear([10, 20, 30, 255]);
        blit(
            &mut s,
            &sp,
            0,
            0,
            SpriteOpts {
                alpha: 0.0,
                ..Default::default()
            },
        );
        assert_eq!(s.fb[0], pack_rgb(200, 100, 50));
    }

    #[test]
    fn test_bilinear_fractional_scale() {
        let sp = Sprite::from_rgba(
            2,
            2,
            &[
                0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255,
            ],
        )
        .unwrap();
        let mut s = GameSurface::new(3, 3);
        blit(
            &mut s,
            &sp,
            0,
            0,
            SpriteOpts {
                sx: 1.5,
                sy: 1.5,
                ..Default::default()
            },
        );
        let (r, _, _) = unpack_rgb(s.fb[1 * 3 + 1]);
        assert!(r >= 120 && r <= 136, "expected mid gray, got r={r}");
    }

    #[test]
    fn test_tint_and_gain_apply_per_pixel() {
        let mut s = GameSurface::new(2, 2);
        s.clear([0, 0, 0, 255]);
        let sp = sprite_2x2(); // red, green, blue, white
        blit(
            &mut s,
            &sp,
            0,
            0,
            SpriteOpts {
                tint: [1.0, 0.0, 0.0],
                ..Default::default()
            },
        );
        assert_eq!(s.fb[0], pack_rgb(255, 0, 0));
        assert_eq!(s.fb[1], pack_rgb(0, 0, 0));
        assert_eq!(s.fb[2], pack_rgb(0, 0, 0));
        assert_eq!(s.fb[3], pack_rgb(255, 0, 0));

        let mut s2 = GameSurface::new(2, 2);
        s2.clear([0, 0, 0, 255]);
        blit(
            &mut s2,
            &sp,
            0,
            0,
            SpriteOpts {
                gain: 0.5,
                ..Default::default()
            },
        );
        assert_eq!(s2.fb[0], pack_rgb(128, 0, 0));
        assert_eq!(s2.fb[3], pack_rgb(128, 128, 128));
    }

    #[test]
    fn test_default_opts_pixel_identical_to_pre_tint_path() {
        let mut s = GameSurface::new(2, 2);
        s.clear([0, 0, 0, 255]);
        let sp = sprite_2x2();
        blit(&mut s, &sp, 0, 0, SpriteOpts::default());
        assert_eq!(s.fb[0], pack_rgb(255, 0, 0));
        assert_eq!(s.fb[1], pack_rgb(0, 255, 0));
        assert_eq!(s.fb[2], pack_rgb(0, 0, 255));
        assert_eq!(s.fb[3], pack_rgb(255, 255, 255));
    }

    #[test]
    fn test_src_rect_draws_only_sub_region() {
        let mut s = GameSurface::new(2, 2);
        s.clear([0, 0, 0, 255]);
        let sp = sprite_2x2();
        blit_region(&mut s, &sp, 1, 0, 1, 1, 0, 0, SpriteOpts::default());
        assert_eq!(s.fb[0], pack_rgb(0, 255, 0));
        assert_eq!(s.fb[1], pack_rgb(0, 0, 0));
        assert_eq!(s.fb[2], pack_rgb(0, 0, 0));
    }

    #[test]
    fn test_src_rect_with_flip_and_scale() {
        let mut s = GameSurface::new(4, 4);
        s.clear([0, 0, 0, 255]);
        let sp = sprite_2x2();
        blit_region(
            &mut s,
            &sp,
            0,
            0,
            1,
            2,
            0,
            0,
            SpriteOpts {
                flip_y: true,
                sx: 2.0,
                sy: 1.0,
                ..Default::default()
            },
        );
        // Left column flipped: row0 = blue, row1 = red; x scaled 2x
        assert_eq!(s.fb[0], pack_rgb(0, 0, 255));
        assert_eq!(s.fb[1], pack_rgb(0, 0, 255));
        assert_eq!(s.fb[4], pack_rgb(255, 0, 0));
    }

    #[test]
    fn test_clip_respected() {
        let mut s = GameSurface::new(4, 4);
        s.clear([0, 0, 0, 255]);
        s.set_clip(Some(ClipRect {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        }));
        let sp = sprite_2x2();
        blit(
            &mut s,
            &sp,
            0,
            0,
            SpriteOpts {
                sx: 2.0,
                sy: 2.0,
                ..Default::default()
            },
        );
        assert_eq!(s.fb[0], 0);
        assert_eq!(s.fb[1 * 4 + 1], 0xFF0000);
        assert_eq!(s.fb[2 * 4 + 2], 0xFFFFFF);
        assert_eq!(s.fb[3 * 4 + 3], 0);
    }

    #[test]
    fn test_sprite_cache_lru_eviction() {
        let tmp = std::env::temp_dir().join("pyro_game_sprite_lru_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let write_png = |name: &str, rgb: [u8; 3]| -> PathBuf {
            let p = tmp.join(name);
            let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([rgb[0], rgb[1], rgb[2], 255]));
            img.save(&p).unwrap();
            p
        };

        let p1 = write_png("a.png", [255, 0, 0]);
        let p2 = write_png("b.png", [0, 255, 0]);
        let p3 = write_png("c.png", [0, 0, 255]);

        let mut cache = SpriteCache::new(2);
        let roots = vec![tmp.clone()];
        cache.load_png_sandboxed(p1.to_str().unwrap(), &roots).unwrap();
        cache.load_png_sandboxed(p2.to_str().unwrap(), &roots).unwrap();
        // Touch p1 so p2 becomes least-recently-used
        cache.load_png_sandboxed(p1.to_str().unwrap(), &roots).unwrap();
        assert_eq!(cache.len(), 2);
        cache.load_png_sandboxed(p3.to_str().unwrap(), &roots).unwrap();
        assert_eq!(cache.len(), 2);
        assert!(cache.entries.contains_key(std::fs::canonicalize(&p1).unwrap().to_string_lossy().as_ref()));
        assert!(!cache.entries.contains_key(std::fs::canonicalize(&p2).unwrap().to_string_lossy().as_ref()));
        assert!(cache.entries.contains_key(std::fs::canonicalize(&p3).unwrap().to_string_lossy().as_ref()));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_sprite_cache_loads_png_and_webp_from_pak() {
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!(
            "pyro_sprite_pak_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let make_encoded = |fmt: image::ImageFormat, rgba: [u8; 4]| -> Vec<u8> {
            let img = image::RgbaImage::from_pixel(4, 3, image::Rgba(rgba));
            let mut buf = std::io::Cursor::new(Vec::new());
            img.write_to(&mut buf, fmt).unwrap();
            buf.into_inner()
        };
        let png_bytes = make_encoded(image::ImageFormat::Png, [20, 120, 220, 255]);
        let webp_bytes = make_encoded(image::ImageFormat::WebP, [200, 60, 40, 255]);

        let pak_path = tmp.join("game.pak");
        {
            let file = std::fs::File::create(&pak_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.start_file("assets/hero.png", opts).unwrap();
            zip.write_all(&png_bytes).unwrap();
            zip.start_file("assets/bg.webp", opts).unwrap();
            zip.write_all(&webp_bytes).unwrap();
            zip.start_file("assets/bad.txt", opts).unwrap();
            zip.write_all(b"not an image").unwrap();
            zip.finish().unwrap();
        }

        let roots = vec![tmp.clone()];
        let mut cache = SpriteCache::new(4);
        let s_png = cache
            .load_png_sandboxed(&format!("{}/assets/hero.png", pak_path.display()), &roots)
            .unwrap();
        assert_eq!((s_png.w, s_png.h), (4, 3));
        assert!(!s_png.is_indexed());
        assert_eq!(s_png.pixel_at(0), 0xFF14_78DC);

        let s_webp = cache
            .load_png_sandboxed(&format!("{}/assets/bg.webp", pak_path.display()), &roots)
            .unwrap();
        assert_eq!((s_webp.w, s_webp.h), (4, 3));
        assert!(!s_webp.is_indexed());
        assert_eq!((s_webp.pixel_at(0) >> 24) & 0xFF, 255);

        // Cache hit on second load
        assert_eq!(cache.len(), 2);
        let s_webp2 = cache
            .load_png_sandboxed(&format!("{}/assets/bg.webp", pak_path.display()), &roots)
            .unwrap();
        assert!(Arc::ptr_eq(&s_webp, &s_webp2));

        // Reject unsupported extension and traversal
        assert!(cache
            .load_png_sandboxed(&format!("{}/assets/bad.txt", pak_path.display()), &roots)
            .is_err());
        assert!(cache
            .load_png_sandboxed(&format!("{}/../escape.png", pak_path.display()), &roots)
            .is_err());

        // Disk WebP direct load
        let disk_webp = tmp.join("direct.webp");
        std::fs::write(&disk_webp, &webp_bytes).unwrap();
        let s_disk = cache
            .load_png_sandboxed(disk_webp.to_str().unwrap(), &roots)
            .unwrap();
        assert_eq!((s_disk.w, s_disk.h), (4, 3));

        // Negative magic-byte check: fake .png/.webp extension with garbage bytes rejected
        let fake_png = tmp.join("fake.png");
        std::fs::write(&fake_png, b"not really a png").unwrap();
        assert!(cache
            .load_png_sandboxed(fake_png.to_str().unwrap(), &roots)
            .is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    #[ignore]
    fn bench_1280x720_software_blit() {
        let mut surf = GameSurface::new(1280, 720);
        let bg = Sprite {
            w: 1280,
            h: 720,
            data: SpriteData::Rgba(vec![0xFF20_3040; 1280 * 720]),
        };
        let char_spr = Sprite {
            w: 256,
            h: 512,
            data: SpriteData::Rgba(vec![0xC0D0_8040; 256 * 512]),
        };
        let frames = 120usize;
        let t0 = std::time::Instant::now();
        for i in 0..frames {
            surf.blend = BlendMode::None;
            surf.global_alpha = 1.0;
            blit(&mut surf, &bg, 0, 0, SpriteOpts::default());
            surf.blend = BlendMode::Alpha;
            for j in 0..4 {
                let x = ((i * 3 + j * 220) % 1000) as i32;
                let y = 160 + (j * 12) as i32;
                blit(&mut surf, &char_spr, x, y, SpriteOpts::default());
            }
        }
        let elapsed = t0.elapsed();
        let ms_per_frame = elapsed.as_secs_f64() * 1000.0 / frames as f64;
        let fps = 1000.0 / ms_per_frame;
        println!(
            "BENCH 1280x720 (bg + 4x 256x512 alpha): {:.2} ms/frame ({:.1} fps over {} frames)",
            ms_per_frame, fps, frames
        );
    }

    fn encode_indexed_png_193(w: u32, h: u32, pixels: &[u8]) -> Vec<u8> {
        let mut plte = Vec::with_capacity(193 * 3);
        let mut trns = Vec::with_capacity(193);
        // Index 0 = fully transparent
        plte.extend_from_slice(&[0, 0, 0]);
        trns.push(0);
        // 64 colors x alpha 85 / 170 / 255 = 192 entries (indices 1..=192)
        for c in 0..64u8 {
            let r = ((c & 3) * 85) as u8;
            let g = (((c >> 2) & 3) * 85) as u8;
            let b = (((c >> 4) & 3) * 85) as u8;
            for &a in &[85u8, 170u8, 255u8] {
                plte.extend_from_slice(&[r, g, b]);
                trns.push(a);
            }
        }
        assert_eq!(plte.len(), 193 * 3);
        assert_eq!(trns.len(), 193);

        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Indexed);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_palette(plte);
            enc.set_trns(trns);
            let mut writer = enc.write_header().expect("png header");
            writer.write_image_data(pixels).expect("png data");
        }
        out
    }

    #[test]
    fn test_indexed_png_193_palette_trns_and_memory() {
        let (w, h) = (256u32, 256u32);
        let mut idx_px = Vec::with_capacity((w * h) as usize);
        for i in 0..(w * h) {
            idx_px.push((i % 193) as u8);
        }
        let png_bytes = encode_indexed_png_193(w, h, &idx_px);
        let spr = Sprite::load_from_bytes(&png_bytes, "pal193.png").expect("load indexed");

        assert!(spr.is_indexed());
        assert_eq!(spr.palette_len(), 193);
        assert_eq!((spr.w, spr.h), (w, h));
        // Index 0 -> transparent
        assert_eq!(spr.pixel_at(0), 0x0000_0000);
        // Index 1 -> color 0 (0,0,0), alpha 85
        assert_eq!((spr.pixel_at(1) >> 24) & 0xFF, 85);
        // Index 2 -> color 0 (0,0,0), alpha 170
        assert_eq!((spr.pixel_at(2) >> 24) & 0xFF, 170);
        // Index 3 -> color 0 (0,0,0), alpha 255
        assert_eq!((spr.pixel_at(3) >> 24) & 0xFF, 255);
        // Index 192 -> color 63 (255,255,255), alpha 255
        assert_eq!(spr.pixel_at(192), 0xFFFF_FFFF);

        let rgba_equiv = Sprite {
            w,
            h,
            data: SpriteData::Rgba(spr.to_argb_vec()),
        };
        let idx_bytes = spr.resident_bytes();
        let rgba_bytes = rgba_equiv.resident_bytes();
        assert_eq!(idx_bytes, (w * h) as usize + 193 * 4);
        assert_eq!(rgba_bytes, (w * h) as usize * 4);
        let ratio = rgba_bytes as f64 / idx_bytes as f64;
        eprintln!(
            "[mem] 256x256 indexed(193)={} B vs rgba={} B ({:.2}x smaller)",
            idx_bytes, rgba_bytes, ratio
        );
        assert!(ratio > 3.9);
    }

    #[test]
    fn test_indexed_blit_matches_rgba_for_scale_and_flip() {
        let (w, h) = (8u32, 6u32);
        let mut idx_px = Vec::with_capacity((w * h) as usize);
        for i in 0..(w * h) {
            idx_px.push(((i * 7) % 193) as u8);
        }
        let png_bytes = encode_indexed_png_193(w, h, &idx_px);
        let idx_spr = Sprite::load_from_bytes(&png_bytes, "blit.png").expect("load indexed");
        assert!(idx_spr.is_indexed());
        let rgba_spr = Sprite {
            w,
            h,
            data: SpriteData::Rgba(idx_spr.to_argb_vec()),
        };

        let cases = [
            SpriteOpts::default(),
            SpriteOpts {
                flip_x: true,
                flip_y: false,
                sx: 2.0,
                sy: 2.0,
                ..SpriteOpts::default()
            },
            SpriteOpts {
                flip_x: false,
                flip_y: true,
                sx: 1.5,
                sy: 1.5,
                ..SpriteOpts::default()
            },
            SpriteOpts {
                flip_x: true,
                flip_y: true,
                alpha: 0.7,
                sx: 1.25,
                sy: 1.75,
                ..SpriteOpts::default()
            },
        ];

        for (ci, opts) in cases.iter().enumerate() {
            let mut s1 = GameSurface::new(32, 32);
            let mut s2 = GameSurface::new(32, 32);
            s1.clear([20, 40, 60, 255]);
            s2.clear([20, 40, 60, 255]);
            blit(&mut s1, &idx_spr, 2, 3, *opts);
            blit(&mut s2, &rgba_spr, 2, 3, *opts);
            assert_eq!(s1.fb, s2.fb, "mismatch in blit case {ci}");
        }
    }
}
