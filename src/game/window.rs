//! Independent OS window (`winit 0.30` + `softbuffer 0.4`) for `pyro.game`.
//!
//! Viewport calculation and scaled blitting are pure functions so they can be
//! verified headlessly in unit tests without opening a display server.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use winit::dpi::PhysicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

use super::{GameBackendInfo, GameBackendMode, GameSurface};

/// Compute exact integer-scaled OS window logical dimensions (`Ctrl+0`/`Ctrl+2`/`Ctrl+3`).
///
/// Clamps `logical_w`, `logical_h`, and `scale` to at least `1` and uses
/// saturating multiplication so callers never produce a zero or overflowing size.
pub fn scaled_logical_size(logical_w: u32, logical_h: u32, scale: u32) -> (u32, u32) {
    let s = scale.max(1);
    (
        logical_w.max(1).saturating_mul(s),
        logical_h.max(1).saturating_mul(s),
    )
}

/// Compute aspect-ratio-preserving viewport inside `(win_w, win_h)`.
///
/// Returns `(dst_x, dst_y, dst_w, dst_h, use_nearest)`.
/// `use_nearest` is `true` when the scaled output is an exact integer multiple
/// of `(logical_w, logical_h)`.
pub fn compute_viewport(
    win_w: u32,
    win_h: u32,
    logical_w: u32,
    logical_h: u32,
) -> (u32, u32, u32, u32, bool) {
    if win_w == 0 || win_h == 0 || logical_w == 0 || logical_h == 0 {
        return (0, 0, 0, 0, true);
    }
    let scale_x = win_w as f64 / logical_w as f64;
    let scale_y = win_h as f64 / logical_h as f64;
    let scale = scale_x.min(scale_y);
    let dst_w = ((logical_w as f64 * scale).round() as u32).clamp(1, win_w);
    let dst_h = ((logical_h as f64 * scale).round() as u32).clamp(1, win_h);
    let dst_x = (win_w - dst_w) / 2;
    let dst_y = (win_h - dst_h) / 2;
    let use_nearest = dst_w >= logical_w
        && dst_h >= logical_h
        && dst_w % logical_w == 0
        && dst_h % logical_h == 0;
    (dst_x, dst_y, dst_w, dst_h, use_nearest)
}

/// Map window pixel coordinates `(px, py)` into logical game coordinates
/// inside the aspect-locked letterboxed viewport. Returns `None` when the
/// cursor falls inside the black bar margins, when coordinates are non-finite,
/// or when sizes are zero.
pub fn window_to_logical(
    px: f64,
    py: f64,
    win_w: u32,
    win_h: u32,
    logical_w: u32,
    logical_h: u32,
) -> Option<(i32, i32)> {
    if !px.is_finite() || !py.is_finite() {
        return None;
    }
    let (vx, vy, vw, vh, _) = compute_viewport(win_w, win_h, logical_w, logical_h);
    if vw == 0 || vh == 0 {
        return None;
    }
    let vx0 = vx as f64;
    let vy0 = vy as f64;
    let vx1 = (vx.saturating_add(vw)) as f64;
    let vy1 = (vy.saturating_add(vh)) as f64;
    if px < vx0 || px >= vx1 || py < vy0 || py >= vy1 {
        return None;
    }
    let max_x = (logical_w.saturating_sub(1)) as i32;
    let max_y = (logical_h.saturating_sub(1)) as i32;
    let lx = (((px - vx0) * logical_w as f64) / vw as f64).floor() as i32;
    let ly = (((py - vy0) * logical_h as f64) / vh as f64).floor() as i32;
    Some((lx.clamp(0, max_x), ly.clamp(0, max_y)))
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

#[inline]
fn sample_bilinear(src: &[u32], sw: u32, sh: u32, fx: f32, fy: f32) -> u32 {
    let x0 = (fx.floor() as i32).clamp(0, sw as i32 - 1) as u32;
    let y0 = (fy.floor() as i32).clamp(0, sh as i32 - 1) as u32;
    let x1 = (x0 + 1).min(sw - 1);
    let y1 = (y0 + 1).min(sh - 1);
    let tx = (fx - x0 as f32).clamp(0.0, 1.0);
    let ty = (fy - y0 as f32).clamp(0.0, 1.0);

    let p00 = src[(y0 * sw + x0) as usize];
    let p10 = src[(y0 * sw + x1) as usize];
    let p01 = src[(y1 * sw + x0) as usize];
    let p11 = src[(y1 * sw + x1) as usize];

    let ch = |shift: u32| -> u8 {
        let top = lerp_u8(((p00 >> shift) & 0xFF) as u8, ((p10 >> shift) & 0xFF) as u8, tx);
        let bot = lerp_u8(((p01 >> shift) & 0xFF) as u8, ((p11 >> shift) & 0xFF) as u8, tx);
        lerp_u8(top, bot, ty)
    };
    ((ch(16) as u32) << 16) | ((ch(8) as u32) << 8) | (ch(0) as u32)
}

/// Blit `src` (`sw x sh`, `0x00RRGGBB`) into `dst` (`dw x dh`) preserving
/// aspect ratio with black letterbox/pillarbox bars.
pub fn blit_scaled(src: &[u32], sw: u32, sh: u32, dst: &mut [u32], dw: u32, dh: u32) {
    dst.fill(0x0000_0000);
    let (vx, vy, vw, vh, use_nearest) = compute_viewport(dw, dh, sw, sh);
    if vw == 0 || vh == 0 || src.len() < (sw as usize) * (sh as usize) {
        return;
    }
    let dw_usize = dw as usize;
    if use_nearest {
        let sx_factor = vw / sw;
        let sy_factor = vh / sh;
        for y in 0..vh {
            let src_y = (y / sy_factor).min(sh - 1) as usize;
            let dst_row = ((vy + y) as usize) * dw_usize;
            let src_row = src_y * (sw as usize);
            for x in 0..vw {
                let src_x = (x / sx_factor).min(sw - 1) as usize;
                dst[dst_row + (vx + x) as usize] = src[src_row + src_x];
            }
        }
    } else {
        let x_ratio = if vw > 1 { (sw - 1) as f32 / (vw - 1) as f32 } else { 0.0 };
        let y_ratio = if vh > 1 { (sh - 1) as f32 / (vh - 1) as f32 } else { 0.0 };
        for y in 0..vh {
            let fy = y as f32 * y_ratio;
            let dst_row = ((vy + y) as usize) * dw_usize;
            for x in 0..vw {
                let fx = x as f32 * x_ratio;
                dst[dst_row + (vx + x) as usize] = sample_bilinear(src, sw, sh, fx, fy);
            }
        }
    }
}

pub const MAX_TITLE_ADAPTER_CHARS: usize = 40;

/// Thread-safe, zero-stall latch for asynchronous `wgpu` uncaptured and
/// device-lost errors. Checked once per frame on an `AtomicBool` fast path so
/// clean frames never lock a mutex.
#[derive(Default)]
pub struct GpuErrorLatch {
    tripped: AtomicBool,
    message: Mutex<Option<String>>,
}

impl GpuErrorLatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, msg: impl Into<String>) {
        let mut guard = self.message.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(msg.into());
        }
        self.tripped.store(true, Ordering::Release);
    }

    pub fn take(&self) -> Option<String> {
        if !self.tripped.swap(false, Ordering::AcqRel) {
            return None;
        }
        let mut guard = self.message.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    }
}

/// Result of single-boundary surface capability negotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceNegotiation {
    pub width: u32,
    pub height: u32,
    pub max_dim: u32,
    pub was_clamped: bool,
}

/// Single boundary for computing and clamping a physical swapchain surface size
/// against device/adapter texture limits. Never assumes a hardcoded limit such
/// as `2048`.
pub fn negotiate_surface_config(
    req_w: u32,
    req_h: u32,
    adapter_max_dim: u32,
    device_max_dim: u32,
) -> SurfaceNegotiation {
    let max_dim = if device_max_dim > 0 {
        device_max_dim
    } else if adapter_max_dim > 0 {
        adapter_max_dim
    } else {
        1
    };
    let (width, height, was_clamped) = clamp_surface_size(req_w, req_h, max_dim);
    SurfaceNegotiation {
        width,
        height,
        max_dim,
        was_clamped,
    }
}

/// Choose device limits from adapter hardware capabilities instead of relying
/// on conservative hardcoded defaults (e.g. `2048`).
#[cfg(feature = "gpu")]
fn negotiate_device_limits(adapter_limits: wgpu::Limits) -> wgpu::Limits {
    wgpu::Limits::downlevel_defaults().using_resolution(adapter_limits)
}

/// Clamp a requested physical surface size to `max_dim` while preserving aspect ratio.
/// Returns `(clamped_w, clamped_h, was_clamped)`.
pub fn clamp_surface_size(width: u32, height: u32, max_dim: u32) -> (u32, u32, bool) {
    let limit = max_dim.max(1);
    let w = width.max(1);
    let h = height.max(1);
    if w <= limit && h <= limit {
        return (w, h, false);
    }
    let scale = (limit as f64) / (w.max(h) as f64);
    let cw = ((w as f64 * scale).floor() as u32).clamp(1, limit);
    let ch = ((h as f64 * scale).floor() as u32).clamp(1, limit);
    (cw, ch, true)
}

#[cfg(feature = "gpu")]
fn pop_scopes(device: &wgpu::Device, context: &str) -> Result<(), String> {
    let oom = pollster::block_on(device.pop_error_scope());
    let val = pollster::block_on(device.pop_error_scope());
    if let Some(err) = oom {
        return Err(format!("wgpu {context} out-of-memory error: {err}"));
    }
    if let Some(err) = val {
        return Err(format!("wgpu {context} validation error: {err}"));
    }
    Ok(())
}

#[cfg(feature = "gpu")]
fn try_configure_surface(
    device: &wgpu::Device,
    surface: &wgpu::Surface<'_>,
    config: &wgpu::SurfaceConfiguration,
) -> Result<(), String> {
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    surface.configure(device, config);
    pop_scopes(device, "Surface::configure")
}

pub fn truncate_adapter_name(name: &str, max_chars: usize) -> String {
    let trimmed = name.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn format_title_probing(base_title: &str) -> String {
    format!("{base_title} — probing GPU backend…")
}

pub fn format_title_gpu(base_title: &str, backend: &str, adapter_name: &str) -> String {
    let short = truncate_adapter_name(adapter_name, MAX_TITLE_ADAPTER_CHARS);
    if short.is_empty() {
        format!("{base_title} — {backend}")
    } else {
        format!("{base_title} — {backend} · {short}")
    }
}

pub fn format_title_cpu(base_title: &str, gpu_failed: bool) -> String {
    if gpu_failed {
        format!("{base_title} — cpu (GPU 실패)")
    } else {
        format!("{base_title} — cpu")
    }
}

#[cfg(feature = "gpu")]
struct GpuPresenter {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    ctx: crate::gpu_backend::GpuContext,
    error_latch: Arc<GpuErrorLatch>,
    adapter_max_dim: u32,
    fb_tex: Option<wgpu::Texture>,
    fb_bind_group: Option<wgpu::BindGroup>,
    fb_w: u32,
    fb_h: u32,
    rgba_scratch: Vec<u8>,
    adapter_name: String,
    adapter_backend: String,
    /// Lazily created when a game explicitly opts into `compositor = "gpu"`.
    compositor: Option<crate::game::gpu_compositor::GpuCompositor>,
    comp_rt_tex: Option<wgpu::Texture>,
    comp_rt_view: Option<wgpu::TextureView>,
    comp_rt_bg: Option<wgpu::BindGroup>,
    comp_rt_w: u32,
    comp_rt_h: u32,
    comp_rt_srgb: bool,
}

#[cfg(feature = "gpu")]
impl GpuPresenter {
    fn try_new(window: Arc<Window>, logical_w: u32, logical_h: u32) -> Result<Self, String> {
        if cfg!(test) {
            return Err("gpu disabled under unit tests".to_string());
        }
        crate::log_diag("[pyro.game] step 1/4: creating wgpu instance & surface (backends=PRIMARY)...");
        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| format!("wgpu create_surface failed: {e}"))?;
        crate::log_diag("[pyro.game] step 2/4: requesting wgpu adapter (power=LowPower, fallback=false)...");
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .map_err(|e| format!("no suitable wgpu adapter found: {e}"))?;
        let adapter_info = adapter.get_info();
        let adapter_name = adapter_info.name.clone();
        let adapter_backend = format!("{:?}", adapter_info.backend);
        let adapter_limits = adapter.limits();
        let adapter_max_dim = adapter_limits.max_texture_dimension_2d;
        crate::log_diag(&format!(
            "[pyro.game] wgpu adapter: name={:?} backend={:?} device_type={:?} driver={:?} driver_info={:?} max_tex={}",
            adapter_info.name,
            adapter_info.backend,
            adapter_info.device_type,
            adapter_info.driver,
            adapter_info.driver_info,
            adapter_max_dim
        ));
        crate::log_diag("[pyro.game] step 3/4: requesting wgpu device & queue...");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("pyro-game-wgpu-device"),
            required_features: wgpu::Features::empty(),
            required_limits: negotiate_device_limits(adapter_limits),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("wgpu request_device failed: {e}"))?;

        let error_latch = Arc::new(GpuErrorLatch::new());
        let uncap_latch = error_latch.clone();
        device.on_uncaptured_error(Box::new(move |err| {
            let msg = format!("wgpu uncaptured error: {err}");
            crate::log_diag(&format!("[pyro.game] {msg}"));
            uncap_latch.record(msg);
        }));
        let lost_latch = error_latch.clone();
        device.set_device_lost_callback(move |reason, message| {
            let msg = format!("wgpu device lost ({reason:?}): {message}");
            crate::log_diag(&format!("[pyro.game] {msg}"));
            lost_latch.record(msg);
        });

        crate::log_diag("[pyro.game] step 4/4: querying surface caps & configuring swapchain...");
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .or_else(|| caps.formats.first().copied())
            .ok_or_else(|| "wgpu surface reports no supported formats".to_string())?;
        let size = window.inner_size();
        let neg = negotiate_surface_config(
            size.width,
            size.height,
            adapter_max_dim,
            device.limits().max_texture_dimension_2d,
        );
        if neg.was_clamped {
            crate::log_diag(&format!(
                "[pyro.game] wgpu surface size {}x{} exceeded max_texture_dimension_2d={} -> clamped to {}x{}",
                size.width, size.height, neg.max_dim, neg.width, neg.height
            ));
        }
        let alpha_mode = caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Opaque);
        let present_mode = wgpu::PresentMode::AutoVsync;
        crate::log_diag(&format!(
            "[pyro.game] wgpu surface caps: size={}x{} (max_tex={}) formats={:?} alpha_modes={:?} present_modes={:?} chosen=(format={:?}, alpha={:?}, present={:?})",
            neg.width, neg.height, neg.max_dim, caps.formats, caps.alpha_modes, caps.present_modes, format, alpha_mode, present_mode
        ));
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: neg.width,
            height: neg.height,
            present_mode,
            alpha_mode,
            view_formats: Vec::new(),
            desired_maximum_frame_latency: 2,
        };
        try_configure_surface(&device, &surface, &config)?;
        if let Some(err) = error_latch.take() {
            return Err(err);
        }
        crate::log_diag("[pyro.game] wgpu surface configured OK");
        let ctx = crate::gpu_backend::GpuContext::from_device_queue(device, queue, format);
        let mut presenter = Self {
            surface,
            config,
            ctx,
            error_latch,
            adapter_max_dim,
            fb_tex: None,
            fb_bind_group: None,
            fb_w: 0,
            fb_h: 0,
            rgba_scratch: Vec::new(),
            adapter_name,
            adapter_backend,
            compositor: None,
            comp_rt_tex: None,
            comp_rt_view: None,
            comp_rt_bg: None,
            comp_rt_w: 0,
            comp_rt_h: 0,
            comp_rt_srgb: false,
        };
        presenter.ensure_fb_texture(logical_w.max(1), logical_h.max(1))?;
        Ok(presenter)
    }

    fn ensure_fb_texture(&mut self, w: u32, h: u32) -> Result<(), String> {
        let neg = negotiate_surface_config(
            w,
            h,
            self.adapter_max_dim,
            self.ctx.device.limits().max_texture_dimension_2d,
        );
        let tw = neg.width;
        let th = neg.height;
        if self.fb_tex.is_some() && self.fb_w == tw && self.fb_h == th {
            return Ok(());
        }
        self.ctx.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.ctx.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let tex = self.ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pyro-game-fb"),
            size: wgpu::Extent3d {
                width: tw,
                height: th,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let bg = self.ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pyro-game-fb-bg"),
            layout: &self.ctx.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.ctx.sampler),
                },
            ],
        });
        pop_scopes(&self.ctx.device, "ensure_fb_texture")?;
        self.fb_tex = Some(tex);
        self.fb_bind_group = Some(bg);
        self.fb_w = tw;
        self.fb_h = th;
        Ok(())
    }

    fn present(&mut self, surf: &GameSurface, win_w: u32, win_h: u32) -> Result<f64, String> {
        if win_w == 0 || win_h == 0 || surf.w == 0 || surf.h == 0 {
            return Ok(0.0);
        }
        if let Some(err) = self.error_latch.take() {
            return Err(err);
        }
        let neg = negotiate_surface_config(
            win_w,
            win_h,
            self.adapter_max_dim,
            self.ctx.device.limits().max_texture_dimension_2d,
        );
        if self.config.width != neg.width || self.config.height != neg.height {
            if neg.was_clamped {
                crate::log_diag(&format!(
                    "[pyro.game] wgpu resize {}x{} exceeded max_texture_dimension_2d={} -> clamped to {}x{}",
                    win_w, win_h, neg.max_dim, neg.width, neg.height
                ));
            }
            self.config.width = neg.width;
            self.config.height = neg.height;
            try_configure_surface(&self.ctx.device, &self.surface, &self.config)?;
        }
        self.ensure_fb_texture(surf.w, surf.h)?;
        let use_gpu_comp = surf.compositor_active == crate::game::CompositorMode::Gpu
            && !surf.draw_list.has_cpu_fallback
            && !surf.draw_list.is_empty();
        if use_gpu_comp {
            if self.compositor.is_none() {
                self.compositor = Some(crate::game::gpu_compositor::GpuCompositor::new(
                    &self.ctx.device,
                    &self.ctx.queue,
                    wgpu::TextureFormat::Rgba8Unorm,
                ));
            }
            let want_srgb = self.config.format.is_srgb();
            if self.comp_rt_tex.is_none()
                || self.comp_rt_w != surf.w
                || self.comp_rt_h != surf.h
                || self.comp_rt_srgb != want_srgb
            {
                let view_formats: &[wgpu::TextureFormat] = if want_srgb {
                    &[wgpu::TextureFormat::Rgba8UnormSrgb]
                } else {
                    &[]
                };
                let tex = self.ctx.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("pyro-game-comp-rt"),
                    size: wgpu::Extent3d {
                        width: surf.w,
                        height: surf.h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    // Render raw sRGB bytes into Rgba8Unorm without hardware encoding on write.
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats,
                });
                let rt_view = tex.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("pyro-game-comp-rt-view"),
                    format: Some(wgpu::TextureFormat::Rgba8Unorm),
                    ..Default::default()
                });
                // When presenting to an sRGB swapchain (e.g. Bgra8UnormSrgb), sample the
                // offscreen RT through an Rgba8UnormSrgb view so hardware decodes sRGB->linear
                // on sample and re-encodes linear->sRGB once on swapchain write (matching fb_tex).
                let sample_fmt = if want_srgb {
                    wgpu::TextureFormat::Rgba8UnormSrgb
                } else {
                    wgpu::TextureFormat::Rgba8Unorm
                };
                let sample_view = tex.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("pyro-game-comp-rt-sample-view"),
                    format: Some(sample_fmt),
                    ..Default::default()
                });
                let bg = self.ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("pyro-game-comp-rt-bg"),
                    layout: &self.ctx.texture_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&sample_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.ctx.sampler),
                        },
                    ],
                });
                self.comp_rt_tex = Some(tex);
                self.comp_rt_view = Some(rt_view);
                self.comp_rt_bg = Some(bg);
                self.comp_rt_w = surf.w;
                self.comp_rt_h = surf.h;
                self.comp_rt_srgb = want_srgb;
            }
            if let (Some(comp), Some(rt_view)) = (&mut self.compositor, &self.comp_rt_view) {
                comp.execute(
                    &self.ctx.device,
                    &self.ctx.queue,
                    rt_view,
                    &surf.draw_list,
                    surf.w,
                    surf.h,
                    surf.sprite_filter,
                );
            }
        } else {
            let needed = (surf.w as usize) * (surf.h as usize) * 4;
            if self.rgba_scratch.len() != needed {
                self.rgba_scratch.resize(needed, 255);
            }
            for (dst, &px) in self.rgba_scratch.chunks_exact_mut(4).zip(surf.fb.iter()) {
                dst[0] = ((px >> 16) & 0xFF) as u8;
                dst[1] = ((px >> 8) & 0xFF) as u8;
                dst[2] = (px & 0xFF) as u8;
                dst[3] = 255;
            }
            if let Some(tex) = &self.fb_tex {
                self.ctx.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &self.rgba_scratch,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(surf.w * 4),
                        rows_per_image: Some(surf.h),
                    },
                    wgpu::Extent3d {
                        width: surf.w,
                        height: surf.h,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }

        let acq_t0 = if crate::game::loop_state::is_profile_enabled() {
            Some(std::time::Instant::now())
        } else {
            None
        };
        let output = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(err @ (wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated)) => {
                crate::log_diag(&format!(
                    "[pyro.game] wgpu surface {:?} ({}x{}), reconfiguring",
                    err, self.config.width, self.config.height
                ));
                try_configure_surface(&self.ctx.device, &self.surface, &self.config)?;
                return Ok(0.0);
            }
            Err(e) => return Err(format!("wgpu acquire failed: {e}")),
        };
        let acquire_ms = acq_t0
            .map(|t| t.elapsed().as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let (vx, vy, vw, vh, _) = compute_viewport(win_w, win_h, surf.w, surf.h);
        let x0 = (vx as f32 / win_w as f32) * 2.0 - 1.0;
        let x1 = ((vx + vw) as f32 / win_w as f32) * 2.0 - 1.0;
        let y0 = 1.0 - (vy as f32 / win_h as f32) * 2.0;
        let y1 = 1.0 - ((vy + vh) as f32 / win_h as f32) * 2.0;
        let uniforms = crate::gpu_backend::SpriteUniforms {
            dst_rect: [x0, y0, x1, y1],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            light_tint: [1.0, 1.0, 1.0, 1.0],
            light_params: [1.0, 0.0, 0.0, 0.0],
        };
        let src_bg = if use_gpu_comp {
            self.comp_rt_bg.as_ref().or(self.fb_bind_group.as_ref())
        } else {
            self.fb_bind_group.as_ref()
        };
        if let Some(bg) = src_bg {
            self.ctx.encode_quad(&view, bg, &uniforms);
        }
        output.present();
        if let Some(err) = self.error_latch.take() {
            return Err(err);
        }
        Ok(acquire_ms)
    }
}

pub struct GameWindow {
    window: Arc<Window>,
    base_title: String,
    cpu_surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    #[cfg(feature = "gpu")]
    gpu: Option<GpuPresenter>,
    pub backend_info: GameBackendInfo,
    pub logical_w: u32,
    pub logical_h: u32,
    pub resolved_scale: u32,
    /// Last `get_current_texture()` / CPU buffer acquire duration in ms (when profiling enabled).
    pub last_acquire_ms: f64,
    /// Borderless fullscreen state for the game window.
    pub is_fullscreen: bool,
    saved_window_geom: Option<(PhysicalSize<u32>, Option<winit::dpi::PhysicalPosition<i32>>)>,
}

impl GameWindow {
    #[allow(dead_code)]
    pub fn new(
        event_loop: &ActiveEventLoop,
        logical_w: u32,
        logical_h: u32,
        scale: u32,
        title: &str,
    ) -> Result<Self, String> {
        Self::new_with_options(
            event_loop,
            logical_w,
            logical_h,
            scale,
            false,
            title,
            GameBackendMode::Gpu,
        )
    }

    #[allow(dead_code)]
    pub fn new_with_backend(
        event_loop: &ActiveEventLoop,
        logical_w: u32,
        logical_h: u32,
        scale: u32,
        title: &str,
        requested: GameBackendMode,
    ) -> Result<Self, String> {
        Self::new_with_options(
            event_loop,
            logical_w,
            logical_h,
            scale,
            false,
            title,
            requested,
        )
    }

    pub fn new_with_options(
        event_loop: &ActiveEventLoop,
        logical_w: u32,
        logical_h: u32,
        scale: u32,
        scale_auto: bool,
        title: &str,
        requested: GameBackendMode,
    ) -> Result<Self, String> {
        let logical_w = logical_w.max(1);
        let logical_h = logical_h.max(1);
        let scale = if scale_auto {
            let monitor = event_loop
                .primary_monitor()
                .or_else(|| event_loop.available_monitors().next());
            if let Some(m) = monitor {
                let sz = m.size();
                let dpi = m.scale_factor();
                let work_h = sz
                    .height
                    .saturating_sub((crate::game::DEFAULT_WORK_AREA_CHROME_H as f64 * dpi).round() as u32);
                let resolved = crate::game::fit_auto_scale(
                    logical_w,
                    logical_h,
                    sz.width,
                    work_h,
                    dpi,
                    crate::game::DEFAULT_WINDOW_CHROME_W,
                    crate::game::DEFAULT_WINDOW_CHROME_H,
                );
                crate::log_diag(&format!(
                    "[pyro.game] scale=auto resolved={resolved}x (logical={}x{} monitor={}x{} work_h={} dpi={dpi:.2})",
                    logical_w, logical_h, sz.width, sz.height, work_h
                ));
                resolved
            } else {
                scale.max(1)
            }
        } else {
            scale.max(1)
        };
        let base_title = title.to_string();
        let initial_title = if requested == GameBackendMode::Gpu {
            format_title_probing(&base_title)
        } else {
            format_title_cpu(&base_title, false)
        };
        let (phys_w, phys_h) = scaled_logical_size(logical_w, logical_h, scale);
        let attrs = Window::default_attributes()
            .with_title(initial_title)
            .with_inner_size(PhysicalSize::new(phys_w, phys_h))
            .with_resizable(true);
        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| format!("failed to create game window: {e}"))?,
        );

        crate::log_diag(&format!(
            "[pyro.game] probe start: title={:?} requested={} gpu_compiled={} size={}x{} scale={}",
            base_title,
            requested.as_str(),
            cfg!(feature = "gpu"),
            logical_w,
            logical_h,
            scale
        ));
        let mut fallback_reason: Option<String> = None;
        #[cfg(feature = "gpu")]
        let gpu = if requested == GameBackendMode::Gpu {
            match GpuPresenter::try_new(window.clone(), logical_w, logical_h) {
                Ok(p) => Some(p),
                Err(reason) => {
                    eprintln!("[pyro.game] GPU init failed, falling back to CPU: {reason}");
                    crate::log_diag(&format!("[pyro.game] GPU init failed, falling back to CPU: {reason}"));
                    fallback_reason = Some(reason);
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(feature = "gpu"))]
        if requested == GameBackendMode::Gpu {
            fallback_reason = Some("binary built without gpu feature".to_string());
        }

        #[cfg(feature = "gpu")]
        let active = if gpu.is_some() {
            GameBackendMode::Gpu
        } else {
            GameBackendMode::Cpu
        };
        #[cfg(not(feature = "gpu"))]
        let active = GameBackendMode::Cpu;

        let cpu_surface = if active == GameBackendMode::Cpu {
            let context = softbuffer::Context::new(window.clone())
                .map_err(|e| format!("failed to create game softbuffer context: {e}"))?;
            Some(
                softbuffer::Surface::new(&context, window.clone())
                    .map_err(|e| format!("failed to create game softbuffer surface: {e}"))?,
            )
        } else {
            None
        };

        #[cfg(feature = "gpu")]
        let (adapter_name, adapter_backend) = match &gpu {
            Some(p) => (Some(p.adapter_name.clone()), Some(p.adapter_backend.clone())),
            None => (None, None),
        };
        #[cfg(not(feature = "gpu"))]
        let (adapter_name, adapter_backend): (Option<String>, Option<String>) = (None, None);

        let backend_info = GameBackendInfo {
            requested,
            active,
            gpu_compiled: cfg!(feature = "gpu"),
            fallback_reason,
            adapter_name,
            adapter_backend,
        };
        crate::log_diag(&format!(
            "[pyro.game] backend init: requested={} active={} gpu_compiled={} adapter={:?} backend={:?} fallback={:?}",
            backend_info.requested.as_str(),
            backend_info.active.as_str(),
            backend_info.gpu_compiled,
            backend_info.adapter_name,
            backend_info.adapter_backend,
            backend_info.fallback_reason
        ));

        let final_title = match (&backend_info.active, &backend_info.adapter_backend, &backend_info.adapter_name) {
            (GameBackendMode::Gpu, Some(b), Some(n)) => format_title_gpu(&base_title, b, n),
            (GameBackendMode::Gpu, _, _) => format_title_gpu(&base_title, "gpu", ""),
            (GameBackendMode::Cpu, _, _) => format_title_cpu(&base_title, backend_info.fallback_reason.is_some()),
        };
        window.set_title(&final_title);

        Ok(Self {
            window,
            base_title,
            cpu_surface,
            #[cfg(feature = "gpu")]
            gpu,
            backend_info,
            logical_w,
            logical_h,
            resolved_scale: scale,
            last_acquire_ms: 0.0,
            is_fullscreen: false,
            saved_window_geom: None,
        })
    }

    /// Toggle borderless fullscreen on the monitor currently containing the game window.
    /// Does not perform exclusive display-mode switching. Leaving fullscreen restores
    /// the previously saved window size and position.
    pub fn set_fullscreen(&mut self, on: bool) {
        if on == self.is_fullscreen {
            return;
        }
        if on {
            let size = self.window.inner_size();
            let pos = self.window.outer_position().ok();
            self.saved_window_geom = Some((size, pos));
            let mon = self.window.current_monitor();
            self.window
                .set_fullscreen(Some(winit::window::Fullscreen::Borderless(mon)));
            self.is_fullscreen = true;
        } else {
            self.window.set_fullscreen(None);
            if let Some((size, pos)) = self.saved_window_geom.take() {
                if size.width > 0 && size.height > 0 {
                    let _ = self.window.request_inner_size(size);
                }
                if let Some(p) = pos {
                    self.window.set_outer_position(p);
                }
            }
            self.is_fullscreen = false;
        }
        self.window.request_redraw();
    }

    /// Flip borderless fullscreen state and return the new state.
    pub fn toggle_fullscreen(&mut self) -> bool {
        let next = !self.is_fullscreen;
        self.set_fullscreen(next);
        self.is_fullscreen
    }

    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    pub fn base_title(&self) -> &str {
        &self.base_title
    }

    /// Raw winit window handle (OS cursor control from `pyro.game.set_cursor`).
    pub fn window_arc(&self) -> Arc<Window> {
        self.window.clone()
    }

    pub fn request_redraw(&self) {
        self.window.request_redraw();
    }

    /// Reset OS window inner size to exact 1:1 logical pixels (`Ctrl+0`).
    pub fn reset_to_logical_size(&self, logical_w: u32, logical_h: u32) {
        self.resize_to_scale(logical_w, logical_h, 1);
    }

    /// Resize OS window inner size to an exact integer multiple of logical pixels
    /// (`Ctrl+0` = 1x, `Ctrl+2` = 2x, `Ctrl+3` = 3x).
    pub fn resize_to_scale(&self, logical_w: u32, logical_h: u32, scale: u32) {
        let (w, h) = scaled_logical_size(logical_w, logical_h, scale);
        let _ = self
            .window
            .request_inner_size(PhysicalSize::new(w, h));
        self.window.request_redraw();
    }

    /// Map OS window pixel coordinates into logical game coordinates, or `None`
    /// when outside the aspect-locked viewport (inside black bars).
    pub fn cursor_logical(&self, win_x: f64, win_y: f64) -> Option<(i32, i32)> {
        let size = self.window.inner_size();
        window_to_logical(win_x, win_y, size.width, size.height, self.logical_w, self.logical_h)
    }

    pub fn present(&mut self, surf: &GameSurface) -> Result<(), String> {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        self.logical_w = surf.w;
        self.logical_h = surf.h;

        #[cfg(feature = "gpu")]
        if let Some(gpu) = self.gpu.as_mut() {
            match gpu.present(surf, size.width, size.height) {
                Ok(acq_ms) => {
                    self.last_acquire_ms = acq_ms;
                    return Ok(());
                }
                Err(e) => {
                eprintln!("[pyro.game] GPU present error, falling back to CPU: {e}");
                crate::log_diag(&format!("[pyro.game] GPU present error, falling back to CPU: {e}"));
                self.gpu = None;
                self.backend_info.active = GameBackendMode::Cpu;
                self.backend_info.fallback_reason = Some(e);
                self.window.set_title(&format_title_cpu(&self.base_title, true));
                let context = softbuffer::Context::new(self.window.clone())
                    .map_err(|err| format!("failed to create game softbuffer context: {err}"))?;
                self.cpu_surface = Some(
                    softbuffer::Surface::new(&context, self.window.clone())
                        .map_err(|err| format!("failed to create game softbuffer surface: {err}"))?,
                );
                }
            }
        }

        let Some(cpu_surface) = self.cpu_surface.as_mut() else {
            return Ok(());
        };
        let (Some(nw), Some(nh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return Ok(());
        };
        cpu_surface
            .resize(nw, nh)
            .map_err(|e| format!("game surface resize failed: {e}"))?;
        let mut buffer = cpu_surface
            .buffer_mut()
            .map_err(|e| format!("game surface buffer_mut failed: {e}"))?;
        blit_scaled(&surf.fb, surf.w, surf.h, &mut buffer, size.width, size.height);
        buffer
            .present()
            .map_err(|e| format!("game surface present failed: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clamp_surface_size, format_title_cpu, format_title_gpu, format_title_probing,
        negotiate_surface_config, truncate_adapter_name, GpuErrorLatch, SurfaceNegotiation,
    };

    #[test]
    fn negotiate_surface_config_cases() {
        // Windows 11 175% DPI hitting a 2048 device limit
        assert_eq!(
            negotiate_surface_config(2240, 1680, 16384, 2048),
            SurfaceNegotiation {
                width: 2048,
                height: 1536,
                max_dim: 2048,
                was_clamped: true,
            }
        );
        // 8K window on hardware with 32768 limit passes through untouched
        assert_eq!(
            negotiate_surface_config(7680, 4320, 32768, 32768),
            SurfaceNegotiation {
                width: 7680,
                height: 4320,
                max_dim: 32768,
                was_clamped: false,
            }
        );
        // Zero device limit falls back cleanly to adapter limit
        assert_eq!(
            negotiate_surface_config(3000, 1500, 2048, 0),
            SurfaceNegotiation {
                width: 2048,
                height: 1024,
                max_dim: 2048,
                was_clamped: true,
            }
        );
        // Degenerate zero sizes clamp safely to 1x1
        assert_eq!(
            negotiate_surface_config(0, 0, 0, 0),
            SurfaceNegotiation {
                width: 1,
                height: 1,
                max_dim: 1,
                was_clamped: false,
            }
        );
    }

    #[test]
    fn gpu_error_latch_records_once_and_clears() {
        let latch = GpuErrorLatch::new();
        assert_eq!(latch.take(), None);
        latch.record("first validation error");
        latch.record("second error ignored");
        assert_eq!(latch.take().as_deref(), Some("first validation error"));
        assert_eq!(latch.take(), None);
    }

    #[test]
    fn clamp_surface_size_handles_hidpi_and_limits() {
        assert_eq!(clamp_surface_size(2240, 1680, 2048), (2048, 1536, true));
        assert_eq!(clamp_surface_size(2240, 1680, 16384), (2240, 1680, false));
        assert_eq!(clamp_surface_size(1000, 4000, 2048), (512, 2048, true));
        assert_eq!(clamp_surface_size(0, 0, 2048), (1, 1, false));
    }

    #[test]
    fn backend_probe_title_formatting() {
        assert_eq!(
            format_title_probing("PYRO DANMAKU"),
            "PYRO DANMAKU — probing GPU backend…"
        );
        assert_eq!(
            format_title_gpu("PYRO DANMAKU", "Dx12", "NVIDIA GeForce RTX 4060"),
            "PYRO DANMAKU — Dx12 · NVIDIA GeForce RTX 4060"
        );
        assert_eq!(
            format_title_gpu("PYRO DANMAKU", "Vulkan", ""),
            "PYRO DANMAKU — Vulkan"
        );
        let long = "Very Long Graphics Adapter Name Exceeding Forty Characters Easily";
        let trunc = truncate_adapter_name(long, 40);
        assert_eq!(trunc.chars().count(), 40);
        assert!(trunc.ends_with('…'));
        assert_eq!(
            format_title_cpu("PYRO DANMAKU", true),
            "PYRO DANMAKU — cpu (GPU 실패)"
        );
        assert_eq!(format_title_cpu("PYRO DANMAKU", false), "PYRO DANMAKU — cpu");
    }
    use super::*;

    #[test]
    fn test_compute_viewport_modes() {
        // 1:1 exact
        assert_eq!(compute_viewport(640, 480, 640, 480), (0, 0, 640, 480, true));
        // 2x integer nearest
        assert_eq!(compute_viewport(1280, 960, 640, 480), (0, 0, 1280, 960, true));
        // Pillarboxed 1.5x fractional bilinear
        let (vx, vy, vw, vh, near) = compute_viewport(1200, 720, 640, 480);
        assert_eq!(vw, 960);
        assert_eq!(vh, 720);
        assert_eq!(vx, 120);
        assert_eq!(vy, 0);
        assert!(!near);
        // Letterboxed
        let (vx2, vy2, vw2, vh2, _) = compute_viewport(640, 600, 640, 480);
        assert_eq!(vw2, 640);
        assert_eq!(vh2, 480);
        assert_eq!(vx2, 0);
        assert_eq!(vy2, 60);
    }

    #[test]
    fn test_blit_scaled_letterbox_and_nearest() {
        // 2x2 source
        let src = vec![0xFF0000, 0x00FF00, 0x0000FF, 0xFFFFFF];
        // 2x integer scale -> 4x4 dst
        let mut dst = vec![0x123456; 16];
        blit_scaled(&src, 2, 2, &mut dst, 4, 4);
        assert_eq!(dst[0], 0xFF0000);
        assert_eq!(dst[1], 0xFF0000);
        assert_eq!(dst[2], 0x00FF00);
        assert_eq!(dst[15], 0xFFFFFF);

        // Letterbox bars are black (0x000000)
        let mut dst_lb = vec![0xABCDEF; 4 * 6];
        blit_scaled(&src, 2, 2, &mut dst_lb, 4, 6);
        assert_eq!(dst_lb[0], 0x000000); // top black bar
        assert_eq!(dst_lb[5 * 4], 0x000000); // bottom black bar
        assert_eq!(dst_lb[1 * 4], 0xFF0000); // active region starts at y=1
    }

    #[test]
    fn test_blit_scaled_bilinear() {
        let src = vec![0x000000, 0xFFFFFF, 0x000000, 0xFFFFFF];
        let mut dst = vec![0; 3 * 3];
        blit_scaled(&src, 2, 2, &mut dst, 3, 3);
        // Middle pixel should be ~mid gray
        let mid = dst[1 * 3 + 1];
        let r = (mid >> 16) & 0xFF;
        assert!(r >= 120 && r <= 136, "expected mid gray, got r={r}");
    }

    #[test]
    fn test_window_to_logical() {
        // 1:1 exact
        assert_eq!(window_to_logical(0.0, 0.0, 640, 480, 640, 480), Some((0, 0)));
        assert_eq!(window_to_logical(639.9, 479.9, 640, 480, 640, 480), Some((639, 479)));
        assert_eq!(window_to_logical(640.0, 100.0, 640, 480, 640, 480), None);
        assert_eq!(window_to_logical(-1.0, 10.0, 640, 480, 640, 480), None);

        // 2x integer scale
        assert_eq!(window_to_logical(20.0, 40.0, 1280, 960, 640, 480), Some((10, 20)));
        assert_eq!(window_to_logical(1279.0, 959.0, 1280, 960, 640, 480), Some((639, 479)));

        // Pillarbox: 1200x720 -> viewport x=120..1080, y=0..720 (vw=960, vh=720)
        assert_eq!(window_to_logical(119.9, 360.0, 1200, 720, 640, 480), None); // left bar
        assert_eq!(window_to_logical(1080.0, 360.0, 1200, 720, 640, 480), None); // right bar
        assert_eq!(window_to_logical(120.0, 0.0, 1200, 720, 640, 480), Some((0, 0)));
        assert_eq!(window_to_logical(600.0, 360.0, 1200, 720, 640, 480), Some((320, 240)));

        // Letterbox: 640x600 -> viewport x=0..640, y=60..540 (vw=640, vh=480)
        assert_eq!(window_to_logical(320.0, 59.9, 640, 600, 640, 480), None); // top bar
        assert_eq!(window_to_logical(320.0, 540.0, 640, 600, 640, 480), None); // bottom bar
        assert_eq!(window_to_logical(10.0, 60.0, 640, 600, 640, 480), Some((10, 0)));
        assert_eq!(window_to_logical(639.0, 539.0, 640, 600, 640, 480), Some((639, 479)));

        // Zero sizes and non-finite coords
        assert_eq!(window_to_logical(0.0, 0.0, 0, 480, 640, 480), None);
        assert_eq!(window_to_logical(0.0, 0.0, 640, 480, 0, 480), None);
        assert_eq!(window_to_logical(f64::NAN, 10.0, 640, 480, 640, 480), None);
        assert_eq!(window_to_logical(10.0, f64::INFINITY, 640, 480, 640, 480), None);
    }

    #[test]
    fn test_compute_viewport_symmetry() {
        // Ultrawide pillarbox
        let (vx, vy, vw, vh, _) = compute_viewport(2000, 480, 640, 480);
        assert_eq!(vy, 0);
        assert_eq!(vh, 480);
        assert_eq!(vw, 640);
        assert_eq!(vx, 2000 - (vx + vw));

        // Ultratall letterbox
        let (vx2, vy2, vw2, vh2, _) = compute_viewport(640, 1480, 640, 480);
        assert_eq!(vx2, 0);
        assert_eq!(vw2, 640);
        assert_eq!(vh2, 480);
        assert_eq!(vy2, 1480 - (vy2 + vh2));
    }

    #[test]
    fn test_scaled_logical_size_integer_hotkeys() {
        // Ctrl+0 -> 1x, Ctrl+2 -> 2x, Ctrl+3 -> 3x
        assert_eq!(scaled_logical_size(640, 480, 1), (640, 480));
        assert_eq!(scaled_logical_size(640, 480, 2), (1280, 960));
        assert_eq!(scaled_logical_size(640, 480, 3), (1920, 1440));
        // Zero clamping safety
        assert_eq!(scaled_logical_size(640, 480, 0), (640, 480));
        assert_eq!(scaled_logical_size(0, 0, 2), (2, 2));
        // Exact integer physical pixel match regardless of OS DPI scale (no 175% inflation to 2240x1680).
        for s in [1u32, 2, 3] {
            let (w, h) = scaled_logical_size(640, 480, s);
            assert_eq!(compute_viewport(w, h, 640, 480), (0, 0, w, h, true));
            let phys = PhysicalSize::new(w, h);
            assert_eq!((phys.width, phys.height), (640 * s, 480 * s));
        }
    }
}
