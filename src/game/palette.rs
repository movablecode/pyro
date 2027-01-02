//! Palette quantization + Bayer 8x8 ordered dithering filter for `pyro.game`.
//!
//! Operates directly on `GameSurface::fb` (`0x00RRGGBB` packed `u32` values) in
//! **logical game pixels** before window scaling (`Ctrl+0/2/3`), so the dither
//! pattern stays locked to logical pixels across both CPU (`softbuffer`) and
//! GPU (`wgpu`) backends.
//!
//! Performance: uses a 32x32x32 RGB lookup table (`32,768` packed `u32` entries,
//! 128 KB) and a precomputed integer Bayer 8x8 offset matrix. The inner loop
//! performs zero floating-point operations.

use std::path::Path;

use crate::game::sprite::SpriteCache;
use crate::game::{pack_rgb, ClipRect, GameSurface};

pub const LUT_DIM: usize = 32;
pub const LUT_SIZE: usize = LUT_DIM * LUT_DIM * LUT_DIM; // 32,768 entries (128 KB as u32)
pub const DEFAULT_PALETTE_COLORS: usize = 64;
pub const MAX_PALETTE_COLORS: usize = 256;

/// Standard 8x8 Bayer ordered dither threshold matrix (`0..=63`).
pub const BAYER_8X8: [u8; 64] = [
    0, 32, 8, 40, 2, 34, 10, 42,
    48, 16, 56, 24, 50, 18, 58, 26,
    12, 44, 4, 36, 14, 46, 6, 38,
    60, 28, 52, 20, 62, 30, 54, 22,
    3, 35, 11, 43, 1, 33, 9, 41,
    51, 19, 59, 27, 49, 17, 57, 25,
    15, 47, 7, 39, 13, 45, 5, 37,
    63, 31, 55, 23, 61, 29, 53, 21,
];

/// Generate the default 64-color balanced palette (uniform 4x4x4 RGB cube).
pub fn default_palette_64() -> Vec<u32> {
    let mut colors = Vec::with_capacity(DEFAULT_PALETTE_COLORS);
    for r in 0..4u32 {
        let rv = (r * 255 / 3) as u8;
        for g in 0..4u32 {
            let gv = (g * 255 / 3) as u8;
            for b in 0..4u32 {
                let bv = (b * 255 / 3) as u8;
                colors.push(pack_rgb(rv, gv, bv));
            }
        }
    }
    colors
}

/// Extract unique visible RGB colors (alpha > 0) from a sandboxed PNG path.
///
/// Fails if the PNG has 0 visible pixels or more than `MAX_PALETTE_COLORS` (256)
/// unique RGB colors.
pub fn load_palette_png_sandboxed(path: &str, roots: &[impl AsRef<Path>]) -> Result<Vec<u32>, String> {
    let mut cache = SpriteCache::new(1);
    let root_bufs: Vec<std::path::PathBuf> = roots.iter().map(|r| r.as_ref().to_path_buf()).collect();
    let spr = cache.load_png_sandboxed(path, &root_bufs)?;
    extract_palette_from_argb(&spr.to_argb_vec())
}

/// Extract unique visible RGB colors (alpha > 0) from straight ARGB pixels.
pub fn extract_palette_from_argb(px: &[u32]) -> Result<Vec<u32>, String> {
    let mut colors: Vec<u32> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for &p in px {
        let a = (p >> 24) & 0xFF;
        if a == 0 {
            continue;
        }
        let rgb = p & 0x00FF_FFFF;
        if seen.insert(rgb) {
            if colors.len() >= MAX_PALETTE_COLORS {
                return Err(format!(
                    "palette PNG exceeds maximum of {MAX_PALETTE_COLORS} unique colors"
                ));
            }
            colors.push(rgb);
        }
    }
    if colors.is_empty() {
        return Err("palette PNG contains no visible pixels".to_string());
    }
    Ok(colors)
}

/// Compute perceptual weighted RGB squared distance (`2*dr^2 + 4*dg^2 + 3*db^2`).
#[inline]
fn color_dist_sq(r1: i32, g1: i32, b1: i32, r2: i32, g2: i32, b2: i32) -> i32 {
    let dr = r1 - r2;
    let dg = g1 - g2;
    let db = b1 - b2;
    2 * dr * dr + 4 * dg * dg + 3 * db * db
}

/// Estimate nominal quantization step (dither spread) from palette size.
fn estimate_spread(num_colors: usize) -> f32 {
    let n = (num_colors.max(2)) as f32;
    (255.0 / n.cbrt()).clamp(16.0, 160.0)
}

fn build_lut(colors: &[u32]) -> Vec<u32> {
    let unpacked: Vec<(i32, i32, i32)> = colors
        .iter()
        .map(|&c| (((c >> 16) & 0xFF) as i32, ((c >> 8) & 0xFF) as i32, (c & 0xFF) as i32))
        .collect();
    let mut lut = vec![0u32; LUT_SIZE];
    for ri in 0..LUT_DIM {
        // Center of 8-unit bin [ri*8, ri*8+7]
        let r = (ri * 8 + 4).min(255) as i32;
        let r_off = ri << 10;
        for gi in 0..LUT_DIM {
            let g = (gi * 8 + 4).min(255) as i32;
            let rg_off = r_off | (gi << 5);
            for bi in 0..LUT_DIM {
                let b = (bi * 8 + 4).min(255) as i32;
                let mut best_d = i32::MAX;
                let mut best_c = colors[0];
                for (idx, &(cr, cg, cb)) in unpacked.iter().enumerate() {
                    let d = color_dist_sq(r, g, b, cr, cg, cb);
                    if d < best_d {
                        best_d = d;
                        best_c = colors[idx];
                        if d == 0 {
                            break;
                        }
                    }
                }
                lut[rg_off | bi] = best_c;
            }
        }
    }
    lut
}

fn build_dither_table(spread: f32, strength: f32) -> [[i16; 8]; 8] {
    let scale = spread * strength;
    let mut table = [[0i16; 8]; 8];
    for y in 0..8 {
        for x in 0..8 {
            let norm = (BAYER_8X8[y * 8 + x] as f32 + 0.5) / 64.0 - 0.5;
            table[y][x] = (norm * scale).round().clamp(-255.0, 255.0) as i16;
        }
    }
    table
}

/// Runtime state for the palette + Bayer 8x8 ordered dither filter.
#[derive(Clone, Debug)]
pub struct PaletteFilter {
    pub enabled: bool,
    /// When `enabled` and `auto_apply` are true, `present()` automatically
    /// applies the filter if `palette_apply()` was not called this frame.
    pub auto_apply: bool,
    /// Set when `palette_apply()` runs explicitly during the current frame.
    /// Cleared on `present()` so the next frame starts fresh.
    pub applied_this_frame: bool,
    /// Dither strength multiplier (`0.0` = nearest only, `1.0` = standard, max `2.0`).
    strength: f32,
    spread: f32,
    colors: Vec<u32>,
    lut: Vec<u32>,
    dither_table: [[i16; 8]; 8],
}

impl Default for PaletteFilter {
    fn default() -> Self {
        Self::new_disabled()
    }
}

impl PaletteFilter {
    /// Create a disabled filter with zero LUT allocation.
    pub fn new_disabled() -> Self {
        Self {
            enabled: false,
            auto_apply: true,
            applied_this_frame: false,
            strength: 1.0,
            spread: estimate_spread(DEFAULT_PALETTE_COLORS),
            colors: Vec::new(),
            lut: Vec::new(),
            dither_table: [[0i16; 8]; 8],
        }
    }

    pub fn color_count(&self) -> usize {
        if self.colors.is_empty() {
            DEFAULT_PALETTE_COLORS
        } else {
            self.colors.len()
        }
    }

    pub fn strength(&self) -> f32 {
        self.strength
    }

    /// Ensure the palette and 32^3 LUT are initialized (defaults to 64-color cube).
    pub fn ensure_initialized(&mut self) {
        if self.colors.is_empty() {
            self.colors = default_palette_64();
            self.spread = estimate_spread(self.colors.len());
            self.lut = build_lut(&self.colors);
            self.dither_table = build_dither_table(self.spread, self.strength);
        } else if self.lut.len() != LUT_SIZE {
            self.lut = build_lut(&self.colors);
            self.dither_table = build_dither_table(self.spread, self.strength);
        }
    }

    /// Enable or disable the filter. Lazily builds the default 64-color LUT when enabled.
    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled {
            self.ensure_initialized();
        }
        self.enabled = enabled;
    }

    /// Set dither strength (`0.0..=2.0`, NaN clamped to `0.0`).
    pub fn set_strength(&mut self, strength: f32) {
        self.strength = if strength.is_nan() {
            0.0
        } else {
            strength.clamp(0.0, 2.0)
        };
        if !self.colors.is_empty() {
            self.dither_table = build_dither_table(self.spread, self.strength);
        }
    }

    /// Replace the palette colors (`1..=256` entries) and rebuild the 32^3 LUT.
    pub fn set_colors(&mut self, colors: Vec<u32>) -> Result<(), String> {
        if colors.is_empty() {
            return Err("palette must contain at least 1 color".to_string());
        }
        if colors.len() > MAX_PALETTE_COLORS {
            return Err(format!(
                "palette exceeds maximum of {MAX_PALETTE_COLORS} colors (got {})",
                colors.len()
            ));
        }
        self.colors = colors;
        self.spread = estimate_spread(self.colors.len());
        self.lut = build_lut(&self.colors);
        self.dither_table = build_dither_table(self.spread, self.strength);
        Ok(())
    }

    /// Snapshot the initialized 32³ LUT, 8×8 Bayer dither table, and `no_dither` flag
    /// for recording a GPU `PaletteDither` command.
    pub fn snapshot_for_gpu(&mut self) -> (std::sync::Arc<[u32]>, [[i16; 8]; 8], bool) {
        self.ensure_initialized();
        (
            std::sync::Arc::from(self.lut.as_slice()),
            self.dither_table,
            self.strength <= 0.0,
        )
    }

    /// Apply palette quantization + Bayer 8x8 ordered dithering in-place to `fb`.
    /// `rect` is clamped to `(w, h)`; `None` processes the full surface.
    pub fn apply_to_buffer(&mut self, fb: &mut [u32], w: u32, h: u32, rect: Option<ClipRect>) {
        if !self.enabled || w == 0 || h == 0 {
            return;
        }
        self.ensure_initialized();
        let lut = &self.lut;
        let dt = &self.dither_table;
        let no_dither = self.strength <= 0.0;

        let (x0, y0, x1, y1) = match rect {
            None => (0usize, 0usize, w as usize, h as usize),
            Some(c) => {
                let sw = w as i32;
                let sh = h as i32;
                let x0 = c.x.max(0).min(sw) as usize;
                let y0 = c.y.max(0).min(sh) as usize;
                let x1 = c.x.saturating_add(c.w as i32).max(x0 as i32).min(sw) as usize;
                let y1 = c.y.saturating_add(c.h as i32).max(y0 as i32).min(sh) as usize;
                (x0, y0, x1, y1)
            }
        };
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let stride = w as usize;
        if no_dither {
            for y in y0..y1 {
                let row_off = y * stride;
                let slice = &mut fb[row_off + x0..row_off + x1];
                for p in slice.iter_mut() {
                    let px = *p;
                    let r = ((px >> 19) & 0x1F) as usize;
                    let g = ((px >> 11) & 0x1F) as usize;
                    let b = ((px >> 3) & 0x1F) as usize;
                    // Safety: r, g, b are masked to 0..31 so index < 32768 == LUT_SIZE.
                    *p = unsafe { *lut.get_unchecked((r << 10) | (g << 5) | b) };
                }
            }
        } else {
            for y in y0..y1 {
                let dither_row = &dt[y & 7];
                let row_off = y * stride;
                let slice = &mut fb[row_off + x0..row_off + x1];
                for (i, p) in slice.iter_mut().enumerate() {
                    let x = x0 + i;
                    let d = dither_row[x & 7] as i32;
                    let px = *p;
                    let r = ((((px >> 16) & 0xFF) as i32 + d).clamp(0, 255) as usize) >> 3;
                    let g = ((((px >> 8) & 0xFF) as i32 + d).clamp(0, 255) as usize) >> 3;
                    let b = (((px & 0xFF) as i32 + d).clamp(0, 255) as usize) >> 3;
                    // Safety: r, g, b are clamped to 0..=255 and shifted >> 3 -> 0..=31.
                    *p = unsafe { *lut.get_unchecked((r << 10) | (g << 5) | b) };
                }
            }
        }
    }
}

/// Apply the surface's palette filter to the clipped (or optional explicit) region
/// and mark `applied_this_frame = true` so `present()` will not re-filter UI/text.
pub fn apply_to_surface(surf: &mut GameSurface, explicit_rect: Option<ClipRect>) {
    if !surf.palette.enabled {
        return;
    }
    let rect = explicit_rect.or(surf.clip);
    surf.palette.apply_to_buffer(&mut surf.fb, surf.w, surf.h, rect);
    surf.palette.applied_this_frame = true;
    surf.dirty = true;
}

/// Auto-apply hook called by `pyro.game.present()`.
/// If enabled, auto_apply is true, and `palette_apply()` was not called this frame,
/// applies the filter to the entire framebuffer. Always resets `applied_this_frame`.
pub fn apply_on_present(surf: &mut GameSurface) {
    if surf.palette.enabled && surf.palette.auto_apply && !surf.palette.applied_this_frame {
        surf.palette.apply_to_buffer(&mut surf.fb, surf.w, surf.h, None);
        surf.dirty = true;
    }
    surf.palette.applied_this_frame = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_disabled_zero_overhead() {
        let mut s = GameSurface::new(16, 16);
        let original = pack_rgb(123, 45, 67);
        s.fb.fill(original);
        assert!(!s.palette.enabled);
        assert!(s.palette.lut.is_empty());
        apply_on_present(&mut s);
        assert_eq!(s.fb[0], original);
        assert!(s.palette.lut.is_empty());
    }

    #[test]
    fn default_64_color_palette_and_lut() {
        let pal = default_palette_64();
        assert_eq!(pal.len(), 64);
        assert_eq!(pal[0], pack_rgb(0, 0, 0));
        assert_eq!(pal[63], pack_rgb(255, 255, 255));
        let lut = build_lut(&pal);
        assert_eq!(lut.len(), LUT_SIZE);
        // Exact palette corner colors map to themselves.
        assert_eq!(lut[0], pack_rgb(0, 0, 0));
        assert_eq!(lut[(31 << 10) | (31 << 5) | 31], pack_rgb(255, 255, 255));
    }

    #[test]
    fn quantize_only_with_zero_strength() {
        let mut s = GameSurface::new(16, 16);
        s.fb.fill(pack_rgb(128, 128, 128));
        s.palette.set_colors(vec![pack_rgb(0, 0, 0), pack_rgb(255, 255, 255)]).unwrap();
        s.palette.set_strength(0.0);
        s.palette.set_enabled(true);
        apply_to_surface(&mut s, None);
        // All pixels should be identical when strength == 0.
        let first = s.fb[0];
        assert!(first == pack_rgb(0, 0, 0) || first == pack_rgb(255, 255, 255));
        assert!(s.fb.iter().all(|&p| p == first));
    }

    #[test]
    fn ordered_dither_produces_bayer_pattern() {
        let mut s = GameSurface::new(16, 16);
        // Mid-gray between black and white produces a crisp checkerboard/Bayer mix.
        s.fb.fill(pack_rgb(128, 128, 128));
        s.palette.set_colors(vec![pack_rgb(0, 0, 0), pack_rgb(255, 255, 255)]).unwrap();
        s.palette.set_strength(1.0);
        s.palette.set_enabled(true);
        apply_to_surface(&mut s, None);
        let blacks = s.fb.iter().filter(|&&p| p == pack_rgb(0, 0, 0)).count();
        let whites = s.fb.iter().filter(|&&p| p == pack_rgb(255, 255, 255)).count();
        assert_eq!(blacks + whites, 256);
        assert!(blacks > 64 && whites > 64, "expected mixed dither: b={blacks} w={whites}");
        // Pattern must repeat cleanly every 8 logical pixels!
        for y in 0..8 {
            for x in 0..8 {
                let p0 = s.fb[y * 16 + x];
                assert_eq!(p0, s.fb[y * 16 + (x + 8)]);
                assert_eq!(p0, s.fb[(y + 8) * 16 + x]);
                assert_eq!(p0, s.fb[(y + 8) * 16 + (x + 8)]);
            }
        }
    }

    #[test]
    fn explicit_apply_skips_present_refilter_preserving_ui_text() {
        let mut s = GameSurface::new(16, 16);
        s.palette.set_colors(vec![pack_rgb(0, 0, 0), pack_rgb(255, 255, 255)]).unwrap();
        s.palette.set_enabled(true);
        s.fb.fill(pack_rgb(128, 128, 128));

        // 1. Apply to scene
        apply_to_surface(&mut s, None);
        assert!(s.palette.applied_this_frame);

        // 2. Draw non-palette UI color on top
        let ui_color = pack_rgb(255, 200, 42);
        s.fb[0] = ui_color;

        // 3. present() must NOT re-filter the UI pixel
        apply_on_present(&mut s);
        assert_eq!(s.fb[0], ui_color);
        assert!(!s.palette.applied_this_frame);

        // 4. Next frame with no manual apply WILL auto-filter on present()
        s.fb[0] = pack_rgb(128, 128, 128);
        apply_on_present(&mut s);
        assert!(s.fb[0] == pack_rgb(0, 0, 0) || s.fb[0] == pack_rgb(255, 255, 255));
    }

    #[test]
    fn palette_validation_and_extract_argb() {
        let mut f = PaletteFilter::new_disabled();
        assert!(f.set_colors(vec![]).is_err());
        assert!(f.set_colors(vec![0; MAX_PALETTE_COLORS + 1]).is_err());

        let px = vec![
            0x00112233, // transparent -> ignored
            0xFF102030,
            0xFF102030, // duplicate -> deduped
            0xFFAA5500,
        ];
        let pal = extract_palette_from_argb(&px).unwrap();
        assert_eq!(pal, vec![0x00102030, 0x00AA5500]);
        assert!(extract_palette_from_argb(&[0x00112233]).is_err());
    }

    #[test]
    fn bench_1280x720_palette_dither() {
        let mut s = GameSurface::new(1280, 720);
        for (i, p) in s.fb.iter_mut().enumerate() {
            let x = (i % 1280) as u8;
            let y = (i / 1280) as u8;
            *p = pack_rgb(x, y, x ^ y);
        }
        s.palette.set_enabled(true);
        let t0 = std::time::Instant::now();
        let iters = 20;
        for _ in 0..iters {
            apply_to_surface(&mut s, None);
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        eprintln!("[bench] 1280x720 palette+bayer8x8 avg={avg_ms:.2} ms/frame (debug={})", cfg!(debug_assertions));
    }
}
