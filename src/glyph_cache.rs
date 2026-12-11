//! g-02: glyph-cache text rendering for the fixed TUI grid.
//!
//! The Popup TUI and the Workarea TUI (terminal tab) draw a monospace cell
//! grid. Shaping every colour span through cosmic-text on every frame is pure
//! overhead there: one cell is one `char`, positions are `col * cell_w`. This
//! module rasterizes each `(char, style, font size, scale, x sub-pixel bin)`
//! ONCE into a small alpha bitmap, keeps it in a bounded LRU cache and blits it
//! per cell with the cell's colour.
//!
//! Layers (so a later per-TUI pixel pass can sit on top of the cells):
//!   * pure: [`GlyphKey`], [`GlyphBitmap`], [`GlyphCache`] (hit/miss, bounded
//!     growth, scale invalidation), [`cell_span`], [`plan_row_glyphs`],
//!     [`blit_glyph`] - all unit-tested without any font;
//!   * font-backed: [`CosmicGlyphSource`] implements [`GlyphSource`] with
//!     cosmic-text/swash (shapes ONE char on a miss, so fallback fonts such as
//!     a CJK face are picked by cosmic-text exactly like before).
//!
//! Positioning is bit-identical to the old span path: cosmic-text positioned
//! glyph `i` of a span at `left + i * advance` and rounded to a quarter pixel
//! (`SubpixelBin`); here the cell origin goes through the same
//! `SubpixelBin::new`, so a glyph lands on the same pixel with the same
//! rasterization. What is lost is OpenType ligature shaping across cells
//! (`->`, `!=`, ... in Fira Code) - a terminal grid cannot ligate anyway.

use crate::canvas::{blend_pixel, PaintSurface};
use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Stretch, Style, SubpixelBin, SwashCache,
    SwashContent, Weight,
};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Font style axis of a cached glyph (part of the key; the TUI grid only
/// uses `Regular` today, bold/italic cells can switch it on without touching
/// the cache).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GlyphStyle {
    Regular,
    Bold,
    #[allow(dead_code)] // h-02c2: reserved for italic cells (see enum docs).
    Italic,
    #[allow(dead_code)] // h-02c2: reserved for bold-italic cells (see enum docs).
    BoldItalic,
}

impl GlyphStyle {
    fn attrs<'a>(self, family: &'a str) -> Attrs<'a> {
        let a = Attrs::new().family(Family::Name(family)).stretch(Stretch::Normal);
        match self {
            Self::Regular => a,
            Self::Bold => a.weight(Weight::BOLD),
            Self::Italic => a.style(Style::Italic),
            Self::BoldItalic => a.weight(Weight::BOLD).style(Style::Italic),
        }
    }
}

fn bin_phase(b: SubpixelBin) -> u8 {
    match b {
        SubpixelBin::Zero => 0,
        SubpixelBin::One => 1,
        SubpixelBin::Two => 2,
        SubpixelBin::Three => 3,
    }
}

fn bin_from_phase(p: u8) -> SubpixelBin {
    match p & 3 {
        0 => SubpixelBin::Zero,
        1 => SubpixelBin::One,
        2 => SubpixelBin::Two,
        _ => SubpixelBin::Three,
    }
}

/// Cache key: everything that changes the rasterized pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub ch: char,
    pub style: GlyphStyle,
    /// `f32` bits of the logical font size (e.g. 14.0).
    pub size_bits: u32,
    /// `f32` bits of the logical line height (decides the baseline).
    pub line_h_bits: u32,
    /// `f32` bits of the DPI scale factor.
    pub scale_bits: u32,
    /// Quarter-pixel x phase 0..=3 (cosmic-text `SubpixelBin`).
    pub x_bin: u8,
}

impl GlyphKey {
    pub fn new(ch: char, style: GlyphStyle, size: f32, line_h: f32, scale: f32, x_bin: u8) -> Self {
        Self {
            ch,
            style,
            size_bits: size.to_bits(),
            line_h_bits: line_h.to_bits(),
            scale_bits: scale.to_bits(),
            x_bin: x_bin & 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphKind {
    /// 1 byte per pixel coverage, tinted with the cell colour.
    Mask,
    /// 4 bytes per pixel straight RGBA (colour emoji), drawn as-is.
    Color,
}

/// One rasterized glyph. `left`/`top` are the bitmap's top-left corner
/// relative to the integer cell origin (baseline offset already folded in).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphBitmap {
    pub left: i32,
    pub top: i32,
    pub w: u32,
    pub h: u32,
    pub kind: GlyphKind,
    pub data: Vec<u8>,
}

impl GlyphBitmap {
    fn bytes(&self) -> usize {
        self.data.len() + std::mem::size_of::<Self>()
    }
}

/// Produces the bitmap for a cache miss. `None` = the font has nothing to
/// draw for this key (space, missing glyph) - that is cached too.
pub trait GlyphSource {
    fn rasterize(&mut self, key: &GlyphKey) -> Option<GlyphBitmap>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlyphCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// Small multiplicative hasher (FxHash): the key is a few integers and the
/// lookup runs once per cell per frame, where SipHash dominated the blit.
#[derive(Default)]
struct FxHasher(u64);

impl FxHasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.add(*b as u64);
        }
    }
    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.add(v as u64);
    }
    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.add(v as u64);
    }
    #[inline]
    fn write_usize(&mut self, v: usize) {
        self.add(v as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

type FxBuild = BuildHasherDefault<FxHasher>;

struct Entry {
    bmp: Option<GlyphBitmap>,
    last_used: u64,
}

/// Bounded LRU glyph cache. Growth is capped by both entry count and bytes;
/// on overflow the least recently used quarter is dropped.
pub struct GlyphCache {
    family: String,
    map: HashMap<GlyphKey, Entry, FxBuild>,
    tick: u64,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    stats: GlyphCacheStats,
}

pub const DEFAULT_MAX_ENTRIES: usize = 8192;
pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;

impl GlyphCache {
    pub fn new(family: &str) -> Self {
        Self::with_limits(family, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_BYTES)
    }

    pub fn with_limits(family: &str, max_entries: usize, max_bytes: usize) -> Self {
        Self {
            family: family.to_string(),
            map: HashMap::default(),
            tick: 0,
            bytes: 0,
            max_entries: max_entries.max(4),
            max_bytes: max_bytes.max(1024),
            stats: GlyphCacheStats::default(),
        }
    }

    pub fn family(&self) -> &str {
        &self.family
    }

    /// Switching the font family changes every glyph: drop everything.
    pub fn set_family(&mut self, family: &str) {
        if self.family != family {
            self.family = family.to_string();
            self.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn stats(&self) -> GlyphCacheStats {
        self.stats
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }

    /// DPI / scale-factor change: every glyph rasterized at `scale` is stale.
    /// (Keys carry the scale, so stale entries could never hit anyway; this
    /// frees them right away instead of waiting for LRU.)
    pub fn invalidate_scale(&mut self, scale: f32) {
        let bits = scale.to_bits();
        let mut freed = 0usize;
        self.map.retain(|k, e| {
            if k.scale_bits == bits {
                freed += e.bmp.as_ref().map_or(0, GlyphBitmap::bytes) + KEY_OVERHEAD;
                false
            } else {
                true
            }
        });
        self.bytes = self.bytes.saturating_sub(freed);
    }

    pub fn contains(&self, key: &GlyphKey) -> bool {
        self.map.contains_key(key)
    }

    /// Cached bitmap for `key`, rasterizing through `src` on a miss.
    pub fn get<S: GlyphSource>(&mut self, src: &mut S, key: GlyphKey) -> Option<&GlyphBitmap> {
        self.tick += 1;
        let tick = self.tick;
        if self.map.contains_key(&key) {
            self.stats.hits += 1;
        } else {
            self.stats.misses += 1;
            let bmp = src.rasterize(&key);
            self.bytes += bmp.as_ref().map_or(0, GlyphBitmap::bytes) + KEY_OVERHEAD;
            self.map.insert(key, Entry { bmp, last_used: tick });
            self.evict_if_needed(&key);
        }
        let e = self.map.get_mut(&key)?;
        e.last_used = tick;
        e.bmp.as_ref()
    }

    fn evict_if_needed(&mut self, keep: &GlyphKey) {
        if self.map.len() <= self.max_entries && self.bytes <= self.max_bytes {
            return;
        }
        let mut order: Vec<(u64, GlyphKey)> =
            self.map.iter().filter(|(k, _)| *k != keep).map(|(k, e)| (e.last_used, *k)).collect();
        order.sort_unstable_by_key(|(t, _)| *t);
        let target_entries = self.max_entries / 4 * 3;
        let target_bytes = self.max_bytes / 4 * 3;
        for (_, k) in order {
            if self.map.len() <= target_entries && self.bytes <= target_bytes {
                break;
            }
            if let Some(e) = self.map.remove(&k) {
                self.bytes = self
                    .bytes
                    .saturating_sub(e.bmp.as_ref().map_or(0, GlyphBitmap::bytes) + KEY_OVERHEAD);
                self.stats.evictions += 1;
            }
        }
    }
}

const KEY_OVERHEAD: usize = std::mem::size_of::<GlyphKey>() + 16;

/// Grid cells a character occupies: CJK / full-width = 2, the rest 1.
pub fn cell_span(ch: char) -> usize {
    if crate::tui::is_wide_char(ch) {
        2
    } else {
        1
    }
}

/// One glyph to blit: starting column, the char, how many cells it owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellGlyph {
    pub col: usize,
    pub ch: char,
    pub cells: usize,
}

/// Row of cell chars -> glyphs to draw. Blanks and NULs (the trailing half of
/// a wide char) draw nothing; a wide char swallows its second cell whatever
/// that cell holds, exactly like the old span path (`col += 2`).
pub fn plan_row_glyphs(chars: impl IntoIterator<Item = char>) -> Vec<CellGlyph> {
    let mut out = Vec::new();
    let mut col = 0usize;
    let mut it = chars.into_iter();
    while let Some(ch) = it.next() {
        let cells = cell_span(ch);
        if ch != ' ' && ch != '\0' && !ch.is_control() {
            out.push(CellGlyph { col, ch, cells });
        }
        if cells == 2 {
            it.next();
        }
        col += cells;
    }
    out
}

/// Alpha-blend `bmp` with its origin at integer pixel `(x, y)`, clipped.
/// Alpha-blend `bmp` with its origin at integer pixel `(x, y)`, clipped.
pub fn blit_glyph(
    pixels: &mut [u32],
    surface: &PaintSurface,
    bmp: &GlyphBitmap,
    x: i32,
    y: i32,
    rgb: [u8; 3],
) {
    // h-02c3a: surface params struct; the blit body below is unchanged.
    let buf_w = surface.width;
    let buf_h = surface.height;
    let clip = &surface.clip;
    let min_x = clip.left.max(0);
    let min_y = clip.top.max(0);
    let max_x = clip.right.min(buf_w as i32);
    let max_y = clip.bottom.min(buf_h as i32);
    if min_x >= max_x || min_y >= max_y {
        return;
    }
    let gw = bmp.w as i32;
    let gh = bmp.h as i32;
    let gx0 = x + bmp.left;
    let gy0 = y + bmp.top;
    // Visible sub-rectangle of the bitmap.
    let ix0 = (min_x - gx0).max(0);
    let ix1 = (max_x - gx0).min(gw);
    let iy0 = (min_y - gy0).max(0);
    let iy1 = (max_y - gy0).min(gh);
    if ix0 >= ix1 || iy0 >= iy1 {
        return;
    }
    let stride = buf_w as usize;
    for iy in iy0..iy1 {
        let row = (gy0 + iy) as usize * stride;
        match bmp.kind {
            GlyphKind::Mask => {
                let src = (iy * gw) as usize;
                for ix in ix0..ix1 {
                    let a = bmp.data[src + ix as usize];
                    if a > 0 {
                        let idx = row + (gx0 + ix) as usize;
                        pixels[idx] = blend_pixel(pixels[idx], rgb[0], rgb[1], rgb[2], a);
                    }
                }
            }
            GlyphKind::Color => {
                let src = (iy * gw * 4) as usize;
                for ix in ix0..ix1 {
                    let si = src + ix as usize * 4;
                    let a = bmp.data[si + 3];
                    if a > 0 {
                        let idx = row + (gx0 + ix) as usize;
                        pixels[idx] =
                            blend_pixel(pixels[idx], bmp.data[si], bmp.data[si + 1], bmp.data[si + 2], a);
                    }
                }
            }
        }
    }
}

/// Real rasterizer: shapes ONE char through cosmic-text (so font fallback
/// works) and renders it through swash.
pub struct CosmicGlyphSource<'a> {
    pub font_system: &'a mut FontSystem,
    pub swash: &'a mut SwashCache,
    /// Scratch single-line buffer reused for every miss.
    pub shaper: &'a mut Buffer,
    pub family: &'a str,
}

impl GlyphSource for CosmicGlyphSource<'_> {
    fn rasterize(&mut self, key: &GlyphKey) -> Option<GlyphBitmap> {
        let size = f32::from_bits(key.size_bits);
        let line_h = f32::from_bits(key.line_h_bits);
        let scale = f32::from_bits(key.scale_bits);
        let fs = &mut *self.font_system;
        self.shaper.set_metrics(fs, Metrics::new(size, line_h));
        self.shaper.set_size(fs, None, Some(line_h));
        let mut tmp = [0u8; 4];
        let text: &str = key.ch.encode_utf8(&mut tmp);
        let shaping = if key.ch.is_ascii() { Shaping::Basic } else { Shaping::Advanced };
        self.shaper.set_text(fs, text, key.style.attrs(self.family), shaping);
        self.shaper.shape_until_scroll(fs, false);
        let run = self.shaper.layout_runs().next()?;
        let glyph = run.glyphs.first()?;
        let phase = bin_from_phase(key.x_bin).as_float();
        let physical = glyph.physical((phase, 0.0), scale);
        let baseline = (run.line_y * scale).round() as i32;
        let image = self.swash.get_image_uncached(fs, physical.cache_key)?;
        let (w, h) = (image.placement.width, image.placement.height);
        if w == 0 || h == 0 {
            return None;
        }
        let (kind, data) = match image.content {
            SwashContent::Mask => (GlyphKind::Mask, image.data),
            SwashContent::SubpixelMask => {
                let d = image
                    .data
                    .as_chunks::<4>().0.iter()
                    .map(|p| ((p[0] as u16 + p[1] as u16 + p[2] as u16) / 3) as u8)
                    .collect();
                (GlyphKind::Mask, d)
            }
            SwashContent::Color => (GlyphKind::Color, image.data),
        };
        Some(GlyphBitmap {
            left: physical.x + image.placement.left,
            top: physical.y + baseline - image.placement.top,
            w,
            h,
            kind,
            data,
        })
    }
}

/// One [`draw_cell_glyph`] request (h-02c3a): which glyph to shape, at what
/// metrics/scale, at what float pixel origin, in what color.
#[derive(Clone, Copy, Debug)]
pub struct CellRequest {
    pub ch: char,
    pub style: GlyphStyle,
    pub size: f32,
    pub line_h: f32,
    pub scale: f32,
    pub ox: f32,
    pub oy: f32,
    pub rgb: [u8; 3],
}

/// Draw one cell glyph whose cell origin is the float pixel `(ox, oy)` (the
/// same value the old path handed to `draw_text_buffer`).
pub fn draw_cell_glyph(
    cache: &mut GlyphCache,
    font_system: &mut FontSystem,
    swash: &mut SwashCache,
    shaper: &mut Buffer,
    pixels: &mut [u32],
    surface: &PaintSurface,
    request: &CellRequest,
) {
    let (xi, bin) = SubpixelBin::new(request.ox);
    let yi = request.oy.trunc() as i32; // y is hinted to whole pixels, like cosmic-text
    let key = GlyphKey::new(
        request.ch,
        request.style,
        request.size,
        request.line_h,
        request.scale,
        bin_phase(bin),
    );
    let family = cache.family().to_string();
    let mut src = CosmicGlyphSource { font_system, swash, shaper, family: &family };
    if let Some(bmp) = cache.get(&mut src, key) {
        blit_glyph(pixels, surface, bmp, xi, yi, request.rgb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::ClipBounds;

    /// Counts rasterizations; `fallback` chars come out tagged 0xFB so a test
    /// can tell the fallback face from the primary one.
    struct Mock {
        calls: Vec<GlyphKey>,
        missing: Vec<char>,
        fallback: Vec<char>,
    }
    impl Mock {
        fn new() -> Self {
            Self { calls: vec![], missing: vec![' '], fallback: vec!['한', '漢'] }
        }
    }
    impl GlyphSource for Mock {
        fn rasterize(&mut self, key: &GlyphKey) -> Option<GlyphBitmap> {
            self.calls.push(*key);
            if self.missing.contains(&key.ch) {
                return None;
            }
            let wide = cell_span(key.ch) == 2;
            let (w, h) = if wide { (14u32, 14u32) } else { (7, 11) };
            let tag = if self.fallback.contains(&key.ch) { 0xFB } else { 0xFF };
            Some(GlyphBitmap { left: 1, top: -10, w, h, kind: GlyphKind::Mask, data: vec![tag; (w * h) as usize] })
        }
    }

    fn key(ch: char, scale: f32, bin: u8) -> GlyphKey {
        GlyphKey::new(ch, GlyphStyle::Regular, 14.0, 20.0, scale, bin)
    }

    #[test]
    fn hit_after_miss_rasterizes_once() {
        let mut c = GlyphCache::new("Fira Code");
        let mut m = Mock::new();
        assert!(c.get(&mut m, key('A', 1.0, 0)).is_some());
        for _ in 0..50 {
            assert!(c.get(&mut m, key('A', 1.0, 0)).is_some());
        }
        assert_eq!(m.calls.len(), 1);
        assert_eq!(c.stats().misses, 1);
        assert_eq!(c.stats().hits, 50);
    }

    #[test]
    fn key_distinguishes_char_style_size_scale_phase() {
        let mut c = GlyphCache::new("Fira Code");
        let mut m = Mock::new();
        let base = key('A', 1.0, 0);
        let variants = [
            key('B', 1.0, 0),
            key('A', 1.5, 0),
            key('A', 1.0, 2),
            GlyphKey::new('A', GlyphStyle::Bold, 14.0, 20.0, 1.0, 0),
            GlyphKey::new('A', GlyphStyle::Regular, 16.0, 20.0, 1.0, 0),
            GlyphKey::new('A', GlyphStyle::Regular, 14.0, 24.0, 1.0, 0),
        ];
        c.get(&mut m, base);
        for v in variants {
            assert_ne!(v, base);
            c.get(&mut m, v);
        }
        assert_eq!(m.calls.len(), 1 + variants.len(), "every axis is its own entry");
        assert_eq!(c.len(), 1 + variants.len());
    }

    #[test]
    fn missing_glyph_is_negative_cached() {
        let mut c = GlyphCache::new("Fira Code");
        let mut m = Mock::new();
        assert!(c.get(&mut m, key(' ', 1.0, 0)).is_none());
        assert!(c.get(&mut m, key(' ', 1.0, 0)).is_none());
        assert_eq!(m.calls.len(), 1);
    }

    #[test]
    fn growth_is_bounded_by_entries_and_keeps_recent() {
        let mut c = GlyphCache::with_limits("Fira Code", 16, usize::MAX);
        let mut m = Mock::new();
        for i in 0..200u32 {
            let ch = char::from_u32(0x100 + i).unwrap();
            c.get(&mut m, key(ch, 1.0, 0));
            assert!(c.len() <= 16, "len {} at {}", c.len(), i);
        }
        assert!(c.stats().evictions > 0);
        // the most recent glyph survived, the oldest did not
        assert!(c.contains(&key(char::from_u32(0x100 + 199).unwrap(), 1.0, 0)));
        assert!(!c.contains(&key(char::from_u32(0x100).unwrap(), 1.0, 0)));
    }

    #[test]
    fn growth_is_bounded_by_bytes() {
        let mut c = GlyphCache::with_limits("Fira Code", 100_000, 4096);
        let mut m = Mock::new();
        for i in 0..500u32 {
            c.get(&mut m, key(char::from_u32(0x100 + i).unwrap(), 1.0, 0));
            assert!(c.bytes() <= 4096 + 512, "bytes {} at {}", c.bytes(), i);
        }
    }

    #[test]
    fn lru_keeps_hot_glyph_through_churn() {
        let mut c = GlyphCache::with_limits("Fira Code", 8, usize::MAX);
        let mut m = Mock::new();
        let hot = key('A', 1.0, 0);
        for i in 0..100u32 {
            c.get(&mut m, hot);
            c.get(&mut m, key(char::from_u32(0x200 + i).unwrap(), 1.0, 0));
        }
        let hot_calls = m.calls.iter().filter(|k| k.ch == 'A').count();
        assert_eq!(hot_calls, 1, "hot glyph never re-rasterized");
    }

    #[test]
    fn scale_change_invalidates_old_scale_only() {
        let mut c = GlyphCache::new("Fira Code");
        let mut m = Mock::new();
        c.get(&mut m, key('A', 1.0, 0));
        c.get(&mut m, key('A', 2.0, 0));
        assert_eq!(m.calls.len(), 2, "new scale never hits the old raster");
        let before = c.bytes();
        c.invalidate_scale(1.0);
        assert_eq!(c.len(), 1);
        assert!(c.bytes() < before);
        assert!(!c.contains(&key('A', 1.0, 0)));
        assert!(c.contains(&key('A', 2.0, 0)));
        c.get(&mut m, key('A', 1.0, 0));
        assert_eq!(m.calls.len(), 3, "invalidated scale re-rasterizes");
    }

    #[test]
    fn family_change_clears() {
        let mut c = GlyphCache::new("Fira Code");
        let mut m = Mock::new();
        c.get(&mut m, key('A', 1.0, 0));
        c.set_family("Fira Code");
        assert_eq!(c.len(), 1, "same family keeps the cache");
        c.set_family("Hack");
        assert_eq!(c.len(), 0);
        assert_eq!(c.bytes(), 0);
    }

    #[test]
    fn wide_chars_span_two_cells() {
        assert_eq!(cell_span('a'), 1);
        assert_eq!(cell_span('─'), 1);
        assert_eq!(cell_span('한'), 2);
        assert_eq!(cell_span('漢'), 2);
        assert_eq!(cell_span('Ａ'), 2); // full-width Latin
        let plan = plan_row_glyphs(['a', '한', '\0', 'b']);
        assert_eq!(
            plan,
            vec![
                CellGlyph { col: 0, ch: 'a', cells: 1 },
                CellGlyph { col: 1, ch: '한', cells: 2 },
                CellGlyph { col: 3, ch: 'b', cells: 1 },
            ]
        );
    }

    #[test]
    fn plan_skips_blanks_and_controls_and_swallows_wide_tail() {
        let plan = plan_row_glyphs([' ', ' ', 'x', '\0', '\t', '漢', ' ', 'y']);
        let cols: Vec<(usize, char)> = plan.iter().map(|g| (g.col, g.ch)).collect();
        assert_eq!(cols, vec![(2, 'x'), (5, '漢'), (7, 'y')]);
        // wide char whose tail cell is not NUL still takes 2 cells
        let plan = plan_row_glyphs(['漢', 'z', 'q']);
        assert_eq!(plan.iter().map(|g| g.col).collect::<Vec<_>>(), vec![0, 2]);
    }

    #[test]
    fn fallback_font_glyph_is_cached_like_any_other() {
        let mut c = GlyphCache::new("Fira Code");
        let mut m = Mock::new();
        let b = c.get(&mut m, key('한', 1.0, 0)).unwrap();
        assert_eq!(b.data[0], 0xFB, "came from the fallback face");
        assert_eq!((b.w, b.h), (14, 14));
        c.get(&mut m, key('한', 1.0, 0));
        assert_eq!(m.calls.len(), 1);
    }

    fn solid(w: u32, h: u32) -> GlyphBitmap {
        GlyphBitmap { left: 0, top: 0, w, h, kind: GlyphKind::Mask, data: vec![255; (w * h) as usize] }
    }

    #[test]
    fn blit_places_and_tints() {
        let mut px = vec![0u32; 8 * 8];
        let clip = ClipBounds { left: 0, top: 0, right: 8, bottom: 8 };
        blit_glyph(&mut px, &PaintSurface { width: 8, height: 8, clip }, &solid(2, 2), 3, 4, [10, 20, 30]);
        let col = (10u32 << 16) | (20 << 8) | 30;
        for y in 0..8 {
            for x in 0..8 {
                let inside = (3..5).contains(&x) && (4..6).contains(&y);
                assert_eq!(px[y * 8 + x], if inside { col } else { 0 }, "({x},{y})");
            }
        }
    }

    #[test]
    fn blit_clips_to_clip_rect_and_buffer() {
        let mut px = vec![0u32; 8 * 8];
        let clip = ClipBounds { left: 2, top: 2, right: 5, bottom: 5 };
        blit_glyph(&mut px, &PaintSurface { width: 8, height: 8, clip }, &solid(8, 8), 0, 0, [255, 255, 255]);
        let lit: Vec<usize> = (0..64).filter(|&i| px[i] != 0).collect();
        assert_eq!(lit.len(), 9);
        assert!(lit.iter().all(|&i| (2..5).contains(&(i % 8)) && (2..5).contains(&(i / 8))));
        // partially off-buffer (negative origin / past the edge) must not panic
        let clip = ClipBounds { left: -50, top: -50, right: 50, bottom: 50 };
        blit_glyph(&mut px, &PaintSurface { width: 8, height: 8, clip }, &solid(4, 4), -2, -2, [1, 1, 1]);
        blit_glyph(&mut px, &PaintSurface { width: 8, height: 8, clip }, &solid(4, 4), 6, 6, [1, 1, 1]);
        blit_glyph(&mut px, &PaintSurface { width: 8, height: 8, clip }, &solid(4, 4), 100, 100, [1, 1, 1]);
    }

    #[test]
    fn blit_color_bitmap_uses_own_rgb() {
        let mut px = vec![0u32; 4];
        let bmp = GlyphBitmap {
            left: 0, top: 0, w: 1, h: 1, kind: GlyphKind::Color, data: vec![200, 100, 50, 255],
        };
        let clip = ClipBounds { left: 0, top: 0, right: 2, bottom: 2 };
        blit_glyph(&mut px, &PaintSurface { width: 2, height: 2, clip }, &bmp, 1, 1, [9, 9, 9]);
        assert_eq!(px[3], (200u32 << 16) | (100 << 8) | 50);
    }

    #[test]
    fn subpixel_phase_roundtrips_through_key() {
        for (pos, want_x, want_bin) in [(10.0f32, 10, 0u8), (10.3, 10, 1), (10.5, 10, 2), (10.7, 10, 3), (10.9, 11, 0)] {
            let (x, bin) = SubpixelBin::new(pos);
            assert_eq!((x, bin_phase(bin)), (want_x, want_bin), "pos {pos}");
            assert_eq!(bin_phase(bin_from_phase(bin_phase(bin))), bin_phase(bin));
        }
    }

    /// Real font path. Skipped when no font is available (headless CI images).
    #[test]
    fn cosmic_source_rasterizes_ascii_with_bundled_font() {
        let mut db = cosmic_text::fontdb::Database::new();
        db.load_font_data(include_bytes!("../assets/fonts/FiraCode-Regular.ttf").to_vec());
        let mut fs = FontSystem::new_with_locale_and_db("en-US".to_string(), db);
        let mut swash = SwashCache::new();
        let mut shaper = Buffer::new(&mut fs, Metrics::new(14.0, 20.0));
        let mut cache = GlyphCache::new("Fira Code");
        let mut src = CosmicGlyphSource { font_system: &mut fs, swash: &mut swash, shaper: &mut shaper, family: "Fira Code" };
        let k = key('A', 1.0, 0);
        let b = cache.get(&mut src, k).expect("A rasterizes").clone();
        assert!(b.w > 3 && b.h > 5 && b.w < 14 && b.h < 20, "{}x{}", b.w, b.h);
        assert!(b.data.iter().any(|&a| a > 128), "has solid coverage");
        assert!(cache.get(&mut src, key(' ', 1.0, 0)).is_none());
        // HiDPI raster is bigger
        let b2 = cache.get(&mut src, key('A', 2.0, 0)).unwrap();
        assert!(b2.h > b.h);
        // sub-pixel phases render different coverage
        let b3 = cache.get(&mut src, key('A', 1.0, 2)).unwrap().clone();
        assert_ne!(b.data, b3.data);
    }
}
