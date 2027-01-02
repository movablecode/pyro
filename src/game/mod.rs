//! `pyro.game` — Lightweight 2D software-rendered framebuffer engine (G1).
//!
//! Framebuffer format: `fb` stores `0x00RRGGBB` packed `u32` values matching
//! `softbuffer 0.4`. Alpha blending is computed against the destination pixel
//! during writes according to `self.blend`.

pub mod apng;
pub mod font;
pub mod gpu_compositor;
pub mod hangul;
pub mod loop_state;
pub mod palette;
pub mod sprite;
pub mod tilemap;
pub mod ttf_font;
pub mod window;

pub use gpu_compositor::{resolve_compositor_mode, CompositorMode};

/// Sprite scaling filter mode shared by CPU and GPU compositors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SpriteFilterMode {
    /// Default: integer scale uses nearest-neighbor; fractional scale uses bilinear.
    #[default]
    Smooth,
    /// Always nearest-neighbor (crisp pixel edges at every scale).
    Crisp,
}

impl SpriteFilterMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "smooth" => Some(Self::Smooth),
            "crisp" => Some(Self::Crisp),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Smooth => "smooth",
            Self::Crisp => "crisp",
        }
    }
}

pub fn resolve_sprite_filter_mode(explicit: Option<&str>) -> Result<SpriteFilterMode, String> {
    match explicit {
        Some(raw) => SpriteFilterMode::parse(raw).ok_or_else(|| {
            format!("invalid sprite_filter {raw:?} (expected \"smooth\" or \"crisp\")")
        }),
        None => Ok(SpriteFilterMode::Smooth),
    }
}

pub const DEFAULT_W: u32 = 640;
pub const DEFAULT_H: u32 = 480;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendMode {
    Alpha,
    Add,
    Mul,
    None,
}

impl Default for BlendMode {
    fn default() -> Self {
        BlendMode::Alpha
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// Rendering backend selection for `pyro.game` (`gpu` default with fail-open CPU fallback).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GameBackendMode {
    #[default]
    Gpu,
    Cpu,
}

impl GameBackendMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gpu" => Some(Self::Gpu),
            "cpu" => Some(Self::Cpu),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }
}

/// Resolve backend mode using precedence: explicit Lua opt > `PYRO_GAME_BACKEND` env > default `gpu`.
pub fn resolve_backend_mode(explicit: Option<&str>) -> Result<GameBackendMode, String> {
    if let Some(raw) = explicit {
        return GameBackendMode::parse(raw)
            .ok_or_else(|| format!("invalid game backend {raw:?} (expected \"gpu\" or \"cpu\")"));
    }
    if let Ok(env_val) = std::env::var("PYRO_GAME_BACKEND") {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            return GameBackendMode::parse(trimmed).ok_or_else(|| {
                format!("invalid PYRO_GAME_BACKEND={trimmed:?} (expected \"gpu\" or \"cpu\")")
            });
        }
    }
    Ok(GameBackendMode::Gpu)
}

/// Runtime status returned by `pyro.game.backend_info()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameBackendInfo {
    pub requested: GameBackendMode,
    pub active: GameBackendMode,
    pub gpu_compiled: bool,
    pub fallback_reason: Option<String>,
    pub adapter_name: Option<String>,
    pub adapter_backend: Option<String>,
}

impl Default for GameBackendInfo {
    fn default() -> Self {
        Self {
            requested: GameBackendMode::Gpu,
            active: GameBackendMode::Cpu,
            gpu_compiled: cfg!(feature = "gpu"),
            fallback_reason: if cfg!(feature = "gpu") {
                None
            } else {
                Some("binary built without gpu feature".to_string())
            },
            adapter_name: None,
            adapter_backend: None,
        }
    }
}

/// Default taskbar / dock reservation in logical pixels when estimating monitor
/// work area from `winit`'s full monitor size.
pub const DEFAULT_WORK_AREA_CHROME_H: u32 = 48;
/// Default window decoration margins (borders + title bar) in logical pixels.
pub const DEFAULT_WINDOW_CHROME_W: u32 = 16;
pub const DEFAULT_WINDOW_CHROME_H: u32 = 36;

/// Compute the largest integer window scale (`>= 1`) whose physical inner size
/// fits inside the monitor's usable work area after subtracting DPI-scaled
/// window chrome (`chrome_w`, `chrome_h`).
///
/// - `logical_w`, `logical_h`: game logical framebuffer size (px)
/// - `work_area_w`, `work_area_h`: usable monitor work-area size (physical px)
/// - `dpi_scale`: monitor scale factor (`> 0.0`; invalid values default to `1.0`)
/// - `chrome_w`, `chrome_h`: window decoration margins (logical px, scaled by `dpi_scale`)
///
/// Always returns at least `1`.
pub fn fit_auto_scale(
    logical_w: u32,
    logical_h: u32,
    work_area_w: u32,
    work_area_h: u32,
    dpi_scale: f64,
    chrome_w: u32,
    chrome_h: u32,
) -> u32 {
    let lw = logical_w.max(1) as f64;
    let lh = logical_h.max(1) as f64;
    let dpi = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    let avail_w = (work_area_w as f64 - (chrome_w as f64) * dpi).max(0.0);
    let avail_h = (work_area_h as f64 - (chrome_h as f64) * dpi).max(0.0);
    let sx = (avail_w / lw).floor();
    let sy = (avail_h / lh).floor();
    let best = sx.min(sy);
    if !best.is_finite() || best < 1.0 {
        1
    } else {
        best.min(8.0) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameOpenRequest {
    pub w: u32,
    pub h: u32,
    pub scale: u32,
    /// When `true`, `GameWindow` picks the largest integer scale fitting the monitor work area.
    pub scale_auto: bool,
    /// When `true`, opens the game window directly in borderless fullscreen.
    pub fullscreen: bool,
    pub title: String,
    pub fps: u32,
    pub backend: GameBackendMode,
    /// Opt-in GPU sprite/shape compositor (defaults strictly to `Cpu`).
    pub compositor: CompositorMode,
}

/// CPU-side logical framebuffer (`w x h`, `0x00RRGGBB`).
pub struct GameSurface {
    pub w: u32,
    pub h: u32,
    /// Packed `0x00RRGGBB` pixels matching `softbuffer::Buffer`.
    pub fb: Vec<u32>,
    pub blend: BlendMode,
    pub global_alpha: f32,
    pub clip: Option<ClipRect>,
    pub title: String,
    pub scale: u32,
    pub fps: u32,
    /// Toggled by `Ctrl+K` on the game window (routing hook for G4).
    pub game_key_mode: bool,
    pub dirty: bool,
    /// Optional palette quantization + Bayer 8x8 ordered dithering filter (disabled by default).
    pub palette: palette::PaletteFilter,
    /// Requested compositor mode (`"cpu"` by default; only `"gpu"` when explicitly opted in).
    pub compositor_requested: CompositorMode,
    /// Active compositor mode (only `Gpu` when requested AND GPU backend is active).
    pub compositor_active: CompositorMode,
    /// Sprite scaling filter mode (`Smooth` default, `Crisp` forces nearest).
    pub sprite_filter: SpriteFilterMode,
    /// Per-frame GPU draw command list (empty/untouched when `compositor_requested == Cpu`).
    pub draw_list: gpu_compositor::DrawList,
}

/// Parse `"#rrggbb"` or `"#rrggbbaa"` into `[r, g, b, a]`.
pub fn parse_color_hex(s: &str) -> Result<[u8; 4], String> {
    let hex = s.trim();
    let Some(digits) = hex.strip_prefix('#') else {
        return Err(format!("game color hex must start with '#' (got {s:?})"));
    };
    let parse_byte = |i: usize| -> Result<u8, String> {
        u8::from_str_radix(&digits[i..i + 2], 16)
            .map_err(|_| format!("invalid hex byte in color {s:?}"))
    };
    match digits.len() {
        6 => Ok([parse_byte(0)?, parse_byte(2)?, parse_byte(4)?, 255]),
        8 => Ok([parse_byte(0)?, parse_byte(2)?, parse_byte(4)?, parse_byte(6)?]),
        _ => Err(format!(
            "game color hex must be '#rrggbb' or '#rrggbbaa' (got {s:?})"
        )),
    }
}

/// Parse a TUI 16-color palette index `0..=15` into opaque `[r, g, b, 255]`.
pub fn parse_color_palette(idx: u8) -> Result<[u8; 4], String> {
    if idx > 15 {
        return Err(format!("game palette index must be 0..=15 (got {idx})"));
    }
    let [r, g, b] = crate::tui::dos_color(idx);
    Ok([r, g, b, 255])
}

#[inline]
pub fn pack_rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
fn unpack_rgb(px: u32) -> (u8, u8, u8) {
    (((px >> 16) & 0xFF) as u8, ((px >> 8) & 0xFF) as u8, (px & 0xFF) as u8)
}

#[inline]
fn blend_pixel(dst: u32, src: [u8; 4], mode: BlendMode) -> u32 {
    let [sr, sg, sb, sa] = src;
    match mode {
        BlendMode::None => pack_rgb(sr, sg, sb),
        BlendMode::Alpha => {
            if sa == 255 {
                return pack_rgb(sr, sg, sb);
            }
            if sa == 0 {
                return dst;
            }
            let (dr, dg, db) = unpack_rgb(dst);
            let a = sa as u32;
            let inv = 255 - a;
            let r = ((sr as u32 * a + dr as u32 * inv + 127) / 255) as u8;
            let g = ((sg as u32 * a + dg as u32 * inv + 127) / 255) as u8;
            let b = ((sb as u32 * a + db as u32 * inv + 127) / 255) as u8;
            pack_rgb(r, g, b)
        }
        BlendMode::Add => {
            let (dr, dg, db) = unpack_rgb(dst);
            let a = sa as u32;
            let r = (dr as u32 + (sr as u32 * a + 127) / 255).min(255) as u8;
            let g = (dg as u32 + (sg as u32 * a + 127) / 255).min(255) as u8;
            let b = (db as u32 + (sb as u32 * a + 127) / 255).min(255) as u8;
            pack_rgb(r, g, b)
        }
        BlendMode::Mul => {
            let (dr, dg, db) = unpack_rgb(dst);
            let r = ((dr as u32 * sr as u32 + 127) / 255) as u8;
            let g = ((dg as u32 * sg as u32 + 127) / 255) as u8;
            let b = ((db as u32 * sb as u32 + 127) / 255) as u8;
            blend_pixel(dst, [r, g, b, sa], BlendMode::Alpha)
        }
    }
}

impl GameSurface {
    pub fn new(w: u32, h: u32) -> Self {
        let w = w.max(1);
        let h = h.max(1);
        Self {
            w,
            h,
            fb: vec![0u32; (w as usize).saturating_mul(h as usize)],
            blend: BlendMode::Alpha,
            global_alpha: 1.0,
            clip: None,
            title: "pyro game".to_string(),
            scale: 1,
            fps: 30,
            game_key_mode: false,
            dirty: true,
            palette: palette::PaletteFilter::new_disabled(),
            compositor_requested: CompositorMode::Cpu,
            compositor_active: CompositorMode::Cpu,
            sprite_filter: SpriteFilterMode::Smooth,
            draw_list: gpu_compositor::DrawList::default(),
        }
    }

    pub fn set_clip(&mut self, rect: Option<ClipRect>) {
        self.clip = rect;
    }

    pub fn set_alpha(&mut self, alpha: f32) {
        self.global_alpha = if alpha.is_nan() {
            0.0
        } else {
            alpha.clamp(0.0, 1.0)
        };
    }

    pub fn set_blend(&mut self, mode: BlendMode) {
        self.blend = mode;
    }

    #[inline]
    fn clip_bounds(&self) -> (i32, i32, i32, i32) {
        let (sw, sh) = (self.w as i32, self.h as i32);
        match self.clip {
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

    pub fn clear(&mut self, color: [u8; 4]) {
        let (x0, y0, x1, y1) = self.clip_bounds();
        if self.clip.is_none() {
            let px = pack_rgb(color[0], color[1], color[2]);
            self.fb.fill(px);
            self.dirty = true;
            return;
        }
        let w = self.w as usize;
        for y in y0..y1 {
            let row = (y as usize) * w;
            for x in x0..x1 {
                let idx = row + x as usize;
                self.fb[idx] = blend_pixel(self.fb[idx], color, BlendMode::None);
            }
        }
        self.dirty = true;
    }

    #[inline]
    pub fn pixel(&mut self, x: i32, y: i32, color: [u8; 4]) {
        let (x0, y0, x1, y1) = self.clip_bounds();
        if x < x0 || x >= x1 || y < y0 || y >= y1 {
            return;
        }
        let idx = (y as usize) * (self.w as usize) + (x as usize);
        self.fb[idx] = blend_pixel(self.fb[idx], color, self.blend);
        self.dirty = true;
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        let x0 = x.max(cx0);
        let y0 = y.max(cy0);
        let x1 = x.saturating_add(w).min(cx1);
        let y1 = y.saturating_add(h).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = self.w as usize;
        let mode = self.blend;
        for py in y0..y1 {
            let row = (py as usize) * stride;
            for px in x0..x1 {
                let idx = row + px as usize;
                self.fb[idx] = blend_pixel(self.fb[idx], color, mode);
            }
        }
        self.dirty = true;
    }

    #[inline]
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 4]) {
        self.fill(x, y, w, h, color);
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x1 = x.saturating_add(w - 1);
        let y1 = y.saturating_add(h - 1);
        // top & bottom
        self.fill(x, y, w, 1, color);
        if h > 1 {
            self.fill(x, y1, w, 1, color);
        }
        // left & right (exclude corners to avoid double-blending)
        if h > 2 {
            self.fill(x, y + 1, 1, h - 2, color);
            if w > 1 {
                self.fill(x1, y + 1, 1, h - 2, color);
            }
        }
    }

    /// Integer Bresenham line rasterizer.
    pub fn line(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, color: [u8; 4]) {
        let mut x = x1;
        let mut y = y1;
        let dx = (x2 as i64 - x1 as i64).abs();
        let dy = -(y2 as i64 - y1 as i64).abs();
        let sx: i32 = if x1 < x2 { 1 } else { -1 };
        let sy: i32 = if y1 < y2 { 1 } else { -1 };
        let mut err = dx + dy;
        let max_steps = (dx - dy).saturating_add(2).min(65_536);
        for _ in 0..max_steps {
            self.pixel(x, y, color);
            if x == x2 && y == y2 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                if x == x2 {
                    break;
                }
                err += dy;
                x = x.saturating_add(sx);
            }
            if e2 <= dx {
                if y == y2 {
                    break;
                }
                err += dx;
                y = y.saturating_add(sy);
            }
        }
    }

    /// Midpoint circle outline.
    pub fn circle(&mut self, cx: i32, cy: i32, r: i32, color: [u8; 4]) {
        if r < 0 {
            return;
        }
        if r == 0 {
            self.pixel(cx, cy, color);
            return;
        }
        let mut x = r;
        let mut y = 0i32;
        let mut err = 1 - x;
        while x >= y {
            self.pixel(cx + x, cy + y, color);
            self.pixel(cx + y, cy + x, color);
            self.pixel(cx - y, cy + x, color);
            self.pixel(cx - x, cy + y, color);
            self.pixel(cx - x, cy - y, color);
            self.pixel(cx - y, cy - x, color);
            self.pixel(cx + y, cy - x, color);
            self.pixel(cx + x, cy - y, color);
            y += 1;
            if err < 0 {
                err += 2 * y + 1;
            } else {
                x -= 1;
                err += 2 * (y - x) + 1;
            }
        }
    }

    /// Scanline filled circle.
    pub fn fill_circle(&mut self, cx: i32, cy: i32, r: i32, color: [u8; 4]) {
        if r < 0 {
            return;
        }
        if r == 0 {
            self.pixel(cx, cy, color);
            return;
        }
        let r2 = (r as i64) * (r as i64);
        for dy in -r..=r {
            let rem = r2 - (dy as i64) * (dy as i64);
            let dx = (rem as f64).sqrt().floor() as i32;
            self.fill(cx - dx, cy + dy, dx * 2 + 1, 1, color);
        }
    }
}

/// Measure mixed ASCII (8x8) + Hangul (16x16) text width in logical pixels.
pub fn text_width_mixed(text: &str, opts: font::TextOpts) -> u32 {
    let scale = opts.scale.clamp(1, 8);
    let hfont = hangul::HangulFont::builtin();
    let mut w = 0u32;
    for ch in text.chars() {
        if ch.is_ascii() {
            if (0x20..=0x7E).contains(&(ch as u32)) {
                w = w.saturating_add(font::GLYPH_W * scale);
            }
        } else if hfont.glyph(ch).is_some() {
            w = w.saturating_add(hangul::HANGUL_W * scale);
        }
    }
    w
}

/// Record mixed ASCII (8x8) + Hangul (16x16) text onto `surf.draw_list` as batched
/// `R8Uint` 1 B/px glyph mask quads (zero CPU fallback).
pub fn record_text_mixed_gpu(
    surf: &mut GameSurface,
    text: &str,
    x: i32,
    y: i32,
    color: [u8; 4],
    opts: font::TextOpts,
) {
    let scale = opts.scale.clamp(1, 8);
    let ascii_y_off = (4 * scale) as i32;
    let afont = font::Font8x8::builtin();
    let hfont = hangul::HangulFont::builtin();
    let mut cx = x;
    for ch in text.chars() {
        if ch.is_ascii() {
            if let Some(bm) = afont.glyph(ch) {
                let mut alpha = Vec::with_capacity(8 * 8);
                for row in bm {
                    for bit in (0..8).rev() {
                        alpha.push(if (row >> bit) & 1 != 0 { 255 } else { 0 });
                    }
                }
                let key = 0xA5_00_00_00_00_00_00_00u64 ^ (ch as u64);
                surf.draw_list.push_glyph_mask(
                    key,
                    8,
                    8,
                    std::sync::Arc::from(alpha.as_slice()),
                    cx,
                    y + ascii_y_off,
                    color,
                    scale,
                    true,
                    surf.blend,
                    surf.clip,
                );
                cx = cx.saturating_add((font::GLYPH_W * scale) as i32);
            }
        } else if let Some(bm) = hfont.glyph(ch) {
            let mut alpha = Vec::with_capacity(16 * 16);
            for row in 0..16 {
                let b0 = bm[row * 2];
                let b1 = bm[row * 2 + 1];
                let bits = ((b0 as u16) << 8) | (b1 as u16);
                for bit in (0..16).rev() {
                    alpha.push(if (bits >> bit) & 1 != 0 { 255 } else { 0 });
                }
            }
            let key = 0xB6_00_00_00_00_00_00_00u64 ^ (ch as u64);
            surf.draw_list.push_glyph_mask(
                key,
                16,
                16,
                std::sync::Arc::from(alpha.as_slice()),
                cx,
                y,
                color,
                scale,
                true,
                surf.blend,
                surf.clip,
            );
            cx = cx.saturating_add((hangul::HANGUL_W * scale) as i32);
        }
    }
}

/// Draw mixed ASCII (8x8, vertically centered to 16px line) + Hangul (16x16) text.
/// Returns total horizontal advance in logical pixels.
pub fn draw_text_mixed(
    surf: &mut GameSurface,
    text: &str,
    x: i32,
    y: i32,
    color: [u8; 4],
    opts: font::TextOpts,
) -> u32 {
    let scale = opts.scale.clamp(1, 8);
    let clamped = font::TextOpts { scale };
    let ascii_y_off = (4 * scale) as i32;
    let mut cx = x;
    for ch in text.chars() {
        let adv = if ch.is_ascii() {
            font::draw_glyph_8x8(surf, ch, cx, y + ascii_y_off, color, clamped)
        } else {
            hangul::draw_hangul_char(surf, ch, cx, y, color, clamped)
        };
        cx = cx.saturating_add(adv as i32);
    }
    cx.saturating_sub(x).max(0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_colors() {
        assert_eq!(parse_color_hex("#ff00aa").unwrap(), [255, 0, 170, 255]);
        assert_eq!(parse_color_hex("#11223344").unwrap(), [0x11, 0x22, 0x33, 0x44]);
        assert!(parse_color_hex("ff00aa").is_err());
        assert!(parse_color_hex("#12345").is_err());
        assert!(parse_color_hex("#zzzzzz").is_err());
        assert_eq!(parse_color_palette(0).unwrap(), [11, 15, 22, 255]);
        assert_eq!(parse_color_palette(15).unwrap(), [240, 246, 252, 255]);
        assert!(parse_color_palette(16).is_err());
    }

    #[test]
    fn test_clear_and_pixel_bounds() {
        let mut s = GameSurface::new(16, 12);
        s.clear([10, 20, 30, 255]);
        assert_eq!(s.fb[0], pack_rgb(10, 20, 30));
        s.pixel(-5, 0, [255, 0, 0, 255]);
        s.pixel(100, 100, [255, 0, 0, 255]);
        s.pixel(2, 3, [255, 0, 0, 255]);
        assert_eq!(s.fb[3 * 16 + 2], pack_rgb(255, 0, 0));
    }

    #[test]
    fn test_fill_rect_and_clip() {
        let mut s = GameSurface::new(10, 10);
        s.clear([0, 0, 0, 255]);
        s.set_clip(Some(ClipRect { x: 2, y: 2, w: 4, h: 4 }));
        s.fill(0, 0, 10, 10, [0, 255, 0, 255]);
        assert_eq!(s.fb[1 * 10 + 1], 0);
        assert_eq!(s.fb[2 * 10 + 2], pack_rgb(0, 255, 0));
        assert_eq!(s.fb[5 * 10 + 5], pack_rgb(0, 255, 0));
        assert_eq!(s.fb[6 * 10 + 6], 0);
        s.set_clip(None);
        s.rect(1, 1, 4, 4, [255, 255, 0, 255]);
        assert_eq!(s.fb[1 * 10 + 1], pack_rgb(255, 255, 0));
        assert_eq!(s.fb[4 * 10 + 4], pack_rgb(255, 255, 0));
    }

    #[test]
    fn test_line_and_circle() {
        let mut s = GameSurface::new(20, 20);
        s.clear([0, 0, 0, 255]);
        s.line(0, 0, 9, 9, [255, 255, 255, 255]);
        for i in 0..10 {
            assert_eq!(s.fb[i * 20 + i], pack_rgb(255, 255, 255));
        }
        s.circle(10, 10, 4, [255, 0, 0, 255]);
        assert_eq!(s.fb[10 * 20 + 14], pack_rgb(255, 0, 0));
        assert_eq!(s.fb[6 * 20 + 10], pack_rgb(255, 0, 0));
        s.fill_circle(10, 10, 3, [0, 0, 255, 255]);
        assert_eq!(s.fb[10 * 20 + 10], pack_rgb(0, 0, 255));
    }

    #[test]
    fn test_alpha_blending() {
        let mut s = GameSurface::new(4, 4);
        s.clear([0, 0, 0, 255]);
        s.pixel(1, 1, [200, 100, 0, 128]);
        let (r, g, b) = unpack_rgb(s.fb[1 * 4 + 1]);
        assert!((r as i32 - 100).abs() <= 1);
        assert!((g as i32 - 50).abs() <= 1);
        assert_eq!(b, 0);
        s.blend = BlendMode::None;
        s.pixel(2, 2, [200, 100, 0, 128]);
        assert_eq!(s.fb[2 * 4 + 2], pack_rgb(200, 100, 0));
    }

    #[test]
    fn test_fit_auto_scale_common_displays() {
        // 1280x720 game -> 3413x1920 desktop = 2x
        assert_eq!(fit_auto_scale(1280, 720, 3413, 1920, 1.0, 0, 0), 2);
        assert_eq!(fit_auto_scale(1280, 720, 3413, 1920, 1.0, 16, 36), 2);
        // 1280x720 game -> 4K (3840x2160) exact work area = 3x
        assert_eq!(fit_auto_scale(1280, 720, 3840, 2160, 1.0, 0, 0), 3);
        // With window chrome on 4K, 3*1280 exceeds 3840-16 so it drops safely to 2x
        assert_eq!(fit_auto_scale(1280, 720, 3840, 2160, 1.0, 16, 36), 2);
        // 1280x720 game -> 1080p (1920x1080) = 1x
        assert_eq!(fit_auto_scale(1280, 720, 1920, 1080, 1.0, 0, 0), 1);
        assert_eq!(fit_auto_scale(1280, 720, 1920, 1080, 1.0, 16, 36), 1);
        // Small / degenerate work area clamps to 1
        assert_eq!(fit_auto_scale(1280, 720, 800, 600, 1.0, 16, 36), 1);
        assert_eq!(fit_auto_scale(1280, 720, 0, 0, 1.0, 0, 0), 1);
        // DPI scales chrome margin
        assert_eq!(fit_auto_scale(1280, 720, 3840, 2160, 2.0, 16, 36), 2);
        // Invalid DPI falls back safely to 1.0
        assert_eq!(fit_auto_scale(1280, 720, 3413, 1920, f64::NAN, 16, 36), 2);
        assert_eq!(fit_auto_scale(1280, 720, 3413, 1920, 0.0, 16, 36), 2);
        // Smaller logical game scales higher (capped at 8)
        assert_eq!(fit_auto_scale(640, 480, 3840, 2160, 1.0, 16, 36), 4);
    }
}
