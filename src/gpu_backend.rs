//! Optional GPU (`wgpu`) rendering backend for Pyro's pixel layer (`px.*`).
//!
//! Design invariants:
//! - Disabled by default (`--features gpu` opts in); default builds keep CPU `tiny_skia` + `softbuffer`.
//! - **Lazy initialization**: even when compiled with `gpu`, no GPU adapter/device is created until
//!   the first GPU render call. Editor/TUI startup incurs zero GPU cost.
//! - **Fail-open fallback**: if no adapter/device is available (e.g. headless CI), the backend
//!   reports unavailable and rendering falls back to CPU `tiny_skia`.
//! - **Shader lighting & sprite quads**: scaling, viewport cropping (`uv_rect`), and lighting
//!   (`tint`, `gain`, `ambient`) run in WGSL (`src/shaders/sprite_lit.wgsl`) without CPU copies.

/// 16-byte-aligned uniform block matching `SpriteUniforms` in `src/shaders/sprite_lit.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpriteUniforms {
    /// `(x0, y0, x1, y1)` in normalized device coordinates `[-1, 1]`.
    pub dst_rect: [f32; 4],
    /// `(u0, v0, u1, v1)` normalized UV crop region (supports camera/sprite-sheet cropping).
    pub uv_rect: [f32; 4],
    /// `rgb` lighting tint multiplier, `a` draw opacity.
    pub light_tint: [f32; 4],
    /// `x = gain`, `y = ambient`, `z = 0`, `w = 0`.
    pub light_params: [f32; 4],
}

impl Default for SpriteUniforms {
    fn default() -> Self {
        Self {
            dst_rect: [-1.0, 1.0, 1.0, -1.0],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            light_tint: [1.0, 1.0, 1.0, 1.0],
            light_params: [1.0, 0.0, 0.0, 0.0],
        }
    }
}

impl SpriteUniforms {
    /// Serialize the 64-byte uniform struct to little-endian bytes without extra dependencies.
    #[allow(dead_code)]
    pub fn to_le_bytes(&self) -> [u8; 64] {
        let mut out = [0u8; 64];
        let groups = [self.dst_rect, self.uv_rect, self.light_tint, self.light_params];
        for (gi, g) in groups.iter().enumerate() {
            for (ci, v) in g.iter().enumerate() {
                let off = (gi * 4 + ci) * 4;
                out[off..off + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        out
    }
}

/// Draw command consumed by the GPU sprite pipeline.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SpriteDrawCmd {
    pub tex_key: u64,
    pub uniforms: SpriteUniforms,
}

/// Returns true when Pyro was compiled with `--features gpu`.
#[allow(dead_code)]
#[inline]
pub const fn is_compiled() -> bool {
    cfg!(feature = "gpu")
}

/// Lazy GPU initialization state shared by the renderer.
#[allow(dead_code)]
pub struct LazyGpuBackend {
    attempted: bool,
    #[cfg(feature = "gpu")]
    ctx: Option<GpuContext>,
}

impl Default for LazyGpuBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl LazyGpuBackend {
    /// Create a dormant handle without probing or initializing any GPU hardware.
    pub const fn new() -> Self {
        Self {
            attempted: false,
            #[cfg(feature = "gpu")]
            ctx: None,
        }
    }

    #[allow(dead_code)]
    pub fn is_attempted(&self) -> bool {
        self.attempted
    }

    #[allow(dead_code)]
    pub fn is_available(&self) -> bool {
        #[cfg(feature = "gpu")]
        {
            self.ctx.is_some()
        }
        #[cfg(not(feature = "gpu"))]
        {
            false
        }
    }

    /// Lazily initialize `wgpu` on first call; returns `false` on CPU-only builds or headless fallback.
    #[allow(dead_code)]
    pub fn ensure_initialized(&mut self) -> bool {
        if self.attempted {
            return self.is_available();
        }
        self.attempted = true;
        #[cfg(feature = "gpu")]
        {
            match GpuContext::try_init(wgpu::TextureFormat::Bgra8UnormSrgb) {
                Ok(ctx) => {
                    self.ctx = Some(ctx);
                    true
                }
                Err(reason) => {
                    eprintln!("[pyro-gpu] INFO: falling back to CPU backend ({reason})");
                    false
                }
            }
        }
        #[cfg(not(feature = "gpu"))]
        {
            false
        }
    }

    #[cfg(feature = "gpu")]
    #[allow(dead_code)]
    pub fn context(&self) -> Option<&GpuContext> {
        self.ctx.as_ref()
    }

    #[cfg(feature = "gpu")]
    #[allow(dead_code)]
    pub fn context_mut(&mut self) -> Option<&mut GpuContext> {
        self.ctx.as_mut()
    }
}

#[cfg(feature = "gpu")]
pub struct CachedGpuTexture {
    pub texture: wgpu::Texture,
    pub bind_group: wgpu::BindGroup,
    pub byte_len: usize,
}

#[cfg(feature = "gpu")]
pub struct GpuContext {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub pipeline: wgpu::RenderPipeline,
    pub uniform_bgl: wgpu::BindGroupLayout,
    pub texture_bgl: wgpu::BindGroupLayout,
    pub sampler: wgpu::Sampler,
    textures: std::collections::HashMap<u64, CachedGpuTexture>,
    cached_bytes: usize,
    max_cache_bytes: usize,
}

#[cfg(feature = "gpu")]
impl GpuContext {
    pub const WGSL_SOURCE: &'static str = include_str!("shaders/sprite_lit.wgsl");
    pub const DEFAULT_CACHE_BYTES: usize = 256 * 1024 * 1024; // 256 MiB VRAM texture cache

    /// Attempt to initialize a `wgpu` adapter, device, queue, and lit-sprite pipeline.
    pub fn try_init(target_format: wgpu::TextureFormat) -> Result<Self, String> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .map_err(|e| format!("no suitable wgpu adapter found: {e}"))?;

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("pyro-gpu-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("wgpu request_device failed: {e}"))?;

        Ok(Self::from_device_queue(device, queue, target_format))
    }

    /// Build a `GpuContext` from an already-created `wgpu::Device` + `Queue` (used by `GameWindow`).
    pub fn from_device_queue(
        device: wgpu::Device,
        queue: wgpu::Queue,
        target_format: wgpu::TextureFormat,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pyro-sprite-lit-shader"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(Self::WGSL_SOURCE)),
        });

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pyro-sprite-uniform-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pyro-sprite-tex-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pyro-sprite-pipeline-layout"),
            bind_group_layouts: &[&uniform_bgl, &texture_bgl],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pyro-sprite-lit-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pyro-sprite-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        Self {
            device,
            queue,
            pipeline,
            uniform_bgl,
            texture_bgl,
            sampler,
            textures: std::collections::HashMap::new(),
            cached_bytes: 0,
            max_cache_bytes: Self::DEFAULT_CACHE_BYTES,
        }
    }

    /// Encode and submit a single textured quad onto `target_view` (clears letterbox bars to black).
    pub fn encode_quad(
        &self,
        target_view: &wgpu::TextureView,
        tex_bind_group: &wgpu::BindGroup,
        uniforms: &SpriteUniforms,
    ) {
        let uniform_bytes = uniforms.to_le_bytes();
        let uniform_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pyro-quad-uniform"),
            size: uniform_bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&uniform_buf, 0, &uniform_bytes);
        let uniform_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pyro-quad-uniform-bg"),
            layout: &self.uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pyro-quad-encoder"),
            });
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pyro-quad-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
            });
            rpass.set_pipeline(&self.pipeline);
            rpass.set_bind_group(0, &uniform_bg, &[]);
            rpass.set_bind_group(1, tex_bind_group, &[]);
            rpass.draw(0..4, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
    }

    /// Upload an RGBA8 image into the GPU texture cache if not already cached.
    /// Eliminates per-frame 3.7MB CPU copies.
    #[allow(dead_code)]
    pub fn ensure_texture(&mut self, key: u64, width: u32, height: u32, rgba: &[u8]) {
        if self.textures.contains_key(&key) {
            return;
        }
        let byte_len = (width as usize) * (height as usize) * 4;
        if self.cached_bytes + byte_len > self.max_cache_bytes {
            self.textures.clear();
            self.cached_bytes = 0;
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pyro-sprite-tex"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: Some(height),
            },
            size,
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pyro-sprite-tex-bg"),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.cached_bytes += byte_len;
        self.textures.insert(
            key,
            CachedGpuTexture {
                texture,
                bind_group,
                byte_len,
            },
        );
    }

    /// Encode a batch of lit-sprite quads directly onto `target_view` (swapchain or offscreen).
    #[allow(dead_code)]
    pub fn encode_frame(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        clear_color: wgpu::Color,
        draws: &[SpriteDrawCmd],
    ) {
        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pyro-sprite-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear_color),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
        });
        rpass.set_pipeline(&self.pipeline);
        for cmd in draws {
            let Some(tex) = self.textures.get(&cmd.tex_key) else {
                continue;
            };
            let bytes = cmd.uniforms.to_le_bytes();
            let ubuf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pyro-sprite-ubuf"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&ubuf, 0, &bytes);
            let ubg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pyro-sprite-ubg"),
                layout: &self.uniform_bgl,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: ubuf.as_entire_binding(),
                }],
            });
            rpass.set_bind_group(0, &ubg, &[]);
            rpass.set_bind_group(1, &tex.bind_group, &[]);
            rpass.draw(0..4, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_init_does_not_initialize_on_creation() {
        let mut backend = LazyGpuBackend::new();
        assert!(!backend.is_attempted());
        assert!(!backend.is_available());
        let ok = backend.ensure_initialized();
        assert!(backend.is_attempted());
        // On CPU-only builds, must always be false.
        if !is_compiled() {
            assert!(!ok);
            assert!(!backend.is_available());
        }
        // Second call is idempotent.
        assert_eq!(backend.ensure_initialized(), ok);
    }

    #[test]
    fn uniform_layout_is_64_bytes_and_wgsl_aligned() {
        assert_eq!(std::mem::size_of::<SpriteUniforms>(), 64);
        let u = SpriteUniforms::default();
        let bytes = u.to_le_bytes();
        assert_eq!(bytes.len(), 64);
        assert_eq!(&bytes[0..4], &(-1.0f32).to_le_bytes());
        assert_eq!(&bytes[16..20], &(0.0f32).to_le_bytes());
        assert_eq!(&bytes[48..52], &(1.0f32).to_le_bytes());
    }
}
