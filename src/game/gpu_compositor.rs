//! Opt-in GPU sprite/shape compositor for `pyro.game` (v0.9.37 core).
//!
//! Default compositor is `CompositorMode::Cpu` — zero change in behavior, API,
//! or memory when a game does not explicitly request `compositor = "gpu"`.
//!
//! Key properties:
//! - 8-bit indexed sprites (`SpriteData::Indexed`) stay **1 byte/pixel** on GPU
//!   using `wgpu::TextureFormat::R8Uint` + a 256×1 `Rgba8Unorm` palette texture.
//!   Palette lookup happens in the WGSL fragment shader; sprites are never
//!   inflated to RGBA.
//! - `BlendMode::{Alpha, Add, Mul, None}` map to hardware blend pipelines.
//! - `ClipRect` maps to hardware scissor rects.
//! - When a frame contains operations not yet migrated to the GPU pipeline
//!   (v0.9.38: `text`, `circle`, `tiles`, `palette_apply`/dither), the frame
//!   cleanly falls back to the CPU framebuffer with zero visual divergence.

use std::sync::Arc;

use crate::game::sprite::{self, Sprite, SpriteData, SpriteOpts};
use crate::game::{BlendMode, ClipRect, GameSurface};

/// Compositor mode for `pyro.game` drawing (independent of display `backend`).
///
/// Default is `Cpu` (explicit opt-in): games must pass `compositor = "gpu"`
/// (or `"auto"`) to enable the GPU compositor. Headless, `--shot`, unit tests,
/// and CPU-only builds always fall back safely to `Cpu`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CompositorMode {
    #[default]
    Cpu,
    Auto,
    Gpu,
}

impl CompositorMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "cpu" => Some(Self::Cpu),
            "gpu" => Some(Self::Gpu),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }

    /// Whether this requested mode should record GPU draw commands when a GPU
    /// backend may be active.
    #[inline]
    pub const fn wants_gpu(self) -> bool {
        matches!(self, Self::Auto | Self::Gpu)
    }

    /// Resolve effective active mode given whether a hardware GPU backend is active.
    #[inline]
    pub const fn resolve_active(self, gpu_active: bool) -> Self {
        if self.wants_gpu() && gpu_active {
            Self::Gpu
        } else {
            Self::Cpu
        }
    }
}

/// Resolve compositor mode from an optional Lua argument (defaults strictly to `Cpu`).
pub fn resolve_compositor_mode(explicit: Option<&str>) -> Result<CompositorMode, String> {
    match explicit {
        Some(raw) => CompositorMode::parse(raw).ok_or_else(|| {
            format!("invalid compositor {raw:?} (expected \"cpu\", \"auto\", or \"gpu\")")
        }),
        None => Ok(CompositorMode::Cpu),
    }
}

/// A single recorded draw command for `CompositorMode::Gpu`.
#[derive(Clone, Debug)]
pub enum DrawCmd {
    Clear {
        color: [u8; 4],
        clip: Option<ClipRect>,
    },
    Fill {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color: [u8; 4],
        blend: BlendMode,
        clip: Option<ClipRect>,
    },
    Line {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: [u8; 4],
        blend: BlendMode,
        clip: Option<ClipRect>,
    },
    Sprite {
        key: u64,
        sprite: Arc<Sprite>,
        src: Option<(u32, u32, u32, u32)>,
        dst_x: i32,
        dst_y: i32,
        opts: SpriteOpts,
        blend: BlendMode,
        clip: Option<ClipRect>,
    },
    /// 1 byte/pixel `R8Uint` glyph alpha mask (built-in 8x8/16x16 or custom TTF/OTF).
    GlyphMask {
        key: u64,
        w: u32,
        h: u32,
        alpha: Arc<[u8]>,
        dst_x: i32,
        dst_y: i32,
        color: [u8; 4],
        scale: u32,
        threshold: bool,
        blend: BlendMode,
        clip: Option<ClipRect>,
    },
    /// Palette quantization + Bayer 8x8 ordered dithering post-process pass.
    PaletteDither {
        rect: Option<ClipRect>,
        lut: Arc<[u32]>,
        dither_table: [[i16; 8]; 8],
        no_dither: bool,
    },
}

/// Per-frame recorded command list (empty and untouched when `compositor == Cpu`).
#[derive(Clone, Debug, Default)]
pub struct DrawList {
    pub cmds: Vec<DrawCmd>,
    /// Set to `true` when a frame issues a draw op handled by CPU in v0.9.37
    /// (`text`, `circle`, `fill_circle`, `tiles`, `palette_apply`/dither).
    pub has_cpu_fallback: bool,
}

impl DrawList {
    pub fn clear(&mut self) {
        self.cmds.clear();
        self.has_cpu_fallback = false;
    }

    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }

    #[inline]
    pub fn sprite_key(spr: &Arc<Sprite>) -> u64 {
        Arc::as_ptr(spr) as usize as u64
    }

    #[inline]
    pub fn push_clear(&mut self, color: [u8; 4], clip: Option<ClipRect>) {
        // A full-screen clear invalidates earlier commands in the same frame.
        if clip.is_none() {
            self.cmds.clear();
            self.has_cpu_fallback = false;
        }
        self.cmds.push(DrawCmd::Clear { color, clip });
    }

    #[inline]
    pub fn push_fill(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color: [u8; 4],
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.cmds.push(DrawCmd::Fill {
            x,
            y,
            w,
            h,
            color,
            blend,
            clip,
        });
    }

    #[inline]
    pub fn push_rect(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color: [u8; 4],
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x1 = x.saturating_add(w - 1);
        let y1 = y.saturating_add(h - 1);
        self.push_fill(x, y, w, 1, color, blend, clip);
        if h > 1 {
            self.push_fill(x, y1, w, 1, color, blend, clip);
        }
        if h > 2 {
            self.push_fill(x, y + 1, 1, h - 2, color, blend, clip);
            if w > 1 {
                self.push_fill(x1, y + 1, 1, h - 2, color, blend, clip);
            }
        }
    }

    #[inline]
    pub fn push_line(
        &mut self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: [u8; 4],
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        self.cmds.push(DrawCmd::Line {
            x1,
            y1,
            x2,
            y2,
            color,
            blend,
            clip,
        });
    }

    #[inline]
    pub fn push_sprite(
        &mut self,
        spr: Arc<Sprite>,
        src: Option<(u32, u32, u32, u32)>,
        dst_x: i32,
        dst_y: i32,
        opts: SpriteOpts,
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        let key = Self::sprite_key(&spr);
        self.push_sprite_with_key(key, spr, src, dst_x, dst_y, opts, blend, clip);
    }

    #[inline]
    pub fn push_sprite_with_key(
        &mut self,
        key: u64,
        spr: Arc<Sprite>,
        src: Option<(u32, u32, u32, u32)>,
        dst_x: i32,
        dst_y: i32,
        opts: SpriteOpts,
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        self.cmds.push(DrawCmd::Sprite {
            key,
            sprite: spr,
            src,
            dst_x,
            dst_y,
            opts,
            blend,
            clip,
        });
    }

    /// Record a midpoint circle outline as exact pixel `Fill` commands (pixel-exact CPU parity).
    pub fn push_circle(
        &mut self,
        cx: i32,
        cy: i32,
        r: i32,
        color: [u8; 4],
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        if r < 0 {
            return;
        }
        if r == 0 {
            self.push_fill(cx, cy, 1, 1, color, blend, clip);
            return;
        }
        let mut x = r;
        let mut y = 0i32;
        let mut err = 1 - x;
        while x >= y {
            self.push_fill(cx + x, cy + y, 1, 1, color, blend, clip);
            self.push_fill(cx + y, cy + x, 1, 1, color, blend, clip);
            self.push_fill(cx - y, cy + x, 1, 1, color, blend, clip);
            self.push_fill(cx - x, cy + y, 1, 1, color, blend, clip);
            self.push_fill(cx - x, cy - y, 1, 1, color, blend, clip);
            self.push_fill(cx - y, cy - x, 1, 1, color, blend, clip);
            self.push_fill(cx + y, cy - x, 1, 1, color, blend, clip);
            self.push_fill(cx + x, cy - y, 1, 1, color, blend, clip);
            y += 1;
            if err < 0 {
                err += 2 * y + 1;
            } else {
                x -= 1;
                err += 2 * (y - x) + 1;
            }
        }
    }

    /// Record a scanline filled circle as exact horizontal `Fill` spans (pixel-exact CPU parity).
    pub fn push_fill_circle(
        &mut self,
        cx: i32,
        cy: i32,
        r: i32,
        color: [u8; 4],
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        if r < 0 {
            return;
        }
        if r == 0 {
            self.push_fill(cx, cy, 1, 1, color, blend, clip);
            return;
        }
        let r2 = (r as i64) * (r as i64);
        for dy in -r..=r {
            let rem = r2 - (dy as i64) * (dy as i64);
            let dx = (rem as f64).sqrt().floor() as i32;
            self.push_fill(cx - dx, cy + dy, dx * 2 + 1, 1, color, blend, clip);
        }
    }

    /// Record visible culled tilemap tiles as batched `Sprite` quads (keeps `R8Uint` 1 B/px tilesets).
    #[allow(clippy::too_many_arguments)]
    pub fn push_tiles(
        &mut self,
        tm: &crate::game::tilemap::Tilemap,
        map: &[u32],
        cam_x: i32,
        cam_y: i32,
        surf_w: u32,
        surf_h: u32,
        alpha: f32,
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        let ts_cols = tm.tileset_cols();
        let count = tm.tile_count();
        if ts_cols == 0 || count == 0 || surf_w == 0 || surf_h == 0 || map.is_empty() {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let tw = tm.tile_w as i64;
        let th = tm.tile_h as i64;
        let sw = surf_w as i64;
        let sh = surf_h as i64;
        let cx = cam_x as i64;
        let cy = cam_y as i64;
        let c_start = cx.div_euclid(tw).max(0).min(tm.cols as i64) as u32;
        let c_end = cx
            .saturating_add(sw)
            .saturating_add(tw - 1)
            .div_euclid(tw)
            .max(0)
            .min(tm.cols as i64) as u32;
        let r_start = cy.div_euclid(th).max(0).min(tm.rows as i64) as u32;
        let r_end = cy
            .saturating_add(sh)
            .saturating_add(th - 1)
            .div_euclid(th)
            .max(0)
            .min(tm.rows as i64) as u32;
        if c_start >= c_end || r_start >= r_end {
            return;
        }
        let opts = SpriteOpts {
            alpha: a,
            ..SpriteOpts::default()
        };
        let key = Self::sprite_key(&tm.tileset);
        let map_cols = tm.cols as usize;
        for r in r_start..r_end {
            let row_off = (r as usize) * map_cols;
            let dst_y = (r as i64 * th - cy) as i32;
            for c in c_start..c_end {
                let idx = row_off + c as usize;
                let Some(&tile_id) = map.get(idx) else {
                    continue;
                };
                if tile_id == 0 || tile_id > count {
                    continue;
                }
                let zero = tile_id - 1;
                let src_x = (zero % ts_cols) * tm.tile_w;
                let src_y = (zero / ts_cols) * tm.tile_h;
                let dst_x = (c as i64 * tw - cx) as i32;
                self.push_sprite_with_key(
                    key,
                    tm.tileset.clone(),
                    Some((src_x, src_y, tm.tile_w, tm.tile_h)),
                    dst_x,
                    dst_y,
                    opts,
                    blend,
                    clip,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn push_glyph_mask(
        &mut self,
        key: u64,
        w: u32,
        h: u32,
        alpha: Arc<[u8]>,
        dst_x: i32,
        dst_y: i32,
        color: [u8; 4],
        scale: u32,
        threshold: bool,
        blend: BlendMode,
        clip: Option<ClipRect>,
    ) {
        if w == 0 || h == 0 || alpha.is_empty() {
            return;
        }
        self.cmds.push(DrawCmd::GlyphMask {
            key,
            w,
            h,
            alpha,
            dst_x,
            dst_y,
            color,
            scale: scale.clamp(1, 8),
            threshold,
            blend,
            clip,
        });
    }

    #[inline]
    pub fn push_palette_dither(
        &mut self,
        rect: Option<ClipRect>,
        lut: Arc<[u32]>,
        dither_table: [[i16; 8]; 8],
        no_dither: bool,
    ) {
        self.cmds.push(DrawCmd::PaletteDither {
            rect,
            lut,
            dither_table,
            no_dither,
        });
    }

    #[inline]
    pub fn mark_cpu_fallback(&mut self) {
        self.has_cpu_fallback = true;
    }

    /// Estimate GPU texture cache footprint for indexed vs RGBA sprites in this list.
    pub fn sprite_memory_stats(&self) -> GpuSpriteCacheStats {
        let mut seen = std::collections::HashSet::new();
        let mut stats = GpuSpriteCacheStats::default();
        for cmd in &self.cmds {
            if let DrawCmd::Sprite { key, sprite, .. } = cmd {
                if !seen.insert(*key) {
                    continue;
                }
                stats.entry_count += 1;
                match &sprite.data {
                    SpriteData::Indexed { indices, .. } => {
                        stats.indexed_count += 1;
                        stats.indexed_tex_bytes += indices.len();
                        // 256×1 Rgba8Unorm palette LUT texture on GPU = 1024 bytes.
                        stats.palette_tex_bytes += 256 * 4;
                    }
                    SpriteData::Rgba(px) => {
                        stats.rgba_count += 1;
                        stats.rgba_tex_bytes += px.len() * 4;
                    }
                }
            }
        }
        stats
    }
}

/// Memory accounting for the GPU sprite texture cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuSpriteCacheStats {
    pub entry_count: usize,
    pub indexed_count: usize,
    pub rgba_count: usize,
    /// Exact `R8Uint` 1 byte/pixel texel memory.
    pub indexed_tex_bytes: usize,
    /// Exact 256×1 `Rgba8Unorm` palette texture memory.
    pub palette_tex_bytes: usize,
    /// Exact `Rgba8Unorm` 4 bytes/pixel texel memory.
    pub rgba_tex_bytes: usize,
}

impl GpuSpriteCacheStats {
    pub fn total_bytes(&self) -> usize {
        self.indexed_tex_bytes + self.palette_tex_bytes + self.rgba_tex_bytes
    }
}

/// Pixel difference summary for CPU vs compositor equivalence verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelDiffStats {
    pub total_pixels: usize,
    pub mismatched: usize,
    pub max_channel_diff: u8,
}

pub fn pixel_diff_stats(a: &GameSurface, b: &GameSurface) -> PixelDiffStats {
    assert_eq!(a.w, b.w, "surface width mismatch");
    assert_eq!(a.h, b.h, "surface height mismatch");
    let mut stats = PixelDiffStats {
        total_pixels: a.fb.len(),
        mismatched: 0,
        max_channel_diff: 0,
    };
    for (&pa, &pb) in a.fb.iter().zip(b.fb.iter()) {
        if pa != pb {
            stats.mismatched += 1;
            for shift in [16, 8, 0] {
                let ca = ((pa >> shift) & 0xFF) as i16;
                let cb = ((pb >> shift) & 0xFF) as i16;
                let d = (ca - cb).unsigned_abs() as u8;
                if d > stats.max_channel_diff {
                    stats.max_channel_diff = d;
                }
            }
        }
    }
    stats
}

/// Replay a `DrawList` onto a CPU `GameSurface` (reference & headless fallback).
pub fn eval_draw_list_cpu(surf: &mut GameSurface, list: &DrawList) {
    let saved_blend = surf.blend;
    let saved_clip = surf.clip;
    for cmd in &list.cmds {
        match cmd {
            DrawCmd::Clear { color, clip } => {
                surf.clip = *clip;
                surf.clear(*color);
            }
            DrawCmd::Fill {
                x,
                y,
                w,
                h,
                color,
                blend,
                clip,
            } => {
                surf.blend = *blend;
                surf.clip = *clip;
                surf.fill(*x, *y, *w, *h, *color);
            }
            DrawCmd::Line {
                x1,
                y1,
                x2,
                y2,
                color,
                blend,
                clip,
            } => {
                surf.blend = *blend;
                surf.clip = *clip;
                surf.line(*x1, *y1, *x2, *y2, *color);
            }
            DrawCmd::Sprite {
                sprite,
                src,
                dst_x,
                dst_y,
                opts,
                blend,
                clip,
                ..
            } => {
                surf.blend = *blend;
                surf.clip = *clip;
                if let Some((sx, sy, sw, sh)) = *src {
                    sprite::blit_region(surf, sprite, sx, sy, sw, sh, *dst_x, *dst_y, *opts);
                } else {
                    sprite::blit(surf, sprite, *dst_x, *dst_y, *opts);
                }
            }
            DrawCmd::GlyphMask {
                w,
                h,
                alpha,
                dst_x,
                dst_y,
                color,
                scale,
                threshold,
                blend,
                clip,
                ..
            } => {
                surf.blend = *blend;
                surf.clip = *clip;
                let s = (*scale).clamp(1, 8) as i32;
                for row in 0..*h as usize {
                    let row_off = row * (*w as usize);
                    for col in 0..*w as usize {
                        let cov = alpha[row_off + col];
                        if *threshold {
                            if cov < 128 {
                                continue;
                            }
                            let px = dst_x + (col as i32) * s;
                            let py = dst_y + (row as i32) * s;
                            if s == 1 {
                                surf.pixel(px, py, *color);
                            } else {
                                surf.fill(px, py, s, s, *color);
                            }
                        } else if cov > 0 {
                            let a = ((cov as u32 * color[3] as u32 + 127) / 255) as u8;
                            if a == 0 {
                                continue;
                            }
                            let px = dst_x + (col as i32) * s;
                            let py = dst_y + (row as i32) * s;
                            let c = [color[0], color[1], color[2], a];
                            if s == 1 {
                                surf.pixel(px, py, c);
                            } else {
                                surf.fill(px, py, s, s, c);
                            }
                        }
                    }
                }
            }
            DrawCmd::PaletteDither {
                rect,
                lut,
                dither_table,
                no_dither,
            } => {
                let (x0, y0, x1, y1) = match rect {
                    None => (0usize, 0usize, surf.w as usize, surf.h as usize),
                    Some(c) => {
                        let sw = surf.w as i32;
                        let sh = surf.h as i32;
                        let x0 = c.x.max(0).min(sw) as usize;
                        let y0 = c.y.max(0).min(sh) as usize;
                        let x1 = c.x.saturating_add(c.w as i32).max(x0 as i32).min(sw) as usize;
                        let y1 = c.y.saturating_add(c.h as i32).max(y0 as i32).min(sh) as usize;
                        (x0, y0, x1, y1)
                    }
                };
                if x0 < x1 && y0 < y1 && lut.len() >= crate::game::palette::LUT_SIZE {
                    let stride = surf.w as usize;
                    for y in y0..y1 {
                        let drow = &dither_table[y & 7];
                        let row_off = y * stride;
                        for x in x0..x1 {
                            let p = &mut surf.fb[row_off + x];
                            let px = *p;
                            if *no_dither {
                                let r = ((px >> 19) & 0x1F) as usize;
                                let g = ((px >> 11) & 0x1F) as usize;
                                let b = ((px >> 3) & 0x1F) as usize;
                                *p = lut[(r << 10) | (g << 5) | b];
                            } else {
                                let d = drow[x & 7] as i32;
                                let r = ((((px >> 16) & 0xFF) as i32 + d).clamp(0, 255) as usize) >> 3;
                                let g = ((((px >> 8) & 0xFF) as i32 + d).clamp(0, 255) as usize) >> 3;
                                let b = (((px & 0xFF) as i32 + d).clamp(0, 255) as usize) >> 3;
                                *p = lut[(r << 10) | (g << 5) | b];
                            }
                        }
                    }
                }
            }
        }
    }
    surf.blend = saved_blend;
    surf.clip = saved_clip;
}

// ============================================================================
// GPU Implementation (`#[cfg(feature = "gpu")]`)
// ============================================================================

#[cfg(feature = "gpu")]
mod gpu_impl {
    use super::*;
    use std::collections::{HashMap, VecDeque};

    pub const DEFAULT_GPU_SPRITE_CACHE_CAP: usize = 256;
    const INITIAL_INSTANCE_CAP: usize = 1024;

    const COMPOSITOR_WGSL: &str = r#"
struct VsIn {
    @builtin(vertex_index) vid: u32,
    // NDC destination rectangle (x0, y0, x1, y1)
    @location(0) dst_rect: vec4<f32>,
    // Source pixel rectangle (sx, sy, sw, sh) in texture texels
    @location(1) src_rect: vec4<f32>,
    // RGBA color for solid fills/lines (0..1) or tint RGB + alpha for sprites
    @location(2) color_tint: vec4<f32>,
    // x = mode (0 = solid, 1 = rgba sprite, 2 = indexed R8Uint sprite)
    // y = gain (>= 0)
    // z = flip_x (0 or 1)
    // w = flip_y (0 or 1)
    @location(3) params: vec4<f32>,
};

@group(0) @binding(0) var rgba_tex: texture_2d<f32>;
@group(0) @binding(1) var idx_tex: texture_2d<u32>;
@group(0) @binding(2) var pal_tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) src_rect: vec4<f32>,
    @location(2) color_tint: vec4<f32>,
    @location(3) params: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let c = corners[in.vid];
    let x = mix(in.dst_rect.x, in.dst_rect.z, c.x);
    let y = mix(in.dst_rect.y, in.dst_rect.w, c.y);
    var out: VsOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = c;
    out.src_rect = in.src_rect;
    out.color_tint = in.color_tint;
    out.params = in.params;
    return out;
}

fn fetch_sprite_px(mode: u32, x: i32, y: i32) -> vec4<f32> {
    if (mode == 2u || mode == 5u) {
        let idx = i32(textureLoad(idx_tex, vec2<i32>(x, y), 0).r);
        return textureLoad(pal_tex, vec2<i32>(idx, 0), 0);
    }
    return textureLoad(rgba_tex, vec2<i32>(x, y), 0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let mode = u32(in.params.x + 0.5);
    if (mode == 0u) {
        return in.color_tint;
    }
    var fu = in.uv.x;
    var fv = in.uv.y;
    if (in.params.z > 0.5) { fu = 1.0 - fu; }
    if (in.params.w > 0.5) { fv = 1.0 - fv; }
    let tx = i32(in.src_rect.x + floor(fu * in.src_rect.z));
    let ty = i32(in.src_rect.y + floor(fv * in.src_rect.w));
    var px: vec4<f32>;
    if (mode == 4u || mode == 5u) {
        // Bilinear sampling for fractional scale (matches sprite::sample_bilinear_region).
        // For indexed sprites (mode == 5u), look up all 4 neighbors in pal_tex first and
        // interpolate their RGBA colors — NEVER interpolate palette indices.
        let sx = in.src_rect.x;
        let sy = in.src_rect.y;
        let sw = in.src_rect.z;
        let sh = in.src_rect.w;
        let max_x = i32(sx + sw) - 1;
        let max_y = i32(sy + sh) - 1;
        let fx = clamp(fu * max(sw - 1.0, 0.0) + sx, sx, f32(max_x));
        let fy = clamp(fv * max(sh - 1.0, 0.0) + sy, sy, f32(max_y));
        let x0 = clamp(i32(floor(fx)), i32(sx), max_x);
        let y0 = clamp(i32(floor(fy)), i32(sy), max_y);
        let x1 = min(x0 + 1, max_x);
        let y1 = min(y0 + 1, max_y);
        let bx = clamp(fx - f32(x0), 0.0, 1.0);
        let by = clamp(fy - f32(y0), 0.0, 1.0);
        let p00 = fetch_sprite_px(mode, x0, y0);
        let p10 = fetch_sprite_px(mode, x1, y0);
        let p01 = fetch_sprite_px(mode, x0, y1);
        let p11 = fetch_sprite_px(mode, x1, y1);
        let top = mix(p00, p10, bx);
        let bot = mix(p01, p11, bx);
        px = mix(top, bot, by);
    } else if (mode == 2u) {
        let idx = i32(textureLoad(idx_tex, vec2<i32>(tx, ty), 0).r);
        px = textureLoad(pal_tex, vec2<i32>(idx, 0), 0);
    } else if (mode == 3u) {
        let cov_u = textureLoad(idx_tex, vec2<i32>(tx, ty), 0).r;
        let cov = f32(cov_u) / 255.0;
        let threshold = in.params.y > 0.5;
        if (threshold) {
            if (cov_u < 128u) {
                discard;
            }
            return in.color_tint;
        }
        let a = clamp(cov * in.color_tint.a, 0.0, 1.0);
        if (a <= 0.0) {
            discard;
        }
        return vec4<f32>(in.color_tint.rgb, a);
    } else {
        px = textureLoad(rgba_tex, vec2<i32>(tx, ty), 0);
    }
    let gain = in.params.y;
    let rgb = clamp(px.rgb * in.color_tint.rgb * gain, vec3<f32>(0.0), vec3<f32>(1.0));
    let a = clamp(px.a * in.color_tint.a, 0.0, 1.0);
    return vec4<f32>(rgb, a);
}
"#;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DrawInstance {
        dst_rect: [f32; 4],
        src_rect: [f32; 4],
        color_tint: [f32; 4],
        params: [f32; 4],
    }

    impl DrawInstance {
        const SIZE: usize = 64;

        fn write_le_bytes(&self, out: &mut Vec<u8>) {
            for arr in [self.dst_rect, self.src_rect, self.color_tint, self.params] {
                for v in arr {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
    }

    struct CachedGpuSprite {
        is_indexed: bool,
        w: u32,
        h: u32,
        tex_bytes: usize,
        pal_bytes: usize,
        _main_tex: wgpu::Texture,
        _pal_tex: Option<wgpu::Texture>,
        bind_group: wgpu::BindGroup,
    }

    /// LRU cache holding sprites in native format (`R8Uint` 1B/px for indexed,
    /// `Rgba8Unorm` 4B/px for RGBA).
    pub struct GpuSpriteCache {
        cap: usize,
        entries: HashMap<u64, CachedGpuSprite>,
        order: VecDeque<u64>,
        pub indexed_tex_bytes: usize,
        pub palette_tex_bytes: usize,
        pub rgba_tex_bytes: usize,
    }

    impl GpuSpriteCache {
        pub fn new(cap: usize) -> Self {
            Self {
                cap: cap.max(1),
                entries: HashMap::new(),
                order: VecDeque::new(),
                indexed_tex_bytes: 0,
                palette_tex_bytes: 0,
                rgba_tex_bytes: 0,
            }
        }

        pub fn stats(&self) -> GpuSpriteCacheStats {
            let mut indexed_count = 0usize;
            let mut rgba_count = 0usize;
            for e in self.entries.values() {
                if e.is_indexed {
                    indexed_count += 1;
                } else {
                    rgba_count += 1;
                }
            }
            GpuSpriteCacheStats {
                entry_count: self.entries.len(),
                indexed_count,
                rgba_count,
                indexed_tex_bytes: self.indexed_tex_bytes,
                palette_tex_bytes: self.palette_tex_bytes,
                rgba_tex_bytes: self.rgba_tex_bytes,
            }
        }

        fn touch(&mut self, key: u64) {
            if let Some(pos) = self.order.iter().position(|&k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
        }

        fn evict_if_full(&mut self) {
            while self.entries.len() >= self.cap {
                let Some(old_key) = self.order.pop_front() else {
                    break;
                };
                if let Some(old) = self.entries.remove(&old_key) {
                    if old.is_indexed {
                        self.indexed_tex_bytes = self.indexed_tex_bytes.saturating_sub(old.tex_bytes);
                        self.palette_tex_bytes = self.palette_tex_bytes.saturating_sub(old.pal_bytes);
                    } else {
                        self.rgba_tex_bytes = self.rgba_tex_bytes.saturating_sub(old.tex_bytes);
                    }
                }
            }
        }
    }

    struct BatchRange {
        mode: BlendMode,
        scissor: (u32, u32, u32, u32),
        sprite_key: Option<u64>,
        start: u32,
        count: u32,
    }

    pub struct GpuCompositor {
        tex_bgl: wgpu::BindGroupLayout,
        pipelines: [wgpu::RenderPipeline; 4], // Alpha, Add, Mul, None
        inst_buf: wgpu::Buffer,
        inst_cap: usize,
        inst_bytes: Vec<u8>,
        dummy_rgba_view: wgpu::TextureView,
        dummy_idx_view: wgpu::TextureView,
        dummy_pal_view: wgpu::TextureView,
        solid_bg: wgpu::BindGroup,
        cache: GpuSpriteCache,
    }

    fn blend_idx(mode: BlendMode) -> usize {
        match mode {
            BlendMode::Alpha => 0,
            BlendMode::Add => 1,
            BlendMode::Mul => 2,
            BlendMode::None => 3,
        }
    }

    fn wgpu_blend_state(mode: BlendMode) -> Option<wgpu::BlendState> {
        match mode {
            BlendMode::None => None,
            BlendMode::Alpha => Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::SrcAlpha,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent::REPLACE,
            }),
            BlendMode::Add => Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::SrcAlpha,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent::REPLACE,
            }),
            BlendMode::Mul => Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Dst,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent::REPLACE,
            }),
        }
    }

    impl GpuCompositor {
        pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("pyro-gpu-compositor-wgsl"),
                source: wgpu::ShaderSource::Wgsl(COMPOSITOR_WGSL.into()),
            });
            let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("pyro-comp-t-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Uint,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                ],
            });
            let pl_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("pyro-comp-pl-layout"),
                bind_group_layouts: &[&tex_bgl],
                push_constant_ranges: &[],
            });
            let inst_attrs = [
                wgpu::VertexAttribute { offset: 0, shader_location: 0, format: wgpu::VertexFormat::Float32x4 },
                wgpu::VertexAttribute { offset: 16, shader_location: 1, format: wgpu::VertexFormat::Float32x4 },
                wgpu::VertexAttribute { offset: 32, shader_location: 2, format: wgpu::VertexFormat::Float32x4 },
                wgpu::VertexAttribute { offset: 48, shader_location: 3, format: wgpu::VertexFormat::Float32x4 },
            ];
            let inst_layout = wgpu::VertexBufferLayout {
                array_stride: DrawInstance::SIZE as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &inst_attrs,
            };
            let make_pipe = |mode: BlendMode| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("pyro-comp-pipe"),
                    layout: Some(&pl_layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs_main"),
                        buffers: &[inst_layout.clone()],
                        compilation_options: Default::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs_main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend: wgpu_blend_state(mode),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: Default::default(),
                    }),
                    primitive: wgpu::PrimitiveState::default(),
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview: None,
                    cache: None,
                })
            };
            let pipelines = [
                make_pipe(BlendMode::Alpha),
                make_pipe(BlendMode::Add),
                make_pipe(BlendMode::Mul),
                make_pipe(BlendMode::None),
            ];
            let inst_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pyro-comp-inst-buf"),
                size: (INITIAL_INSTANCE_CAP * DrawInstance::SIZE) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let dummy_rgba = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pyro-comp-dummy-rgba"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let dummy_idx = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pyro-comp-dummy-idx"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Uint,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let dummy_pal = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pyro-comp-dummy-pal"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &dummy_rgba, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &[255u8, 255, 255, 255],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &dummy_idx, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &[0u8],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(1), rows_per_image: Some(1) },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &dummy_pal, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &[0u8, 0, 0, 0],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            let dummy_rgba_view = dummy_rgba.create_view(&wgpu::TextureViewDescriptor::default());
            let dummy_idx_view = dummy_idx.create_view(&wgpu::TextureViewDescriptor::default());
            let dummy_pal_view = dummy_pal.create_view(&wgpu::TextureViewDescriptor::default());
            let solid_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pyro-comp-solid-bg"),
                layout: &tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&dummy_rgba_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&dummy_idx_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&dummy_pal_view) },
                ],
            });
            Self {
                tex_bgl,
                pipelines,
                inst_buf,
                inst_cap: INITIAL_INSTANCE_CAP,
                inst_bytes: Vec::with_capacity(INITIAL_INSTANCE_CAP * DrawInstance::SIZE),
                dummy_rgba_view,
                dummy_idx_view,
                dummy_pal_view,
                solid_bg,
                cache: GpuSpriteCache::new(DEFAULT_GPU_SPRITE_CACHE_CAP),
            }
        }

        #[allow(dead_code)]
        pub fn cache_stats(&self) -> GpuSpriteCacheStats {
            self.cache.stats()
        }

        fn ensure_sprite(
            &mut self,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            key: u64,
            spr: &Sprite,
        ) {
            if self.cache.entries.contains_key(&key) {
                self.cache.touch(key);
                return;
            }
            self.cache.evict_if_full();
            let entry = match &spr.data {
                SpriteData::Indexed { indices, palette } => {
                    // Exact 1 byte/pixel R8Uint upload (no RGBA inflation).
                    let tex = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("pyro-comp-idx-sprite"),
                        size: wgpu::Extent3d { width: spr.w.max(1), height: spr.h.max(1), depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::R8Uint,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                        indices,
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(spr.w.max(1)), rows_per_image: Some(spr.h.max(1)) },
                        wgpu::Extent3d { width: spr.w.max(1), height: spr.h.max(1), depth_or_array_layers: 1 },
                    );
                    let mut pal_rgba = [0u8; 256 * 4];
                    for (i, &argb) in palette.iter().take(256).enumerate() {
                        pal_rgba[i * 4] = ((argb >> 16) & 0xFF) as u8;
                        pal_rgba[i * 4 + 1] = ((argb >> 8) & 0xFF) as u8;
                        pal_rgba[i * 4 + 2] = (argb & 0xFF) as u8;
                        pal_rgba[i * 4 + 3] = ((argb >> 24) & 0xFF) as u8;
                    }
                    let pal_tex = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("pyro-comp-pal-lut"),
                        size: wgpu::Extent3d { width: 256, height: 1, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo { texture: &pal_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                        &pal_rgba,
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256 * 4), rows_per_image: Some(1) },
                        wgpu::Extent3d { width: 256, height: 1, depth_or_array_layers: 1 },
                    );
                    let idx_view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                    let pal_view = pal_tex.create_view(&wgpu::TextureViewDescriptor::default());
                    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("pyro-comp-idx-bg"),
                        layout: &self.tex_bgl,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.dummy_rgba_view) },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&idx_view) },
                            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&pal_view) },
                        ],
                    });
                    self.cache.indexed_tex_bytes += indices.len();
                    self.cache.palette_tex_bytes += pal_rgba.len();
                    CachedGpuSprite {
                        is_indexed: true,
                        w: spr.w,
                        h: spr.h,
                        tex_bytes: indices.len(),
                        pal_bytes: pal_rgba.len(),
                        _main_tex: tex,
                        _pal_tex: Some(pal_tex),
                        bind_group: bg,
                    }
                }
                SpriteData::Rgba(pixels) => {
                    let mut rgba = Vec::with_capacity(pixels.len() * 4);
                    for &argb in pixels {
                        rgba.push(((argb >> 16) & 0xFF) as u8);
                        rgba.push(((argb >> 8) & 0xFF) as u8);
                        rgba.push((argb & 0xFF) as u8);
                        rgba.push(((argb >> 24) & 0xFF) as u8);
                    }
                    let tex = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("pyro-comp-rgba-sprite"),
                        size: wgpu::Extent3d { width: spr.w.max(1), height: spr.h.max(1), depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                        &rgba,
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(spr.w.max(1) * 4), rows_per_image: Some(spr.h.max(1)) },
                        wgpu::Extent3d { width: spr.w.max(1), height: spr.h.max(1), depth_or_array_layers: 1 },
                    );
                    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("pyro-comp-rgba-bg"),
                        layout: &self.tex_bgl,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.dummy_idx_view) },
                            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.dummy_pal_view) },
                        ],
                    });
                    self.cache.rgba_tex_bytes += rgba.len();
                    CachedGpuSprite {
                        is_indexed: false,
                        w: spr.w,
                        h: spr.h,
                        tex_bytes: rgba.len(),
                        pal_bytes: 0,
                        _main_tex: tex,
                        _pal_tex: None,
                        bind_group: bg,
                    }
                }
            };
            self.cache.entries.insert(key, entry);
            self.cache.order.push_back(key);
        }

        fn ensure_glyph_mask(
            &mut self,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            key: u64,
            w: u32,
            h: u32,
            alpha: &[u8],
        ) {
            if self.cache.entries.contains_key(&key) {
                self.cache.touch(key);
                return;
            }
            self.cache.evict_if_full();
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pyro-comp-glyph-r8"),
                size: wgpu::Extent3d {
                    width: w.max(1),
                    height: h.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Uint,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                alpha,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w.max(1)),
                    rows_per_image: Some(h.max(1)),
                },
                wgpu::Extent3d {
                    width: w.max(1),
                    height: h.max(1),
                    depth_or_array_layers: 1,
                },
            );
            let idx_view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pyro-comp-glyph-bg"),
                layout: &self.tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.dummy_rgba_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&idx_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&self.dummy_pal_view),
                    },
                ],
            });
            self.cache.indexed_tex_bytes += alpha.len();
            self.cache.entries.insert(
                key,
                CachedGpuSprite {
                    is_indexed: true,
                    w,
                    h,
                    tex_bytes: alpha.len(),
                    pal_bytes: 0,
                    _main_tex: tex,
                    _pal_tex: None,
                    bind_group: bg,
                },
            );
            self.cache.order.push_back(key);
        }

        fn to_ndc(x: i32, y: i32, w: i32, h: i32, lw: u32, lh: u32) -> [f32; 4] {
            let lwf = lw.max(1) as f32;
            let lhf = lh.max(1) as f32;
            [
                (x as f32 / lwf) * 2.0 - 1.0,
                1.0 - (y as f32 / lhf) * 2.0,
                ((x + w) as f32 / lwf) * 2.0 - 1.0,
                1.0 - ((y + h) as f32 / lhf) * 2.0,
            ]
        }

        fn scissor_for_clip(clip: Option<ClipRect>, lw: u32, lh: u32) -> Option<(u32, u32, u32, u32)> {
            let Some(c) = clip else {
                return Some((0, 0, lw, lh));
            };
            let x0 = c.x.max(0).min(lw as i32) as u32;
            let y0 = c.y.max(0).min(lh as i32) as u32;
            let x1 = c.x.saturating_add(c.w as i32).max(x0 as i32).min(lw as i32) as u32;
            let y1 = c.y.saturating_add(c.h as i32).max(y0 as i32).min(lh as i32) as u32;
            if x1 <= x0 || y1 <= y0 {
                None
            } else {
                Some((x0, y0, x1 - x0, y1 - y0))
            }
        }

        /// Execute a `DrawList` in a single batched render pass and single `queue.submit`.
        pub fn execute(
            &mut self,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            target_view: &wgpu::TextureView,
            list: &DrawList,
            lw: u32,
            lh: u32,
            sprite_filter: crate::game::SpriteFilterMode,
        ) {
            if list.cmds.is_empty() {
                return;
            }
            // Upload any missing sprites and glyph masks first so bind groups live for the whole pass.
            for cmd in &list.cmds {
                match cmd {
                    DrawCmd::Sprite { key, sprite, .. } => {
                        self.ensure_sprite(device, queue, *key, sprite);
                    }
                    DrawCmd::GlyphMask { key, w, h, alpha, .. } => {
                        self.ensure_glyph_mask(device, queue, *key, *w, *h, alpha);
                    }
                    _ => {}
                }
            }

            self.inst_bytes.clear();
            let mut batches: Vec<BatchRange> = Vec::new();
            let mut total_instances = 0u32;

            for cmd in &list.cmds {
                let (inst, mode, clip, sprite_key) = match cmd {
                    DrawCmd::Clear { color, clip } => (
                        DrawInstance {
                            dst_rect: [-1.0, 1.0, 1.0, -1.0],
                            src_rect: [0.0, 0.0, 1.0, 1.0],
                            color_tint: [
                                color[0] as f32 / 255.0,
                                color[1] as f32 / 255.0,
                                color[2] as f32 / 255.0,
                                1.0,
                            ],
                            params: [0.0, 1.0, 0.0, 0.0],
                        },
                        BlendMode::None,
                        *clip,
                        None,
                    ),
                    DrawCmd::Fill { x, y, w, h, color, blend, clip } => (
                        DrawInstance {
                            dst_rect: Self::to_ndc(*x, *y, *w, *h, lw, lh),
                            src_rect: [0.0, 0.0, 1.0, 1.0],
                            color_tint: [
                                color[0] as f32 / 255.0,
                                color[1] as f32 / 255.0,
                                color[2] as f32 / 255.0,
                                color[3] as f32 / 255.0,
                            ],
                            params: [0.0, 1.0, 0.0, 0.0],
                        },
                        *blend,
                        *clip,
                        None,
                    ),
                    DrawCmd::Line { x1, y1, x2, y2, color, blend, clip } => {
                        let min_x = (*x1).min(*x2);
                        let min_y = (*y1).min(*y2);
                        let dx = (x2 - x1).abs().max(1);
                        let dy = (y2 - y1).abs().max(1);
                        (
                            DrawInstance {
                                dst_rect: Self::to_ndc(min_x, min_y, dx, dy, lw, lh),
                                src_rect: [0.0, 0.0, 1.0, 1.0],
                                color_tint: [
                                    color[0] as f32 / 255.0,
                                    color[1] as f32 / 255.0,
                                    color[2] as f32 / 255.0,
                                    color[3] as f32 / 255.0,
                                ],
                                params: [0.0, 1.0, 0.0, 0.0],
                            },
                            *blend,
                            *clip,
                            None,
                        )
                    }
                    DrawCmd::Sprite { key, src, dst_x, dst_y, opts, blend, clip, .. } => {
                        let Some(entry) = self.cache.entries.get(key) else {
                            continue;
                        };
                        let (sx, sy, sw, sh) = src.unwrap_or((0, 0, entry.w, entry.h));
                        let dw = ((sw as f32) * opts.sx.max(0.0)).round().max(1.0) as i32;
                        let dh = ((sh as f32) * opts.sy.max(0.0)).round().max(1.0) as i32;
                        let is_int = |s: f32| s.is_finite() && s >= 1.0 && (s - s.round()).abs() < 1e-4;
                        let use_nearest = sprite_filter == crate::game::SpriteFilterMode::Crisp
                            || (is_int(opts.sx) && is_int(opts.sy));
                        let shader_mode = match (entry.is_indexed, use_nearest) {
                            (true, true) => 2.0,
                            (false, true) => 1.0,
                            (true, false) => 5.0,
                            (false, false) => 4.0,
                        };
                        (
                            DrawInstance {
                                dst_rect: Self::to_ndc(*dst_x, *dst_y, dw, dh, lw, lh),
                                src_rect: [sx as f32, sy as f32, sw as f32, sh as f32],
                                color_tint: [opts.tint[0], opts.tint[1], opts.tint[2], opts.alpha],
                                params: [
                                    shader_mode,
                                    opts.gain,
                                    if opts.flip_x { 1.0 } else { 0.0 },
                                    if opts.flip_y { 1.0 } else { 0.0 },
                                ],
                            },
                            *blend,
                            *clip,
                            Some(*key),
                        )
                    }
                    DrawCmd::GlyphMask {
                        key,
                        w,
                        h,
                        dst_x,
                        dst_y,
                        color,
                        scale,
                        threshold,
                        blend,
                        clip,
                        ..
                    } => {
                        let s = (*scale).clamp(1, 8) as i32;
                        (
                            DrawInstance {
                                dst_rect: Self::to_ndc(*dst_x, *dst_y, (*w as i32) * s, (*h as i32) * s, lw, lh),
                                src_rect: [0.0, 0.0, *w as f32, *h as f32],
                                color_tint: [
                                    color[0] as f32 / 255.0,
                                    color[1] as f32 / 255.0,
                                    color[2] as f32 / 255.0,
                                    color[3] as f32 / 255.0,
                                ],
                                params: [
                                    3.0,
                                    if *threshold { 1.0 } else { 0.0 },
                                    0.0,
                                    0.0,
                                ],
                            },
                            *blend,
                            *clip,
                            Some(*key),
                        )
                    }
                    DrawCmd::PaletteDither { .. } => {
                        // Handled by the dedicated post-process pass (or CPU fallback when present).
                        continue;
                    }
                };
                let Some(scissor) = Self::scissor_for_clip(clip, lw, lh) else {
                    continue;
                };
                inst.write_le_bytes(&mut self.inst_bytes);
                if let Some(last) = batches.last_mut() {
                    if last.mode == mode && last.scissor == scissor && last.sprite_key == sprite_key {
                        last.count += 1;
                        total_instances += 1;
                        continue;
                    }
                }
                batches.push(BatchRange {
                    mode,
                    scissor,
                    sprite_key,
                    start: total_instances,
                    count: 1,
                });
                total_instances += 1;
            }

            if total_instances == 0 {
                return;
            }
            if (total_instances as usize) > self.inst_cap {
                self.inst_cap = (total_instances as usize).next_power_of_two();
                self.inst_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("pyro-comp-inst-buf"),
                    size: (self.inst_cap * DrawInstance::SIZE) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            queue.write_buffer(&self.inst_buf, 0, &self.inst_bytes);

            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pyro-comp-enc"),
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pyro-comp-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    occlusion_query_set: None,
                    timestamp_writes: None,
                });
                pass.set_vertex_buffer(0, self.inst_buf.slice(..));
                for batch in &batches {
                    pass.set_pipeline(&self.pipelines[blend_idx(batch.mode)]);
                    pass.set_scissor_rect(
                        batch.scissor.0,
                        batch.scissor.1,
                        batch.scissor.2,
                        batch.scissor.3,
                    );
                    if let Some(k) = batch.sprite_key {
                        pass.set_bind_group(0, &self.cache.entries[&k].bind_group, &[]);
                    } else {
                        pass.set_bind_group(0, &self.solid_bg, &[]);
                    }
                    pass.draw(0..6, batch.start..(batch.start + batch.count));
                }
            }
            queue.submit(Some(encoder.finish()));
        }
    }
}

#[cfg(feature = "gpu")]
pub use gpu_impl::GpuCompositor;

#[cfg(test)]
mod tests {
    use super::*;

    fn make_indexed_sprite(w: u32, h: u32) -> Arc<Sprite> {
        let mut indices = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                indices.push(((x + y) % 4) as u8);
            }
        }
        let palette = vec![
            0x00000000, // 0: transparent
            0xFFFF0000, // 1: red
            0xFF00FF00, // 2: green
            0xFF0000FF, // 3: blue
        ];
        Arc::new(Sprite {
            w,
            h,
            data: SpriteData::Indexed { indices, palette },
        })
    }

    #[test]
    fn test_compositor_mode_defaults_to_cpu() {
        assert_eq!(CompositorMode::default(), CompositorMode::Cpu);
        assert_eq!(resolve_compositor_mode(None).unwrap(), CompositorMode::Cpu);
        assert_eq!(resolve_compositor_mode(Some("cpu")).unwrap(), CompositorMode::Cpu);
        assert_eq!(resolve_compositor_mode(Some("auto")).unwrap(), CompositorMode::Auto);
        assert_eq!(resolve_compositor_mode(Some("gpu")).unwrap(), CompositorMode::Gpu);
        assert_eq!(CompositorMode::Auto.resolve_active(true), CompositorMode::Gpu);
        assert_eq!(CompositorMode::Auto.resolve_active(false), CompositorMode::Cpu);
        assert_eq!(CompositorMode::Cpu.resolve_active(true), CompositorMode::Cpu);
        assert_eq!(CompositorMode::Gpu.resolve_active(false), CompositorMode::Cpu);
        assert!(resolve_compositor_mode(Some("vulkan")).is_err());
    }

    #[test]
    fn test_indexed_sprite_gpu_cache_stays_1byte_per_pixel() {
        let spr = make_indexed_sprite(64, 64);
        let mut list = DrawList::default();
        list.push_sprite(spr.clone(), None, 0, 0, SpriteOpts::default(), BlendMode::Alpha, None);
        list.push_sprite(spr, None, 10, 10, SpriteOpts::default(), BlendMode::Alpha, None);
        let stats = list.sprite_memory_stats();
        assert_eq!(stats.entry_count, 1);
        assert_eq!(stats.indexed_count, 1);
        assert_eq!(stats.rgba_count, 0);
        // 64x64 indexed = 4096 bytes (1 B/px), NOT 16384 bytes!
        assert_eq!(stats.indexed_tex_bytes, 64 * 64);
        assert_eq!(stats.palette_tex_bytes, 256 * 4);
    }

    #[test]
    fn test_draw_list_cpu_parity_all_core_ops() {
        let spr = make_indexed_sprite(8, 8);
        let mut ref_surf = GameSurface::new(64, 64);
        let mut list = DrawList::default();

        // Clear
        ref_surf.clear([12, 24, 36, 255]);
        list.push_clear([12, 24, 36, 255], None);

        // Fill + BlendMode::Add
        ref_surf.blend = BlendMode::Add;
        ref_surf.fill(4, 4, 20, 16, [40, 80, 120, 200]);
        list.push_fill(4, 4, 20, 16, [40, 80, 120, 200], BlendMode::Add, None);

        // Rect + ClipRect
        let clip = Some(ClipRect { x: 8, y: 8, w: 32, h: 32 });
        ref_surf.blend = BlendMode::Alpha;
        ref_surf.clip = clip;
        ref_surf.rect(2, 2, 40, 40, [255, 220, 80, 180]);
        list.push_rect(2, 2, 40, 40, [255, 220, 80, 180], BlendMode::Alpha, clip);

        // Line
        ref_surf.clip = None;
        ref_surf.line(0, 0, 63, 63, [255, 255, 255, 255]);
        list.push_line(0, 0, 63, 63, [255, 255, 255, 255], BlendMode::Alpha, None);

        // Indexed sprite with flip, alpha, gain, tint, and src_rect
        let opts = SpriteOpts {
            flip_x: true,
            flip_y: false,
            alpha: 0.75,
            sx: 2.0,
            sy: 2.0,
            gain: 1.2,
            tint: [0.9, 0.8, 1.0],
        };
        ref_surf.blend = BlendMode::Alpha;
        sprite::blit_region(&mut ref_surf, &spr, 1, 1, 6, 6, 12, 14, opts);
        list.push_sprite(spr, Some((1, 1, 6, 6)), 12, 14, opts, BlendMode::Alpha, None);

        let mut list_surf = GameSurface::new(64, 64);
        eval_draw_list_cpu(&mut list_surf, &list);

        let diff = pixel_diff_stats(&ref_surf, &list_surf);
        assert_eq!(diff.mismatched, 0, "expected pixel-exact parity, got {diff:?}");
        assert_eq!(diff.max_channel_diff, 0);
    }

    #[test]
    fn test_draw_list_cpu_parity_v0938_all_rest_ops() {
        let tileset = make_indexed_sprite(16, 16);
        let tm = crate::game::tilemap::Tilemap::new(tileset, 8, 8, 4, 4).unwrap();
        let map = vec![
            1, 2, 3, 4,
            2, 0, 4, 1,
            3, 4, 1, 2,
            4, 1, 2, 3,
        ];
        let mut ref_surf = GameSurface::new(64, 64);
        let mut list = DrawList::default();

        // Clear
        ref_surf.clear([18, 22, 30, 255]);
        list.push_clear([18, 22, 30, 255], None);

        // Tilemap (indexed tileset stays 1 B/px)
        ref_surf.blend = BlendMode::Alpha;
        tm.draw_tiles_with_alpha(&mut ref_surf, &map, 2, 2, 0.9);
        list.push_tiles(&tm, &map, 2, 2, 64, 64, 0.9, BlendMode::Alpha, None);

        // Circle & FillCircle
        ref_surf.circle(32, 32, 12, [255, 255, 0, 220]);
        list.push_circle(32, 32, 12, [255, 255, 0, 220], BlendMode::Alpha, None);
        ref_surf.fill_circle(16, 48, 8, [40, 200, 255, 180]);
        list.push_fill_circle(16, 48, 8, [40, 200, 255, 180], BlendMode::Alpha, None);

        // Text (mixed ASCII + Hangul -> GlyphMask R8Uint)
        crate::game::draw_text_mixed(
            &mut ref_surf,
            "A",
            4,
            4,
            [255, 255, 255, 255],
            crate::game::font::TextOpts { scale: 2 },
        );
        let mut tmp_surf = GameSurface::new(64, 64);
        tmp_surf.draw_list = list;
        crate::game::record_text_mixed_gpu(
            &mut tmp_surf,
            "A",
            4,
            4,
            [255, 255, 255, 255],
            crate::game::font::TextOpts { scale: 2 },
        );
        list = tmp_surf.draw_list;

        // Palette + Bayer 8x8 dither post-process
        ref_surf.palette.set_enabled(true);
        let (lut, dt, no_dither) = ref_surf.palette.snapshot_for_gpu();
        let rect = Some(ClipRect { x: 0, y: 0, w: 48, h: 48 });
        ref_surf.palette.apply_to_buffer(&mut ref_surf.fb, 64, 64, rect);
        list.push_palette_dither(rect, lut, dt, no_dither);

        assert!(!list.has_cpu_fallback, "v0.9.38 core ops must not set cpu fallback");

        let mut list_surf = GameSurface::new(64, 64);
        eval_draw_list_cpu(&mut list_surf, &list);

        let diff = pixel_diff_stats(&ref_surf, &list_surf);
        assert_eq!(diff.mismatched, 0, "expected pixel-exact v0.9.38 parity, got {diff:?}");
        assert_eq!(diff.max_channel_diff, 0);
    }

    fn srgb_to_linear(u: u8) -> f32 {
        let c = u as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn linear_to_srgb(c: f32) -> u8 {
        let v = c.clamp(0.0, 1.0);
        let s = if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (s * 255.0).round().clamp(0.0, 255.0) as u8
    }

    /// Simulates presenting a raw sRGB byte through `comp_rt_tex` onto a swapchain surface.
    /// - Old bug (`sample_is_srgb = false`, `surface_is_srgb = true`): double-encodes `(44,21,8)` -> `(115,81,50)`.
    /// - Fixed (`sample_is_srgb == surface_is_srgb`): exact round-trip `(44,21,8)` -> `(44,21,8)`.
    fn simulate_present_transfer(src_rgb: [u8; 3], sample_is_srgb: bool, surface_is_srgb: bool) -> [u8; 3] {
        src_rgb.map(|ch| {
            let lin = if sample_is_srgb {
                srgb_to_linear(ch)
            } else {
                ch as f32 / 255.0
            };
            if surface_is_srgb {
                linear_to_srgb(lin)
            } else {
                (lin * 255.0).round().clamp(0.0, 255.0) as u8
            }
        })
    }

    #[test]
    fn test_gpu_compositor_srgb_surface_no_double_encoding() {
        // Reproduce exact HermesBot measurement on Bgra8UnormSrgb swapchain.
        let cpu = [44u8, 21, 8];
        let buggy_gpu = simulate_present_transfer(cpu, false, true);
        assert_eq!(buggy_gpu, [115, 81, 50], "reproduces reported double-encoding brightness shift");

        // Fixed sRGB swapchain path (comp_rt_tex Rgba8Unorm sampled as Rgba8UnormSrgb -> Bgra8UnormSrgb).
        let fixed_srgb = simulate_present_transfer(cpu, true, true);
        assert_eq!(fixed_srgb, cpu, "sRGB swapchain must round-trip with 0 channel error");

        // Fixed non-sRGB swapchain path (comp_rt_tex Rgba8Unorm sampled as Rgba8Unorm -> Bgra8Unorm).
        let fixed_linear = simulate_present_transfer(cpu, false, false);
        assert_eq!(fixed_linear, cpu, "non-sRGB swapchain must round-trip with 0 channel error");

        // Verify all 256 byte values round-trip with max diff 0 on both sRGB and linear swapchains.
        for v in 0u8..=255 {
            assert_eq!(simulate_present_transfer([v, v, v], true, true), [v, v, v]);
            assert_eq!(simulate_present_transfer([v, v, v], false, false), [v, v, v]);
        }
    }

    /// Reference mirror of WGSL `mode == 4u / 5u` bilinear sampling (palette lookup BEFORE mix).
    fn wgsl_sample_sprite(
        spr: &Sprite,
        rx: u32,
        ry: u32,
        rw: u32,
        rh: u32,
        fu: f32,
        fv: f32,
        flip_x: bool,
        flip_y: bool,
        bilinear: bool,
    ) -> [u8; 4] {
        let u = if flip_x { 1.0 - fu } else { fu };
        let v = if flip_y { 1.0 - fv } else { fv };
        let fetch = |x: i32, y: i32| -> [f32; 4] {
            let px = spr.pixel_at((y as usize) * (spr.w as usize) + (x as usize));
            [
                ((px >> 16) & 0xFF) as f32 / 255.0,
                ((px >> 8) & 0xFF) as f32 / 255.0,
                (px & 0xFF) as f32 / 255.0,
                ((px >> 24) & 0xFF) as f32 / 255.0,
            ]
        };
        let rgba = if bilinear {
            let sx = rx as f32;
            let sy = ry as f32;
            let sw = rw as f32;
            let sh = rh as f32;
            let max_x = (rx + rw - 1) as i32;
            let max_y = (ry + rh - 1) as i32;
            let fx = (u * (sw - 1.0).max(0.0) + sx).clamp(sx, max_x as f32);
            let fy = (v * (sh - 1.0).max(0.0) + sy).clamp(sy, max_y as f32);
            let x0 = (fx.floor() as i32).clamp(rx as i32, max_x);
            let y0 = (fy.floor() as i32).clamp(ry as i32, max_y);
            let x1 = (x0 + 1).min(max_x);
            let y1 = (y0 + 1).min(max_y);
            let bx = (fx - x0 as f32).clamp(0.0, 1.0);
            let by = (fy - y0 as f32).clamp(0.0, 1.0);
            let p00 = fetch(x0, y0);
            let p10 = fetch(x1, y0);
            let p01 = fetch(x0, y1);
            let p11 = fetch(x1, y1);
            let mix4 = |a: [f32; 4], b: [f32; 4], t: f32| -> [f32; 4] {
                [
                    a[0] + (b[0] - a[0]) * t,
                    a[1] + (b[1] - a[1]) * t,
                    a[2] + (b[2] - a[2]) * t,
                    a[3] + (b[3] - a[3]) * t,
                ]
            };
            mix4(mix4(p00, p10, bx), mix4(p01, p11, bx), by)
        } else {
            let tx = (rx as f32 + (u * rw as f32).floor()) as i32;
            let ty = (ry as f32 + (v * rh as f32).floor()) as i32;
            fetch(tx.clamp(rx as i32, (rx + rw - 1) as i32), ty.clamp(ry as i32, (ry + rh - 1) as i32))
        };
        [
            (rgba[0] * 255.0).round().clamp(0.0, 255.0) as u8,
            (rgba[1] * 255.0).round().clamp(0.0, 255.0) as u8,
            (rgba[2] * 255.0).round().clamp(0.0, 255.0) as u8,
            (rgba[3] * 255.0).round().clamp(0.0, 255.0) as u8,
        ]
    }

    #[test]
    fn test_gpu_bilinear_indexed_and_rgba_parity() {
        // Indexed 2x2 sprite with transparent index 0 (tRNS) + contrasting colors.
        let idx_spr = Arc::new(Sprite {
            w: 2,
            h: 2,
            data: SpriteData::Indexed {
                indices: vec![0, 1, 2, 3],
                palette: vec![0x00000000, 0xFFFF0000, 0xFF00FF00, 0xFF0000FF],
            },
        });
        let rgba_spr = Arc::new(Sprite {
            w: 2,
            h: 2,
            data: SpriteData::Rgba(vec![0x00000000, 0xFFFF0000, 0xFF00FF00, 0xFF0000FF]),
        });

        // 1. Fractional scale uses bilinear and NEVER interpolates palette indices:
        // midpoint between red (1) and green (2) / blue (3) matches RGBA bilinear exactly.
        for (flip_x, flip_y) in [(false, false), (true, false), (false, true), (true, true)] {
            for &fu in &[0.0f32, 0.25, 0.5, 0.75, 1.0] {
                for &fv in &[0.0f32, 0.25, 0.5, 0.75, 1.0] {
                    let g_idx = wgsl_sample_sprite(&idx_spr, 0, 0, 2, 2, fu, fv, flip_x, flip_y, true);
                    let g_rgba = wgsl_sample_sprite(&rgba_spr, 0, 0, 2, 2, fu, fv, flip_x, flip_y, true);
                    assert_eq!(g_idx, g_rgba, "indexed vs RGBA bilinear must match identically");
                }
            }
        }
        // Center sample averages transparent (0,0,0,0), red (255,0,0,255), green (0,255,0,255), blue (0,0,255,255)
        let center = wgsl_sample_sprite(&idx_spr, 0, 0, 2, 2, 0.5, 0.5, false, false, true);
        assert_eq!(center, [64, 64, 64, 191]);

        // 2. Integer scale (2.0x) stays nearest-neighbor (exact crisp corners, no blending).
        assert_eq!(wgsl_sample_sprite(&idx_spr, 0, 0, 2, 2, 0.25, 0.25, false, false, false), [0, 0, 0, 0]);
        assert_eq!(wgsl_sample_sprite(&idx_spr, 0, 0, 2, 2, 0.75, 0.25, false, false, false), [255, 0, 0, 255]);

        // 3. DrawList CPU parity for fractional indexed + RGBA sprites with src_rect and flip.
        let mut ref_surf = GameSurface::new(32, 32);
        let mut list = DrawList::default();
        let opts = SpriteOpts {
            flip_x: true,
            flip_y: false,
            alpha: 0.85,
            sx: 1.7,
            sy: 1.35,
            gain: 1.1,
            tint: [0.95, 0.9, 1.0],
        };
        sprite::blit_region(&mut ref_surf, &idx_spr, 0, 0, 2, 2, 2, 2, opts);
        sprite::blit_region(&mut ref_surf, &rgba_spr, 0, 0, 2, 2, 12, 2, opts);
        list.push_sprite(idx_spr.clone(), Some((0, 0, 2, 2)), 2, 2, opts, BlendMode::Alpha, None);
        list.push_sprite(rgba_spr.clone(), Some((0, 0, 2, 2)), 12, 2, opts, BlendMode::Alpha, None);

        let mut list_surf = GameSurface::new(32, 32);
        eval_draw_list_cpu(&mut list_surf, &list);
        let diff = pixel_diff_stats(&ref_surf, &list_surf);
        assert_eq!(diff.mismatched, 0);
        assert_eq!(diff.max_channel_diff, 0);

        // 4. SpriteFilterMode::Crisp forces nearest-neighbor on CPU even at fractional scale.
        let mut smooth_surf = GameSurface::new(32, 32);
        smooth_surf.sprite_filter = crate::game::SpriteFilterMode::Smooth;
        let mut crisp_surf = GameSurface::new(32, 32);
        crisp_surf.sprite_filter = crate::game::SpriteFilterMode::Crisp;
        let frac_opts = SpriteOpts { sx: 2.5, sy: 2.5, ..SpriteOpts::default() };
        sprite::blit(&mut smooth_surf, &idx_spr, 0, 0, frac_opts);
        sprite::blit(&mut crisp_surf, &idx_spr, 0, 0, frac_opts);
        assert_ne!(
            pixel_diff_stats(&smooth_surf, &crisp_surf).mismatched,
            0,
            "smooth (bilinear) and crisp (nearest) must differ at fractional scale"
        );
        // Every pixel emitted by crisp mode must match one of the original 4 palette colors exactly.
        let pal: [u32; 4] = [0x000000, 0xFF0000, 0x00FF00, 0x0000FF];
        for &px in &crisp_surf.fb {
            assert!(pal.contains(&px), "crisp mode must not invent interpolated colors (got {px:#x})");
        }
    }
}
