//! Custom TTF/OTF font loading and cached rasterization for `pyro.game`.
//!
//! Reuses `cosmic-text` (already a direct dependency of `pyro`) with **zero**
//! new crates. Supports the full Unicode range of any loaded font — including
//! all 11,172 precomposed Hangul syllables (`U+AC00..=U+D7A3`), Jamo, ASCII, and
//! symbols.
//!
//! Renders directly onto `GameSurface::fb`, so both CPU (`softbuffer`) and GPU
//! (`wgpu`) backends behave identically.
//!
//! Licensing note: font files (such as **Galmuri11 Bold**, SIL Open Font
//! License 1.1) are supplied by the plugin and are **not** bundled into pyro.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use cosmic_text::{
    fontdb::Database, Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache,
    SwashContent,
};

use crate::game::{BlendMode, GameSurface};

pub const MIN_FONT_SIZE: f32 = 6.0;
pub const MAX_FONT_SIZE: f32 = 96.0;

#[derive(Clone, Debug)]
struct CachedGlyph {
    /// Pixel offset from pen `(x, y)` to top-left of bitmap.
    off_x: i32,
    off_y: i32,
    w: u32,
    h: u32,
    /// Alpha coverage (`0..=255`). Empty for whitespace / missing glyphs.
    alpha: Vec<u8>,
    /// Horizontal advance in unscaled pixels.
    advance: i32,
}

/// A loaded TTF/OTF font with per-character cached raster bitmaps.
pub struct GameFont {
    font_system: FontSystem,
    swash: SwashCache,
    family_name: String,
    pub size_px: f32,
    pub line_h: u32,
    /// When `true` (default), alpha is thresholded at `>= 128` for crisp pixel fonts (e.g. Galmuri11 Bold).
    pub threshold: bool,
    cache: HashMap<char, CachedGlyph>,
}

/// Resolve `rel_or_abs` strictly within one of the allowed `roots` (plugins dir / cwd).
/// Rejects `..` escapes and missing files.
pub fn resolve_font_path_sandboxed(raw: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("font path cannot be empty".to_string());
    }
    let p = Path::new(trimmed);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("font path must not contain '..': {raw:?}"));
    }

    let candidates: Vec<PathBuf> = if p.is_absolute() {
        vec![p.to_path_buf()]
    } else {
        roots.iter().map(|r| r.join(p)).collect()
    };

    for cand in candidates {
        if !cand.is_file() {
            continue;
        }
        let canon = cand
            .canonicalize()
            .map_err(|e| format!("failed to canonicalize font path {raw:?}: {e}"))?;
        let allowed = roots.iter().any(|r| {
            r.canonicalize()
                .map(|cr| canon.starts_with(&cr))
                .unwrap_or(false)
        });
        if !allowed {
            return Err(format!("font path escapes allowed plugin/workspace directories: {raw:?}"));
        }
        let ext = canon
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ext != "ttf" && ext != "otf" {
            return Err(format!("unsupported font extension '.{ext}' (expected .ttf or .otf)"));
        }
        return Ok(canon);
    }

    Err(format!("font file not found in plugin/workspace roots: {raw:?}"))
}

impl GameFont {
    /// Load a TTF/OTF font strictly from one of the sandboxed `roots` or a `.pak` / `PakStack` virtual path.
    pub fn load_sandboxed(
        raw_path: &str,
        roots: &[PathBuf],
        size_px: f32,
        threshold: bool,
    ) -> Result<Self, String> {
        if let Some(res) = crate::pak::read_virtual_bytes(raw_path, roots) {
            let ext = Path::new(raw_path)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if ext != "ttf" && ext != "otf" {
                return Err(format!("unsupported font extension '.{ext}' (expected .ttf or .otf)"));
            }
            let data = res?;
            return Self::from_bytes(data, size_px, threshold);
        }
        let canon = resolve_font_path_sandboxed(raw_path, roots)?;
        let data = std::fs::read(&canon)
            .map_err(|e| format!("failed to read font {raw_path:?}: {e}"))?;
        Self::from_bytes(data, size_px, threshold)
    }

    /// Construct a `GameFont` from raw TTF/OTF bytes.
    pub fn from_bytes(data: Vec<u8>, size_px: f32, threshold: bool) -> Result<Self, String> {
        let size = if size_px.is_finite() {
            size_px.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
        } else {
            12.0
        };
        let mut db = Database::new();
        let before = db.len();
        db.load_font_data(data);
        if db.len() <= before {
            return Err("invalid or unsupported TTF/OTF font data".to_string());
        }
        let family_name = db
            .faces()
            .next()
            .and_then(|f| f.families.first().map(|(n, _)| n.clone()))
            .unwrap_or_default();
        let font_system = FontSystem::new_with_locale_and_db("ko-KR".to_string(), db);
        let swash = SwashCache::new();
        let line_h = size.ceil().max(1.0) as u32;
        Ok(Self {
            font_system,
            swash,
            family_name,
            size_px: size,
            line_h,
            threshold,
            cache: HashMap::new(),
        })
    }

    fn rasterize(&mut self, ch: char) -> CachedGlyph {
        let metrics = Metrics::new(self.size_px, self.line_h as f32);
        let mut buf = Buffer::new(&mut self.font_system, metrics);
        buf.set_size(&mut self.font_system, Some(self.size_px * 4.0), Some(self.line_h as f32 * 2.0));
        let mut s = [0u8; 4];
        let text = ch.encode_utf8(&mut s);
        let attrs = if self.family_name.is_empty() {
            Attrs::new()
        } else {
            Attrs::new().family(Family::Name(&self.family_name))
        };
        buf.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buf.shape_until_scroll(&mut self.font_system, false);

        for run in buf.layout_runs() {
            if let Some(glyph) = run.glyphs.first() {
                let advance = glyph.w.round().max(1.0) as i32;
                let physical = glyph.physical((0.0, run.line_y), 1.0);
                let Some(img) = self
                    .swash
                    .get_image(&mut self.font_system, physical.cache_key)
                else {
                    return CachedGlyph {
                        off_x: 0,
                        off_y: 0,
                        w: 0,
                        h: 0,
                        alpha: Vec::new(),
                        advance,
                    };
                };
                let w = img.placement.width;
                let h = img.placement.height;
                if w == 0 || h == 0 {
                    return CachedGlyph {
                        off_x: 0,
                        off_y: 0,
                        w: 0,
                        h: 0,
                        alpha: Vec::new(),
                        advance,
                    };
                }
                let alpha = match img.content {
                    SwashContent::Mask => img.data.clone(),
                    SwashContent::SubpixelMask => img
                        .data
                        .chunks_exact(4)
                        .map(|p| ((p[0] as u16 + p[1] as u16 + p[2] as u16) / 3) as u8)
                        .collect(),
                    SwashContent::Color => img.data.chunks_exact(4).map(|p| p[3]).collect(),
                };
                return CachedGlyph {
                    off_x: physical.x + img.placement.left,
                    off_y: physical.y - img.placement.top,
                    w,
                    h,
                    alpha,
                    advance,
                };
            }
        }

        // Missing glyph: skip safely with 0 width.
        CachedGlyph {
            off_x: 0,
            off_y: 0,
            w: 0,
            h: 0,
            alpha: Vec::new(),
            advance: 0,
        }
    }

    fn glyph_cached(&mut self, ch: char) -> &CachedGlyph {
        if !self.cache.contains_key(&ch) {
            let g = self.rasterize(ch);
            self.cache.insert(ch, g);
        }
        self.cache.get(&ch).expect("just inserted")
    }

    /// Measure text width in logical pixels (scaled by `scale` clamped `1..=8`).
    pub fn text_width(&mut self, text: &str, scale: u32) -> u32 {
        let s = scale.clamp(1, 8) as i32;
        let mut w = 0i32;
        for ch in text.chars() {
            let adv = self.glyph_cached(ch).advance;
            w = w.saturating_add(adv.saturating_mul(s));
        }
        w.max(0) as u32
    }

    /// Record `text` onto `surf.draw_list` as batched `R8Uint` 1 B/px glyph mask quads
    /// (zero CPU fallback). Returns total horizontal advance in logical pixels.
    pub fn record_text_gpu(
        &mut self,
        surf: &mut GameSurface,
        text: &str,
        x: i32,
        y: i32,
        color: [u8; 4],
        scale: u32,
    ) -> u32 {
        let s = scale.clamp(1, 8);
        let threshold = self.threshold;
        let font_tag = (self as *const Self as usize as u64).rotate_left(17);
        let mut cx = x;
        for ch in text.chars() {
            let g = self.glyph_cached(ch).clone();
            if g.w > 0 && g.h > 0 {
                let gx0 = cx + g.off_x * s as i32;
                let gy0 = y + g.off_y * s as i32;
                let key = font_tag ^ (ch as u64) ^ (0xF0_00_00_00_00_00_00_00);
                surf.draw_list.push_glyph_mask(
                    key,
                    g.w,
                    g.h,
                    std::sync::Arc::from(g.alpha.as_slice()),
                    gx0,
                    gy0,
                    color,
                    s,
                    threshold,
                    BlendMode::Alpha,
                    surf.clip,
                );
            }
            cx = cx.saturating_add(g.advance.saturating_mul(s as i32));
        }
        cx.saturating_sub(x).max(0) as u32
    }

    /// Draw `text` onto `surf` at `(x, y)` (top-left of line box).
    /// Returns total horizontal advance in logical pixels.
    pub fn draw_text(
        &mut self,
        surf: &mut GameSurface,
        text: &str,
        x: i32,
        y: i32,
        color: [u8; 4],
        scale: u32,
    ) -> u32 {
        let s = scale.clamp(1, 8) as i32;
        let threshold = self.threshold;
        let mut cx = x;
        for ch in text.chars() {
            let g = self.glyph_cached(ch).clone();
            if g.w > 0 && g.h > 0 {
                let gx0 = cx + g.off_x * s;
                let gy0 = y + g.off_y * s;
                let prev_blend = surf.blend;
                surf.blend = BlendMode::Alpha;
                for row in 0..g.h as usize {
                    let row_off = row * g.w as usize;
                    for col in 0..g.w as usize {
                        let cov = g.alpha[row_off + col];
                        if threshold {
                            if cov < 128 {
                                continue;
                            }
                            let px = gx0 + (col as i32) * s;
                            let py = gy0 + (row as i32) * s;
                            if s == 1 {
                                surf.pixel(px, py, color);
                            } else {
                                surf.fill(px, py, s, s, color);
                            }
                        } else if cov > 0 {
                            let a = ((cov as u32 * color[3] as u32 + 127) / 255) as u8;
                            if a == 0 {
                                continue;
                            }
                            let c = [color[0], color[1], color[2], a];
                            let px = gx0 + (col as i32) * s;
                            let py = gy0 + (row as i32) * s;
                            if s == 1 {
                                surf.pixel(px, py, c);
                            } else {
                                surf.fill(px, py, s, s, c);
                            }
                        }
                    }
                }
                surf.blend = prev_blend;
            }
            cx = cx.saturating_add(g.advance.saturating_mul(s));
        }
        cx.saturating_sub(x).max(0) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_and_renders_ttf_ascii_and_handles_hangul_safely() {
        let data = include_bytes!("../../assets/fonts/FiraCode-Regular.ttf").to_vec();
        let mut font = GameFont::from_bytes(data, 14.0, true).expect("load FiraCode");
        let w_hello = font.text_width("Hello", 1);
        let w_hello_2x = font.text_width("Hello", 2);
        assert!(w_hello > 10, "w_hello={w_hello}");
        assert_eq!(w_hello_2x, w_hello * 2);

        let mut surf = GameSurface::new(128, 32);
        surf.clear([0, 0, 0, 255]);
        let adv = font.draw_text(&mut surf, "Hello", 4, 4, [255, 255, 255, 255], 1);
        assert_eq!(adv, w_hello);
        assert!(surf.fb.iter().any(|&p| p != 0), "expected drawn pixels");

        // Smooth AA mode also draws pixels cleanly.
        font.threshold = false;
        let mut surf_aa = GameSurface::new(128, 32);
        surf_aa.clear([0, 0, 0, 255]);
        let adv_aa = font.draw_text(&mut surf_aa, "AB", 4, 4, [255, 200, 0, 255], 1);
        assert!(adv_aa > 0);
        assert!(surf_aa.fb.iter().any(|&p| p != 0));

        // Hangul syllables U+AC00..U+D7A3 must not panic even when font lacks glyphs.
        let _ = font.text_width("가나다힣ㄱㅏ", 1);
        let _ = font.draw_text(&mut surf, "가나다", 0, 16, [255, 255, 255, 255], 1);
    }

    #[test]
    fn sandbox_rejects_parent_traversal_and_bad_ext() {
        let tmp = std::env::temp_dir().join(format!("pyro_font_sb_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let bad = tmp.join("nope.png");
        std::fs::write(&bad, b"x").unwrap();

        assert!(resolve_font_path_sandboxed("../etc/passwd", std::slice::from_ref(&tmp)).is_err());
        assert!(resolve_font_path_sandboxed("nope.png", std::slice::from_ref(&tmp)).is_err());
        assert!(resolve_font_path_sandboxed("", std::slice::from_ref(&tmp)).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rejects_invalid_font_bytes() {
        assert!(GameFont::from_bytes(b"not a font".to_vec(), 12.0, true).is_err());
    }
}
