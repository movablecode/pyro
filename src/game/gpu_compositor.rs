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
/// Default is `Auto`: enables the GPU compositor automatically when the `gpu`
/// display backend (`wgpu`) is active, and falls back to `Cpu` otherwise
/// (CPU-only builds, headless, `--shot`, unit tests, or init failure).
/// Games may explicitly pass `"cpu"` to force the CPU path or `"gpu"` to
/// request GPU compositing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CompositorMode {
    #[default]
    Auto,
    Cpu,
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

/// Resolve compositor mode from an optional Lua argument (defaults to `Auto`).
pub fn resolve_compositor_mode(explicit: Option<&str>) -> Result<CompositorMode, String> {
    match explicit {
        Some(raw) => CompositorMode::parse(raw).ok_or_else(|| {
            format!("invalid compositor {raw:?} (expected \"auto\", \"cpu\", or \"gpu\")")
        }),
        None => Ok(CompositorMode::Auto),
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
    if (mode == 2u) {
        let idx = i32(textureLoad(idx_tex, vec2<i32>(tx, ty), 0).r);
        px = textureLoad(pal_tex, vec2<i32>(idx, 0), 0);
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
        ) {
            if list.cmds.is_empty() {
                return;
            }
            // Upload any missing sprites first so bind groups live for the whole pass.
            for cmd in &list.cmds {
                if let DrawCmd::Sprite { key, sprite, .. } = cmd {
                    self.ensure_sprite(device, queue, *key, sprite);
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
                        let shader_mode = if entry.is_indexed { 2.0 } else { 1.0 };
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
    fn test_compositor_mode_defaults_to_auto() {
        assert_eq!(CompositorMode::default(), CompositorMode::Auto);
        assert_eq!(resolve_compositor_mode(None).unwrap(), CompositorMode::Auto);
        assert_eq!(resolve_compositor_mode(Some("auto")).unwrap(), CompositorMode::Auto);
        assert_eq!(resolve_compositor_mode(Some("cpu")).unwrap(), CompositorMode::Cpu);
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
}
