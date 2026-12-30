//! wgpu colour conversion, shader effect pipeline, and readback ring for LeCam.

pub mod catalog;
pub mod decode;
pub mod lut;
pub mod user_shader;

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use anyhow::{Context, Result, bail};
use bytemuck::{Pod, Zeroable};
use lecam_core::{EffectChainSpec, EffectMeta, EffectNodeSpec, Frame, PixelFormat};
use wgpu::util::DeviceExt;

pub use catalog::builtin_effects_catalog;
pub use decode::{MjpegDecoder, bgra_to_nv12, bgra_to_yuyv, cpu_frame_to_bgra};
pub use lut::{CubeLut, parse_cube_lut};
pub use user_shader::{ParsedUserShader, UserShaderWatcher, parse_and_validate_user_shader};

const CONVERT_WGSL: &str = include_str!("../../../shaders/convert.wgsl");
const EFFECTS_WGSL: &str = include_str!("../../../shaders/effects.wgsl");
const BLIT_WGSL: &str = include_str!("../../../shaders/blit.wgsl");

const RESULT_RING_SLOTS: usize = 3;
const WORK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[derive(Clone)]
pub enum GpuInit {
    Shared {
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        preview_format: wgpu::TextureFormat,
    },
    Owned,
}

#[derive(Clone, Copy, Debug)]
pub struct SoftwareControls {
    pub zoom_pct: i64,
    pub pan_pct: i64,
    pub tilt_pct: i64,
    pub wb_temp_k: i64,
    pub brightness_pct: i64,
}

impl Default for SoftwareControls {
    fn default() -> Self {
        Self {
            zoom_pct: 100,
            pan_pct: 0,
            tilt_pct: 0,
            wb_temp_k: 6500,
            brightness_pct: 0,
        }
    }
}

impl SoftwareControls {
    pub fn has_geometry(&self) -> bool {
        self.zoom_pct > 100 || self.pan_pct != 0 || self.tilt_pct != 0
    }
}

#[derive(Clone)]
pub struct SharedGpuFrame {
    pub texture: Arc<wgpu::Texture>,
    pub view: Arc<wgpu::TextureView>,
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
    pub seq: u64,
}

pub struct ProcessRequest<'a> {
    pub frame: &'a Frame,
    pub effects: &'a EffectChainSpec,
    pub sw_controls: SoftwareControls,
    /// Optional Smart Auto-Framing digital PTZ `(zoom, pan, tilt)` applied smoothly on GPU.
    pub auto_frame_ptz: Option<(f32, f32, f32)>,
    /// Render viewport-only overexposure zebra stripes on the preview slot (never on readbacks).
    pub zebra_enabled: bool,
    /// Request a full-resolution BGRA8 readback (e.g. for snapshots or owned-GPU preview).
    pub readback_bgra: bool,
    /// When true (owned-GPU preview on Windows/macOS), render split-compare and zebra overlays
    /// into `readback_bgra`. Always false for snapshots/recorders.
    pub readback_bgra_preview_overlays: bool,
    /// Request an output BGRA8 readback at a specific `(width, height)` for recorder / virtual cam.
    pub readback_sink_size: Option<(u32, u32)>,
    /// Request a tiny `64x36` BGRA8 readback for 10 Hz luminance histogram or 1-click Auto WB.
    pub readback_assist: bool,
    /// Request a compact uncropped BGRA8 readback of `raw_view` (e.g. `320x180`) ONLY when AI
    /// segmentation or Smart Auto-Framing is active. Zero cost when `None`.
    pub readback_ai_size: Option<(u32, u32)>,
}

pub struct ProcessOutput {
    pub shared_preview: SharedGpuFrame,
    pub bgra_full: Option<(u32, u32, Vec<u8>)>,
    pub bgra_sink: Option<(u32, u32, Vec<u8>)>,
    pub bgra_assist: Option<Vec<u8>>,
    pub bgra_ai: Option<(u32, u32, Vec<u8>)>,
    pub decode_ms: f32,
    pub gpu_ms: f32,
    pub readback_ms: f32,
}

/// Thread-safe blitter used on the GPUI UI thread inside `WgpuDynamicTexture::render` to blit the
/// latest `SharedGpuFrame` slot directly into GPUI's dynamic texture on the shared `wgpu::Queue`.
#[derive(Clone)]
pub struct GpuBlitter {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    bgl: Arc<wgpu::BindGroupLayout>,
    pipeline: Arc<wgpu::RenderPipeline>,
    sampler: Arc<wgpu::Sampler>,
    uniform_buf: Arc<wgpu::Buffer>,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlitParamsRaw {
    mirror_horizontal: u32,
    split_compare: u32,
    split_pos: f32,
    swap_rb: u32,
    uv_scale_x: f32,
    uv_scale_y: f32,
    zebra_enabled: u32,
    time_s: f32,
}

fn cover_crop_uv_scale(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (f32, f32) {
    let src_ar = (src_w.max(1) as f32) / (src_h.max(1) as f32);
    let dst_ar = (dst_w.max(1) as f32) / (dst_h.max(1) as f32);
    if (src_ar - dst_ar).abs() < 0.005 {
        (1.0, 1.0)
    } else if src_ar > dst_ar {
        ((dst_ar / src_ar).clamp(0.05, 1.0), 1.0)
    } else {
        (1.0, (src_ar / dst_ar).clamp(0.05, 1.0))
    }
}

impl GpuBlitter {
    pub fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        target_format: wgpu::TextureFormat,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lecam_ui_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lecam_ui_blit_bgl"),
            entries: &[
                tex_bgl_entry(0, wgpu::TextureViewDimension::D2),
                tex_bgl_entry(1, wgpu::TextureViewDimension::D2),
                sampler_bgl_entry(2),
                uniform_bgl_entry(3, std::mem::size_of::<BlitParamsRaw>() as u64),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lecam_ui_blit_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = create_fullscreen_pipeline(
            &device,
            "lecam_ui_blit_pipeline",
            &layout,
            &shader,
            "fs_main",
            target_format,
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lecam_ui_blit_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let params = BlitParamsRaw {
            mirror_horizontal: 0,
            split_compare: 0,
            split_pos: 0.5,
            swap_rb: 0,
            uv_scale_x: 1.0,
            uv_scale_y: 1.0,
            zebra_enabled: 0,
            time_s: 0.0,
        };
        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("lecam_ui_blit_uniform"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        Self {
            device,
            queue,
            bgl: Arc::new(bgl),
            pipeline: Arc::new(pipeline),
            sampler: Arc::new(sampler),
            uniform_buf: Arc::new(uniform_buf),
        }
    }

    pub fn device(&self) -> &Arc<wgpu::Device> {
        &self.device
    }

    pub fn blit(&self, src_view: &wgpu::TextureView, dst_view: &wgpu::TextureView) -> Result<()> {
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lecam_ui_blit_bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.uniform_buf.as_entire_binding(),
                },
            ],
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("lecam_ui_blit_encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("lecam_ui_blit_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        Ok(())
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ConvertParamsRaw {
    format_kind: u32,
    width: u32,
    height: u32,
    color_matrix: u32,
    full_range: u32,
    sw_brightness: f32,
    sw_wb_temp_k: f32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct EffectUniformsRaw {
    kind: u32,
    width: f32,
    height: f32,
    time: f32,
    p0: [f32; 4],
    p1: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct UserUniformsRaw {
    width: f32,
    height: f32,
    time: f32,
    _pad: f32,
    p0: [f32; 4],
    p1: [f32; 4],
}

struct CachedPlaneTex {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

struct WorkTargets {
    width: u32,
    height: u32,
    _raw_tex: wgpu::Texture,
    raw_view: wgpu::TextureView,
    _ping_tex: wgpu::Texture,
    ping_view: wgpu::TextureView,
    _pong_tex: wgpu::Texture,
    pong_view: wgpu::TextureView,
    result_ring: Vec<(Arc<wgpu::Texture>, Arc<wgpu::TextureView>)>,
    ring_cursor: usize,
}

struct ReadbackTarget {
    width: u32,
    height: u32,
    padded_bpr: u32,
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    staging: wgpu::Buffer,
}

struct CompiledUserPipeline {
    pipeline: wgpu::RenderPipeline,
}

pub struct GpuProcessor {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    preview_format: wgpu::TextureFormat,
    is_shared: bool,
    start_instant: Instant,
    decoder: MjpegDecoder,

    sampler: wgpu::Sampler,
    dummy_r8_view: wgpu::TextureView,
    dummy_rgba_view: wgpu::TextureView,

    convert_bgl: wgpu::BindGroupLayout,
    convert_pipeline: wgpu::RenderPipeline,
    convert_uniform: wgpu::Buffer,

    effect_bgl: wgpu::BindGroupLayout,
    effect_pipeline: wgpu::RenderPipeline,

    blit_bgl: wgpu::BindGroupLayout,
    blit_result_pipeline: wgpu::RenderPipeline,
    blit_bgra_pipeline: wgpu::RenderPipeline,

    user_bgl: wgpu::BindGroupLayout,
    user_generation: u64,
    user_pipelines: HashMap<String, CompiledUserPipeline>,

    lut_teal: (wgpu::TextureView, u32),
    lut_warm: (wgpu::TextureView, u32),
    custom_lut_cache: Option<(String, wgpu::TextureView, u32)>,
    overlay_cache: HashMap<String, (Option<std::time::SystemTime>, wgpu::TextureView, u32, u32)>,
    ai_matte_tex: Option<CachedPlaneTex>,
    ai_matte_seq: u64,

    planes: [Option<CachedPlaneTex>; 3],
    rgb_scratch: Vec<u8>,
    targets: Option<WorkTargets>,
    full_readback: Option<ReadbackTarget>,
    sink_readback: Option<ReadbackTarget>,
    assist_readback: Option<ReadbackTarget>,
    ai_readback: Option<ReadbackTarget>,
}

impl GpuProcessor {
    pub fn new(init: GpuInit) -> Result<Self> {
        let (device, queue, preview_format, is_shared) = match init {
            GpuInit::Shared {
                device,
                queue,
                preview_format,
            } => (device, queue, preview_format, true),
            GpuInit::Owned => {
                let (d, q) = pollster::block_on(create_headless_device())?;
                (
                    Arc::new(d),
                    Arc::new(q),
                    wgpu::TextureFormat::Bgra8Unorm,
                    false,
                )
            }
        };

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lecam_linear_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let dummy_r8 = create_2d_texture(
            &device,
            "lecam_dummy_r8",
            2,
            2,
            wgpu::TextureFormat::R8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_r8,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[128u8; 4],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(2),
                rows_per_image: Some(2),
            },
            wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 1,
            },
        );
        let dummy_r8_view = dummy_r8.create_view(&wgpu::TextureViewDescriptor::default());

        let dummy_rgba = create_2d_texture(
            &device,
            "lecam_dummy_rgba",
            1,
            1,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_rgba,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[0u8, 0, 0, 0],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy_rgba_view = dummy_rgba.create_view(&wgpu::TextureViewDescriptor::default());

        // Convert pipeline
        let convert_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lecam_convert_shader"),
            source: wgpu::ShaderSource::Wgsl(CONVERT_WGSL.into()),
        });
        let convert_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lecam_convert_bgl"),
            entries: &[
                tex_bgl_entry(0, wgpu::TextureViewDimension::D2),
                tex_bgl_entry(1, wgpu::TextureViewDimension::D2),
                tex_bgl_entry(2, wgpu::TextureViewDimension::D2),
                sampler_bgl_entry(3),
                uniform_bgl_entry(4, std::mem::size_of::<ConvertParamsRaw>() as u64),
            ],
        });
        let convert_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lecam_convert_layout"),
            bind_group_layouts: &[Some(&convert_bgl)],
            immediate_size: 0,
        });
        let convert_pipeline = create_fullscreen_pipeline(
            &device,
            "lecam_convert_pipeline",
            &convert_layout,
            &convert_shader,
            "fs_main",
            WORK_FORMAT,
        );
        let convert_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lecam_convert_uniform"),
            size: std::mem::size_of::<ConvertParamsRaw>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // Built-in effects pipeline
        let effect_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lecam_effects_shader"),
            source: wgpu::ShaderSource::Wgsl(EFFECTS_WGSL.into()),
        });
        let effect_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lecam_effects_bgl"),
            entries: &[
                tex_bgl_entry(0, wgpu::TextureViewDimension::D2),
                tex_bgl_entry(1, wgpu::TextureViewDimension::D3),
                sampler_bgl_entry(2),
                uniform_bgl_entry(3, std::mem::size_of::<EffectUniformsRaw>() as u64),
                tex_bgl_entry(4, wgpu::TextureViewDimension::D2),
                tex_bgl_entry(5, wgpu::TextureViewDimension::D2),
            ],
        });
        let effect_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lecam_effects_layout"),
            bind_group_layouts: &[Some(&effect_bgl)],
            immediate_size: 0,
        });
        let effect_pipeline = create_fullscreen_pipeline(
            &device,
            "lecam_effects_pipeline",
            &effect_layout,
            &effect_shader,
            "fs_main",
            WORK_FORMAT,
        );

        // Blit pipelines (result ring format + BGRA8 readback format)
        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lecam_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });
        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lecam_blit_bgl"),
            entries: &[
                tex_bgl_entry(0, wgpu::TextureViewDimension::D2),
                tex_bgl_entry(1, wgpu::TextureViewDimension::D2),
                sampler_bgl_entry(2),
                uniform_bgl_entry(3, std::mem::size_of::<BlitParamsRaw>() as u64),
            ],
        });
        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lecam_blit_layout"),
            bind_group_layouts: &[Some(&blit_bgl)],
            immediate_size: 0,
        });
        let blit_result_pipeline = create_fullscreen_pipeline(
            &device,
            "lecam_blit_result_pipeline",
            &blit_layout,
            &blit_shader,
            "fs_main",
            preview_format,
        );
        let blit_bgra_pipeline = create_fullscreen_pipeline(
            &device,
            "lecam_blit_bgra_pipeline",
            &blit_layout,
            &blit_shader,
            "fs_main",
            wgpu::TextureFormat::Bgra8Unorm,
        );

        // Custom user WGSL bind group layout
        let user_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lecam_user_shader_bgl"),
            entries: &[
                tex_bgl_entry(0, wgpu::TextureViewDimension::D2),
                sampler_bgl_entry(1),
                uniform_bgl_entry(2, std::mem::size_of::<UserUniformsRaw>() as u64),
            ],
        });

        let lut_teal = upload_cube_lut(
            &device,
            &queue,
            "lut_teal_orange",
            &CubeLut::preset_teal_orange(17),
        );
        let lut_warm = upload_cube_lut(
            &device,
            &queue,
            "lut_warm_film",
            &CubeLut::preset_warm_film(17),
        );

        Ok(Self {
            device,
            queue,
            preview_format,
            is_shared,
            start_instant: Instant::now(),
            decoder: MjpegDecoder::new(),
            sampler,
            dummy_r8_view,
            dummy_rgba_view,
            convert_bgl,
            convert_pipeline,
            convert_uniform,
            effect_bgl,
            effect_pipeline,
            blit_bgl,
            blit_result_pipeline,
            blit_bgra_pipeline,
            user_bgl,
            user_generation: 0,
            user_pipelines: HashMap::new(),
            lut_teal,
            lut_warm,
            custom_lut_cache: None,
            overlay_cache: HashMap::new(),
            ai_matte_tex: None,
            ai_matte_seq: 0,
            planes: [None, None, None],
            rgb_scratch: Vec::new(),
            targets: None,
            full_readback: None,
            sink_readback: None,
            assist_readback: None,
            ai_readback: None,
        })
    }

    /// Uploads a `width × height` `R8Unorm` AI foreground matte texture when `seq` advances.
    pub fn upload_ai_matte(&mut self, width: u32, height: u32, data: &[u8], seq: u64) {
        if width == 0 || height == 0 || data.len() < (width as usize) * (height as usize) {
            return;
        }
        if self.ai_matte_tex.is_some() && self.ai_matte_seq == seq {
            return;
        }
        let needs_alloc = self
            .ai_matte_tex
            .as_ref()
            .is_none_or(|t| t.width != width || t.height != height);
        if needs_alloc {
            let tex = create_2d_texture(
                &self.device,
                "lecam_ai_matte_r8",
                width,
                height,
                wgpu::TextureFormat::R8Unorm,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            );
            let view = tex.create_view(&Default::default());
            self.ai_matte_tex = Some(CachedPlaneTex {
                tex,
                view,
                width,
                height,
                format: wgpu::TextureFormat::R8Unorm,
            });
        }
        if let Some(cached) = &self.ai_matte_tex {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &cached.tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &data[..(width as usize) * (height as usize)],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(width),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
            self.ai_matte_seq = seq;
        }
    }

    /// Releases the AI matte GPU texture and AI readback buffer when AI features are disabled.
    pub fn clear_ai_resources(&mut self) {
        self.ai_matte_tex = None;
        self.ai_matte_seq = 0;
        self.ai_readback = None;
    }

    pub fn is_shared_zero_copy(&self) -> bool {
        self.is_shared
    }

    pub fn create_ui_blitter(&self) -> GpuBlitter {
        GpuBlitter::new(
            Arc::clone(&self.device),
            Arc::clone(&self.queue),
            self.preview_format,
        )
    }

    pub fn sync_user_shaders(&mut self, generation: u64, parsed: &[ParsedUserShader]) {
        if self.user_generation == generation {
            return;
        }
        self.user_generation = generation;
        self.user_pipelines.clear();

        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("lecam_user_pipeline_layout"),
                bind_group_layouts: &[Some(&self.user_bgl)],
                immediate_size: 0,
            });

        for shader in parsed {
            if shader.meta.compile_error.is_some() {
                continue;
            }
            let entry = if shader.full_wgsl.contains("fn fs_user") {
                "fs_user"
            } else {
                "fs_main"
            };
            let module = self
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some(&shader.meta.id),
                    source: wgpu::ShaderSource::Wgsl(shader.full_wgsl.as_str().into()),
                });
            let pipeline = create_fullscreen_pipeline(
                &self.device,
                &shader.meta.id,
                &layout,
                &module,
                entry,
                WORK_FORMAT,
            );
            self.user_pipelines
                .insert(shader.meta.id.clone(), CompiledUserPipeline { pipeline });
        }
    }

    pub fn process(&mut self, req: ProcessRequest<'_>) -> Result<ProcessOutput> {
        let t_dec = Instant::now();
        let (width, height, format_kind, full_range_override) =
            self.upload_source_planes(req.frame)?;
        let decode_ms = t_dec.elapsed().as_secs_f32() * 1000.0;

        let t_gpu = Instant::now();
        self.ensure_work_targets(width, height);

        let is_bt709 = u32::from(req.frame.format.colorspace.effective_is_bt709(height));
        let is_full = u32::from(full_range_override.unwrap_or_else(|| {
            req.frame
                .format
                .colorspace
                .effective_is_full_range(req.frame.format.fourcc)
        }));

        let convert_params = ConvertParamsRaw {
            format_kind,
            width,
            height,
            color_matrix: is_bt709,
            full_range: is_full,
            sw_brightness: (req.sw_controls.brightness_pct as f32) / 200.0,
            sw_wb_temp_k: req.sw_controls.wb_temp_k as f32,
            _pad: 0,
        };
        self.queue.write_buffer(
            &self.convert_uniform,
            0,
            bytemuck::bytes_of(&convert_params),
        );

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("lecam_frame_encoder"),
            });

        // 1. Convert source planes -> raw_tex
        {
            let p0 = &self.planes[0].as_ref().expect("plane0").view;
            let p1 = self.planes[1]
                .as_ref()
                .map_or(&self.dummy_r8_view, |p| &p.view);
            let p2 = self.planes[2]
                .as_ref()
                .map_or(&self.dummy_r8_view, |p| &p.view);
            let targets = self.targets.as_ref().expect("work targets");

            let convert_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lecam_convert_bg"),
                layout: &self.convert_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(p0),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(p1),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(p2),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: self.convert_uniform.as_entire_binding(),
                    },
                ],
            });
            run_pass(
                &mut encoder,
                "lecam_convert_pass",
                &targets.raw_view,
                &self.convert_pipeline,
                &convert_bg,
            );
        }

        // Pre-load any custom .cube LUT or PNG/WebP overlays referenced by active nodes before borrowing `self.targets`
        let mut active_overlay_paths: HashSet<String> = HashSet::new();
        for node in &req.effects.nodes {
            if !node.enabled {
                continue;
            }
            if node.effect_id == "lut_3d"
                && node.params.get("preset").and_then(|v| v.as_choice()) == Some(2)
                && let Some(path) = node.params.get("cube_path").and_then(|v| v.as_path())
                && !path.is_empty()
            {
                self.ensure_custom_lut(path);
            } else if matches!(
                node.effect_id.as_str(),
                "watermark" | "frame_overlay" | "image_overlay"
            ) && let Some(path) = node.params.get("image_path").and_then(|v| v.as_path())
                && !path.is_empty()
            {
                active_overlay_paths.insert(path.to_owned());
                self.ensure_custom_overlay(path);
            } else if node.effect_id == "background_matte"
                && node.params.get("mode").and_then(|v| v.as_choice()) == Some(1)
                && let Some(path) = node.params.get("bg_image_path").and_then(|v| v.as_path())
                && !path.is_empty()
            {
                active_overlay_paths.insert(path.to_owned());
                self.ensure_custom_overlay(path);
            }
        }
        self.overlay_cache
            .retain(|k, _| active_overlay_paths.contains(k));

        // 2. Effect chain ping-pong (plus software digital PTZ and Smart Auto-Framing PTZ)
        // Notice: `auto_frame_ptz` is scheduled BEFORE screen-anchored overlays (`watermark`,
        // `frame_overlay`) and AFTER `background_matte` so the segmentation mask aligns 1:1
        // with `raw_view` while watermarks remain pinned cleanly to frame corners!
        let time_s = self.start_instant.elapsed().as_secs_f32();
        let mut active_passes: Vec<ActivePass<'_>> = Vec::new();
        if req.sw_controls.has_geometry() {
            active_passes.push(ActivePass::SwPtz(req.sw_controls));
        }
        let mut auto_ptz_pending = req
            .auto_frame_ptz
            .filter(|(z, p, t)| *z > 1.005 || p.abs() > 0.002 || t.abs() > 0.002);
        for node in &req.effects.nodes {
            if !node.enabled {
                continue;
            }
            if matches!(
                node.effect_id.as_str(),
                "watermark" | "frame_overlay" | "image_overlay"
            ) && let Some((z, p, t)) = auto_ptz_pending.take()
            {
                active_passes.push(ActivePass::AutoPtz(z, p, t));
            }
            active_passes.push(ActivePass::Node(node));
        }
        if let Some((z, p, t)) = auto_ptz_pending.take() {
            active_passes.push(ActivePass::AutoPtz(z, p, t));
        }

        // cur_idx: 0 = raw_view, 1 = ping_view, 2 = pong_view
        let mut cur_idx = 0usize;
        for pass_spec in active_passes {
            let dst_idx = if cur_idx == 1 { 2 } else { 1 };
            let targets = self.targets.as_ref().expect("targets");
            let src_view = match cur_idx {
                0 => &targets.raw_view,
                1 => &targets.ping_view,
                _ => &targets.pong_view,
            };
            let dst_view = if dst_idx == 1 {
                &targets.ping_view
            } else {
                &targets.pong_view
            };

            match pass_spec {
                ActivePass::SwPtz(sw) => {
                    let uni = EffectUniformsRaw {
                        kind: 10,
                        width: width as f32,
                        height: height as f32,
                        time: time_s,
                        p0: [
                            (sw.zoom_pct as f32 / 100.0).max(1.0),
                            (sw.pan_pct as f32 / 100.0).clamp(-1.0, 1.0),
                            (sw.tilt_pct as f32 / 100.0).clamp(-1.0, 1.0),
                            0.0,
                        ],
                        p1: [0.0; 4],
                    };
                    self.encode_builtin_effect(
                        &mut encoder,
                        src_view,
                        dst_view,
                        &self.lut_teal.0,
                        &self.dummy_rgba_view,
                        &uni,
                    );
                    cur_idx = dst_idx;
                }
                ActivePass::AutoPtz(zoom, pan, tilt) => {
                    let uni = EffectUniformsRaw {
                        kind: 10,
                        width: width as f32,
                        height: height as f32,
                        time: time_s,
                        p0: [
                            zoom.max(1.0),
                            pan.clamp(-1.0, 1.0),
                            tilt.clamp(-1.0, 1.0),
                            0.0,
                        ],
                        p1: [0.0; 4],
                    };
                    self.encode_builtin_effect(
                        &mut encoder,
                        src_view,
                        dst_view,
                        &self.lut_teal.0,
                        &self.dummy_rgba_view,
                        &uni,
                    );
                    cur_idx = dst_idx;
                }
                ActivePass::Node(node) => {
                    if node.effect_id.starts_with("user:") {
                        if let Some(compiled) = self.user_pipelines.get(&node.effect_id) {
                            let uni = build_user_uniforms(node, width, height, time_s);
                            let ubuf =
                                self.device
                                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                                        label: Some("lecam_user_uniform"),
                                        contents: bytemuck::bytes_of(&uni),
                                        usage: wgpu::BufferUsages::UNIFORM,
                                    });
                            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                                label: Some("lecam_user_bg"),
                                layout: &self.user_bgl,
                                entries: &[
                                    wgpu::BindGroupEntry {
                                        binding: 0,
                                        resource: wgpu::BindingResource::TextureView(src_view),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 1,
                                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                                    },
                                    wgpu::BindGroupEntry {
                                        binding: 2,
                                        resource: ubuf.as_entire_binding(),
                                    },
                                ],
                            });
                            run_pass(
                                &mut encoder,
                                "lecam_user_effect_pass",
                                dst_view,
                                &compiled.pipeline,
                                &bg,
                            );
                            cur_idx = dst_idx;
                        }
                    } else if let Some((uni, lut_view, overlay_view)) =
                        self.build_builtin_uniforms(node, width, height, time_s)
                    {
                        self.encode_builtin_effect(
                            &mut encoder,
                            src_view,
                            dst_view,
                            lut_view,
                            overlay_view,
                            &uni,
                        );
                        cur_idx = dst_idx;
                    }
                }
            }
        }

        // 3. Final blit (mirror + A/B split compare) into next result ring slot
        let shared_preview = {
            let targets = self.targets.as_mut().expect("targets");
            let slot_idx = targets.ring_cursor;
            targets.ring_cursor = (targets.ring_cursor + 1) % RESULT_RING_SLOTS;
            let (slot_tex, slot_view) = targets.result_ring[slot_idx].clone();
            let final_src = match cur_idx {
                0 => &targets.raw_view,
                1 => &targets.ping_view,
                _ => &targets.pong_view,
            };

            let blit_params = BlitParamsRaw {
                mirror_horizontal: u32::from(req.effects.mirror_horizontal),
                split_compare: u32::from(req.effects.split_compare),
                split_pos: req.effects.split_pos.clamp(0.05, 0.95),
                swap_rb: 0,
                uv_scale_x: 1.0,
                uv_scale_y: 1.0,
                zebra_enabled: u32::from(req.zebra_enabled),
                time_s,
            };
            let blit_ubuf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("lecam_blit_uniform"),
                    contents: bytemuck::bytes_of(&blit_params),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let blit_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lecam_final_blit_bg"),
                layout: &self.blit_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(final_src),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&targets.raw_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: blit_ubuf.as_entire_binding(),
                    },
                ],
            });
            run_pass(
                &mut encoder,
                "lecam_result_slot_pass",
                &slot_view,
                &self.blit_result_pipeline,
                &blit_bg,
            );

            SharedGpuFrame {
                texture: slot_tex,
                view: slot_view,
                width,
                height,
                format: self.preview_format,
                seq: req.frame.seq,
            }
        };

        // 4. Optional CPU readbacks (only when snapshots, CPU preview fallback, recorder, or vcam active!)
        // Notice: recorder / vcam / snapshots do NOT render the A/B UI divider line (`split_compare: 0`).
        if req.readback_bgra {
            ensure_readback_target(&self.device, &mut self.full_readback, width, height);
            let rb = self.full_readback.as_ref().expect("full_readback");
            let targets = self.targets.as_ref().expect("targets");
            let final_src = match cur_idx {
                0 => &targets.raw_view,
                1 => &targets.ping_view,
                _ => &targets.pong_view,
            };
            self.encode_bgra_readback(
                &mut encoder,
                final_src,
                &targets.raw_view,
                (width, height),
                rb,
                req.effects.mirror_horizontal,
                false,
                req.readback_bgra_preview_overlays && req.effects.split_compare,
                req.effects.split_pos,
                req.readback_bgra_preview_overlays && req.zebra_enabled,
            );
        }

        if let Some((sw, sh)) = req.readback_sink_size {
            let sw = sw.max(2);
            let sh = sh.max(2);
            ensure_readback_target(&self.device, &mut self.sink_readback, sw, sh);
            let rb = self.sink_readback.as_ref().expect("sink_readback");
            let targets = self.targets.as_ref().expect("targets");
            let final_src = match cur_idx {
                0 => &targets.raw_view,
                1 => &targets.ping_view,
                _ => &targets.pong_view,
            };
            self.encode_bgra_readback(
                &mut encoder,
                final_src,
                &targets.raw_view,
                (width, height),
                rb,
                req.effects.mirror_horizontal,
                true,
                false,
                0.5,
                false,
            );
        }

        if req.readback_assist {
            ensure_readback_target(&self.device, &mut self.assist_readback, 64, 36);
            let rb = self.assist_readback.as_ref().expect("assist_readback");
            let targets = self.targets.as_ref().expect("targets");
            let final_src = match cur_idx {
                0 => &targets.raw_view,
                1 => &targets.ping_view,
                _ => &targets.pong_view,
            };
            self.encode_bgra_readback(
                &mut encoder,
                final_src,
                &targets.raw_view,
                (width, height),
                rb,
                false,
                false,
                false,
                0.5,
                false,
            );
        }

        if let Some((ai_w, ai_h)) = req.readback_ai_size {
            let ai_w = ai_w.max(32);
            let ai_h = ai_h.max(32);
            ensure_readback_target(&self.device, &mut self.ai_readback, ai_w, ai_h);
            let rb = self.ai_readback.as_ref().expect("ai_readback");
            let targets = self.targets.as_ref().expect("targets");
            // Feed full uncropped `raw_view` (cover_crop = false!) so portrait phones and
            // arbitrary aspect ratios never get center-cropped before segmentation / face tracking.
            self.encode_bgra_readback(
                &mut encoder,
                &targets.raw_view,
                &targets.raw_view,
                (width, height),
                rb,
                false,
                false,
                false,
                0.5,
                false,
            );
        }

        let sub_idx = self.queue.submit(std::iter::once(encoder.finish()));
        let gpu_ms = t_gpu.elapsed().as_secs_f32() * 1000.0;

        let t_rb = Instant::now();
        let mut pending_sub = sub_idx;
        let bgra_full = if req.readback_bgra {
            Some(map_and_unpack_readback(
                &self.device,
                pending_sub.take(),
                self.full_readback.as_ref().expect("full_readback"),
            )?)
        } else {
            None
        };
        let bgra_sink = if req.readback_sink_size.is_some() {
            Some(map_and_unpack_readback(
                &self.device,
                pending_sub.take(),
                self.sink_readback.as_ref().expect("sink_readback"),
            )?)
        } else {
            None
        };
        let bgra_assist = if req.readback_assist {
            Some(
                map_and_unpack_readback(
                    &self.device,
                    pending_sub.take(),
                    self.assist_readback.as_ref().expect("assist_readback"),
                )?
                .2,
            )
        } else {
            None
        };
        let bgra_ai = if req.readback_ai_size.is_some() {
            Some(map_and_unpack_readback(
                &self.device,
                pending_sub.take(),
                self.ai_readback.as_ref().expect("ai_readback"),
            )?)
        } else {
            None
        };
        let readback_ms = t_rb.elapsed().as_secs_f32() * 1000.0;

        Ok(ProcessOutput {
            shared_preview,
            bgra_full,
            bgra_sink,
            bgra_assist,
            bgra_ai,
            decode_ms,
            gpu_ms,
            readback_ms,
        })
    }

    /// Renders a compact off-screen PNG swatch for a preset's effect chain (`128x72` default).
    pub fn render_preset_swatch_png(
        &mut self,
        frame: &Frame,
        effects: &EffectChainSpec,
        sw_controls: SoftwareControls,
        w: u32,
        h: u32,
    ) -> Result<Vec<u8>> {
        let mut clean_fx = effects.clone();
        clean_fx.split_compare = false;
        let out = self.process(ProcessRequest {
            frame,
            effects: &clean_fx,
            sw_controls,
            auto_frame_ptz: None,
            zebra_enabled: false,
            readback_bgra: false,
            readback_bgra_preview_overlays: false,
            readback_sink_size: Some((w.max(16) & !1, h.max(16) & !1)),
            readback_assist: false,
            readback_ai_size: None,
        })?;
        let (sw, sh, bgra) = out
            .bgra_sink
            .ok_or_else(|| anyhow::anyhow!("missing swatch readback"))?;
        encode_bgra_png(&bgra, sw, sh)
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_bgra_readback(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        src_view: &wgpu::TextureView,
        raw_view: &wgpu::TextureView,
        src_size: (u32, u32),
        rb: &ReadbackTarget,
        mirror_h: bool,
        cover_crop: bool,
        split_compare: bool,
        split_pos: f32,
        zebra_enabled: bool,
    ) {
        let (uv_scale_x, uv_scale_y) = if cover_crop {
            cover_crop_uv_scale(src_size.0, src_size.1, rb.width, rb.height)
        } else {
            (1.0, 1.0)
        };
        let blit_params = BlitParamsRaw {
            mirror_horizontal: u32::from(mirror_h),
            split_compare: u32::from(split_compare),
            split_pos: split_pos.clamp(0.05, 0.95),
            swap_rb: 0,
            uv_scale_x,
            uv_scale_y,
            zebra_enabled: u32::from(zebra_enabled),
            time_s: self.start_instant.elapsed().as_secs_f32(),
        };
        let blit_ubuf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("lecam_rb_blit_uniform"),
                contents: bytemuck::bytes_of(&blit_params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lecam_rb_blit_bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(raw_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: blit_ubuf.as_entire_binding(),
                },
            ],
        });
        run_pass(
            encoder,
            "lecam_rb_blit_pass",
            &rb.view,
            &self.blit_bgra_pipeline,
            &bg,
        );
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &rb.tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &rb.staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(rb.padded_bpr),
                    rows_per_image: Some(rb.height),
                },
            },
            wgpu::Extent3d {
                width: rb.width,
                height: rb.height,
                depth_or_array_layers: 1,
            },
        );
    }

    fn encode_builtin_effect(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        src_view: &wgpu::TextureView,
        dst_view: &wgpu::TextureView,
        lut_view: &wgpu::TextureView,
        overlay_view: &wgpu::TextureView,
        uni: &EffectUniformsRaw,
    ) {
        let ubuf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("lecam_effect_uniform"),
                contents: bytemuck::bytes_of(uni),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let mask_view = self
            .ai_matte_tex
            .as_ref()
            .map_or(&self.dummy_r8_view, |m| &m.view);
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lecam_effect_bg"),
            layout: &self.effect_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(lut_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: ubuf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(overlay_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(mask_view),
                },
            ],
        });
        run_pass(
            encoder,
            "lecam_builtin_effect_pass",
            dst_view,
            &self.effect_pipeline,
            &bg,
        );
    }

    fn build_builtin_uniforms(
        &self,
        node: &EffectNodeSpec,
        width: u32,
        height: u32,
        time: f32,
    ) -> Option<(EffectUniformsRaw, &wgpu::TextureView, &wgpu::TextureView)> {
        let f = |key: &str, def: f32| node.params.get(key).and_then(|v| v.as_f32()).unwrap_or(def);
        let mut p1 = [0.0f32; 4];
        let mut lut_view = &self.lut_teal.0;
        let mut overlay_view = &self.dummy_rgba_view;

        let (kind, p0) = match node.effect_id.as_str() {
            "color_grade" => {
                p1 = [f("temperature", 0.0), f("tint", 0.0), f("gamma", 1.0), 0.0];
                (
                    1,
                    [
                        f("exposure", 0.0),
                        f("contrast", 1.0),
                        f("saturation", 1.0),
                        f("brightness", 0.0),
                    ],
                )
            }
            "tone_curves" => (
                2,
                [
                    f("shadows", 0.0),
                    f("midtones", 0.0),
                    f("highlights", 0.0),
                    f("s_contrast", 0.25),
                ],
            ),
            "lut_3d" => {
                let preset = node
                    .params
                    .get("preset")
                    .and_then(|v| v.as_choice())
                    .unwrap_or(0);
                let sz = match preset {
                    1 => {
                        lut_view = &self.lut_warm.0;
                        self.lut_warm.1
                    }
                    2 => {
                        if let Some((_, view, sz)) = &self.custom_lut_cache {
                            lut_view = view;
                            *sz
                        } else {
                            self.lut_teal.1
                        }
                    }
                    _ => self.lut_teal.1,
                };
                (3, [f("strength", 0.85), sz as f32, 0.0, 0.0])
            }
            "monochrome" => (4, [f("style", 0.0), f("strength", 1.0), 0.0, 0.0]),
            "sharpen" => (5, [f("amount", 0.8), f("radius", 1.0), 0.0, 0.0]),
            "denoise" => (
                6,
                [f("strength", 0.65), f("edge_threshold", 0.10), 0.0, 0.0],
            ),
            "blur" => (7, [f("radius", 2.0), 0.0, 0.0, 0.0]),
            "vignette" => (8, [f("intensity", 0.45), f("softness", 0.55), 0.0, 0.0]),
            "film_grain" => (9, [f("amount", 0.25), 0.0, 0.0, 0.0]),
            "geometry_ptz" => {
                p1 = [f("mirror_h", 0.0), f("flip_v", 0.0), 0.0, 0.0];
                (
                    10,
                    [
                        f("zoom", 1.0),
                        f("pan", 0.0),
                        f("tilt", 0.0),
                        f("rotate", 0.0),
                    ],
                )
            }
            "pixelate" => (11, [f("block_size", 10.0), 0.0, 0.0, 0.0]),
            "edge_detect" => (12, [f("strength", 2.0), f("mix_original", 0.2), 0.0, 0.0]),
            "crt_scanlines" => (
                13,
                [
                    f("curvature", 0.35),
                    f("scanlines", 0.55),
                    f("chroma_shift", 0.6),
                    0.0,
                ],
            ),
            "chroma_key" => (
                14,
                [
                    f("key_hue", 0.33),
                    f("similarity", 0.22),
                    f("smoothness", 0.08),
                    0.0,
                ],
            ),
            "watermark" | "frame_overlay" | "image_overlay" => {
                let path = node
                    .params
                    .get("image_path")
                    .and_then(|v| v.as_path())
                    .unwrap_or("");
                let (ov_ar, has_ov) = if !path.is_empty()
                    && let Some((_, view, ow, oh)) = self.overlay_cache.get(path)
                {
                    overlay_view = view;
                    ((*ow as f32) / (*oh as f32).max(1.0), 1.0)
                } else {
                    (1.0, 0.0)
                };
                let frame_ar = (width as f32) / (height.max(1) as f32);
                let (mode, default_opacity) = match node.effect_id.as_str() {
                    "watermark" => (0.0, 0.90),
                    "frame_overlay" => (1.0, 1.0),
                    _ => (f("mode", 0.0), 0.90),
                };
                p1 = [f("opacity", default_opacity), ov_ar, frame_ar, has_ov];
                (
                    15,
                    [mode, f("corner", 0.0), f("scale", 0.20), f("margin", 0.03)],
                )
            }
            "background_matte" => {
                let mode = f("mode", 0.0);
                let has_mask = if self.ai_matte_tex.is_some() {
                    1.0
                } else {
                    0.0
                };
                let bg_path = node
                    .params
                    .get("bg_image_path")
                    .and_then(|v| v.as_path())
                    .unwrap_or("");
                let (bg_ar, has_bg) = if !bg_path.is_empty()
                    && let Some((_, view, bw, bh)) = self.overlay_cache.get(bg_path)
                {
                    overlay_view = view;
                    ((*bw as f32) / (*bh as f32).max(1.0), 1.0)
                } else {
                    (1.0, 0.0)
                };
                let frame_ar = (width as f32) / (height.max(1) as f32);
                p1 = [has_mask, has_bg, bg_ar, frame_ar];
                (
                    16,
                    [
                        mode,
                        f("blur_radius", 8.0),
                        f("edge_feather", 0.20),
                        f("threshold", 0.50),
                    ],
                )
            }
            _ => return None,
        };

        Some((
            EffectUniformsRaw {
                kind,
                width: width as f32,
                height: height as f32,
                time,
                p0,
                p1,
            },
            lut_view,
            overlay_view,
        ))
    }

    fn ensure_custom_overlay(&mut self, path: &str) {
        let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
        if self
            .overlay_cache
            .get(path)
            .is_some_and(|(cached_mt, _, _, _)| *cached_mt == mtime)
        {
            return;
        }
        let decoded = match image::ImageReader::open(path)
            .and_then(|r| r.with_guessed_format())
            .map(|mut r| {
                r.no_limits();
                r
            }) {
            Ok(reader) => match reader.decode() {
                Ok(img) => img,
                Err(err) => {
                    tracing::warn!("Failed decoding overlay/background image '{path}': {err}");
                    return;
                }
            },
            Err(err) => {
                tracing::warn!("Failed opening overlay/background image '{path}': {err}");
                return;
            }
        };

        // Clamp huge 4K/8K wallpapers down to <= 2048px so GPU texture upload always succeeds
        // cleanly and stays light on VRAM across all Vulkan/OpenGL adapters.
        let max_dim = self.device.limits().max_texture_dimension_2d.min(2048);
        let img = if decoded.width() > max_dim || decoded.height() > max_dim {
            decoded.resize(max_dim, max_dim, image::imageops::FilterType::Triangle)
        } else {
            decoded
        };
        let rgba = img.to_rgba8();
        let (ow, oh) = rgba.dimensions();
        if ow == 0 || oh == 0 {
            return;
        }
        let tex = create_2d_texture(
            &self.device,
            "lecam_custom_overlay",
            ow,
            oh,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba.as_raw(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ow * 4),
                rows_per_image: Some(oh),
            },
            wgpu::Extent3d {
                width: ow,
                height: oh,
                depth_or_array_layers: 1,
            },
        );
        let view = tex.create_view(&Default::default());
        self.overlay_cache
            .insert(path.to_owned(), (mtime, view, ow, oh));
    }

    fn ensure_custom_lut(&mut self, path: &str) {
        if self
            .custom_lut_cache
            .as_ref()
            .is_some_and(|(cached_path, _, _)| cached_path == path)
        {
            return;
        }
        if let Ok(raw) = fs::read_to_string(path)
            && let Ok(lut) = parse_cube_lut(&raw)
        {
            let (view, sz) = upload_cube_lut(&self.device, &self.queue, "custom_cube_lut", &lut);
            self.custom_lut_cache = Some((path.to_owned(), view, sz));
        }
    }

    fn ensure_work_targets(&mut self, width: u32, height: u32) {
        if self
            .targets
            .as_ref()
            .is_some_and(|t| t.width == width && t.height == height)
        {
            return;
        }
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let raw_tex = create_2d_texture(
            &self.device,
            "lecam_raw_rgba",
            width,
            height,
            WORK_FORMAT,
            usage,
        );
        let raw_view = raw_tex.create_view(&Default::default());
        let ping_tex = create_2d_texture(
            &self.device,
            "lecam_ping_rgba",
            width,
            height,
            WORK_FORMAT,
            usage,
        );
        let ping_view = ping_tex.create_view(&Default::default());
        let pong_tex = create_2d_texture(
            &self.device,
            "lecam_pong_rgba",
            width,
            height,
            WORK_FORMAT,
            usage,
        );
        let pong_view = pong_tex.create_view(&Default::default());

        let mut result_ring = Vec::with_capacity(RESULT_RING_SLOTS);
        for i in 0..RESULT_RING_SLOTS {
            let tex = create_2d_texture(
                &self.device,
                &format!("lecam_result_slot_{i}"),
                width,
                height,
                self.preview_format,
                usage,
            );
            let view = tex.create_view(&Default::default());
            result_ring.push((Arc::new(tex), Arc::new(view)));
        }

        self.targets = Some(WorkTargets {
            width,
            height,
            _raw_tex: raw_tex,
            raw_view,
            _ping_tex: ping_tex,
            ping_view,
            _pong_tex: pong_tex,
            pong_view,
            result_ring,
            ring_cursor: 0,
        });
    }

    fn ensure_plane(
        &mut self,
        slot: usize,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> &wgpu::Texture {
        let needs_alloc = self.planes[slot]
            .as_ref()
            .is_none_or(|p| p.width != width || p.height != height || p.format != format);
        if needs_alloc {
            let tex = create_2d_texture(
                &self.device,
                &format!("lecam_src_plane_{slot}"),
                width,
                height,
                format,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            );
            let view = tex.create_view(&Default::default());
            self.planes[slot] = Some(CachedPlaneTex {
                tex,
                view,
                width,
                height,
                format,
            });
        }
        &self.planes[slot].as_ref().expect("plane allocated").tex
    }

    fn write_plane(
        &mut self,
        slot: usize,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        data: &[u8],
        bytes_per_row: u32,
    ) {
        let tex = self.ensure_plane(slot, width, height, format).clone();
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Uploads `Frame` planes to GPU textures and returns `(width, height, format_kind, full_range_override)`.
    fn upload_source_planes(&mut self, frame: &Frame) -> Result<(u32, u32, u32, Option<bool>)> {
        let w = frame.format.width;
        let h = frame.format.height;

        match frame.format.fourcc {
            PixelFormat::Mjpeg => {
                #[cfg(feature = "turbojpeg")]
                {
                    let mut decoder = std::mem::take(&mut self.decoder);
                    let res = (|| -> Result<(u32, u32, u32, Option<bool>)> {
                        if let Ok(yuv) = decoder.decode_to_yuv_planes(&frame.data) {
                            // Upload Y plane (width may be padded in y_stride; crop to actual width)
                            self.write_plane(
                                0,
                                yuv.width,
                                yuv.height,
                                wgpu::TextureFormat::R8Unorm,
                                &yuv.y_plane
                                    [..(yuv.y_stride * (yuv.height - 1) + yuv.width) as usize],
                                yuv.y_stride,
                            );
                            if yuv.is_gray {
                                self.planes[1] = None;
                                self.planes[2] = None;
                                return Ok((yuv.width, yuv.height, 7, Some(true)));
                            }
                            let cw = (yuv.uv_stride).min(yuv.width);
                            let ch = yuv.uv_height;
                            self.write_plane(
                                1,
                                cw,
                                ch,
                                wgpu::TextureFormat::R8Unorm,
                                yuv.u_plane,
                                yuv.uv_stride,
                            );
                            self.write_plane(
                                2,
                                cw,
                                ch,
                                wgpu::TextureFormat::R8Unorm,
                                yuv.v_plane,
                                yuv.uv_stride,
                            );
                            return Ok((yuv.width, yuv.height, 5, Some(true)));
                        }
                        let mut bgra = std::mem::take(&mut self.rgb_scratch);
                        let (dw, dh) = decoder.decode_to_bgra(&frame.data, &mut bgra)?;
                        self.write_plane(0, dw, dh, wgpu::TextureFormat::Rgba8Unorm, &bgra, dw * 4);
                        self.rgb_scratch = bgra;
                        self.planes[1] = None;
                        self.planes[2] = None;
                        Ok((dw, dh, 1, Some(true)))
                    })();
                    self.decoder = decoder;
                    res
                }
                #[cfg(not(feature = "turbojpeg"))]
                {
                    let mut decoder = std::mem::take(&mut self.decoder);
                    let mut bgra = std::mem::take(&mut self.rgb_scratch);
                    let res = decoder.decode_to_bgra(&frame.data, &mut bgra);
                    self.decoder = decoder;
                    let (dw, dh) = res?;
                    self.write_plane(0, dw, dh, wgpu::TextureFormat::Rgba8Unorm, &bgra, dw * 4);
                    self.rgb_scratch = bgra;
                    self.planes[1] = None;
                    self.planes[2] = None;
                    Ok((dw, dh, 1, Some(true)))
                }
            }
            PixelFormat::Rgba => {
                let needed = (w * h * 4) as usize;
                if frame.data.len() < needed {
                    bail!("truncated RGBA frame");
                }
                self.write_plane(
                    0,
                    w,
                    h,
                    wgpu::TextureFormat::Rgba8Unorm,
                    &frame.data[..needed],
                    w * 4,
                );
                self.planes[1] = None;
                self.planes[2] = None;
                Ok((w, h, 0, Some(true)))
            }
            PixelFormat::Bgra => {
                let needed = (w * h * 4) as usize;
                if frame.data.len() < needed {
                    bail!("truncated BGRA frame");
                }
                self.write_plane(
                    0,
                    w,
                    h,
                    wgpu::TextureFormat::Rgba8Unorm,
                    &frame.data[..needed],
                    w * 4,
                );
                self.planes[1] = None;
                self.planes[2] = None;
                Ok((w, h, 1, Some(true)))
            }
            PixelFormat::Rgb24 | PixelFormat::Bgr24 => {
                let needed = (w * h * 3) as usize;
                if frame.data.len() < needed {
                    bail!("truncated RGB24/BGR24 frame");
                }
                let is_bgr = frame.format.fourcc == PixelFormat::Bgr24;
                let mut scratch = std::mem::take(&mut self.rgb_scratch);
                scratch.resize((w * h * 4) as usize, 255);
                for (src, dst) in frame.data[..needed]
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(scratch.as_chunks_mut::<4>().0)
                {
                    *dst = [src[0], src[1], src[2], 255];
                }
                self.write_plane(0, w, h, wgpu::TextureFormat::Rgba8Unorm, &scratch, w * 4);
                self.rgb_scratch = scratch;
                self.planes[1] = None;
                self.planes[2] = None;
                Ok((w, h, if is_bgr { 1 } else { 0 }, Some(true)))
            }
            PixelFormat::Yuyv | PixelFormat::Uyvy => {
                let needed = (w * h * 2) as usize;
                if frame.data.len() < needed {
                    bail!("truncated YUYV/UYVY frame");
                }
                let macro_w = (w / 2).max(1);
                self.write_plane(
                    0,
                    macro_w,
                    h,
                    wgpu::TextureFormat::Rgba8Unorm,
                    &frame.data[..needed],
                    macro_w * 4,
                );
                self.planes[1] = None;
                self.planes[2] = None;
                let kind = if frame.format.fourcc == PixelFormat::Yuyv {
                    2
                } else {
                    3
                };
                Ok((w, h, kind, None))
            }
            PixelFormat::Nv12 => {
                let y_len = (w * h) as usize;
                let uv_len = y_len / 2;
                if frame.data.len() < y_len + uv_len {
                    bail!("truncated NV12 frame");
                }
                self.write_plane(
                    0,
                    w,
                    h,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.data[..y_len],
                    w,
                );
                self.write_plane(
                    1,
                    (w / 2).max(1),
                    (h / 2).max(1),
                    wgpu::TextureFormat::Rg8Unorm,
                    &frame.data[y_len..y_len + uv_len],
                    w,
                );
                self.planes[2] = None;
                Ok((w, h, 4, None))
            }
            PixelFormat::Yu12 | PixelFormat::Yv12 => {
                let y_len = (w * h) as usize;
                let cw = (w / 2).max(1);
                let ch = (h / 2).max(1);
                let c_len = (cw * ch) as usize;
                if frame.data.len() < y_len + c_len * 2 {
                    bail!("truncated I420/YV12 frame");
                }
                self.write_plane(
                    0,
                    w,
                    h,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.data[..y_len],
                    w,
                );
                self.write_plane(
                    1,
                    cw,
                    ch,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.data[y_len..y_len + c_len],
                    cw,
                );
                self.write_plane(
                    2,
                    cw,
                    ch,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.data[y_len + c_len..y_len + c_len * 2],
                    cw,
                );
                let kind = if frame.format.fourcc == PixelFormat::Yu12 {
                    5
                } else {
                    6
                };
                Ok((w, h, kind, None))
            }
            PixelFormat::Grey => {
                let needed = (w * h) as usize;
                if frame.data.len() < needed {
                    bail!("truncated GREY frame");
                }
                self.write_plane(
                    0,
                    w,
                    h,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.data[..needed],
                    w,
                );
                self.planes[1] = None;
                self.planes[2] = None;
                Ok((w, h, 7, Some(true)))
            }
            other => bail!("unsupported GPU pixel format {other}"),
        }
    }
}

enum ActivePass<'a> {
    SwPtz(SoftwareControls),
    AutoPtz(f32, f32, f32),
    Node(&'a EffectNodeSpec),
}

fn build_user_uniforms(
    node: &EffectNodeSpec,
    width: u32,
    height: u32,
    time: f32,
) -> UserUniformsRaw {
    let mut flat = [0.0f32; 8];
    for (idx, val) in node.params.values().take(8).enumerate() {
        flat[idx] = val.as_f32().unwrap_or(0.0);
    }
    UserUniformsRaw {
        width: width as f32,
        height: height as f32,
        time,
        _pad: 0.0,
        p0: [flat[0], flat[1], flat[2], flat[3]],
        p1: [flat[4], flat[5], flat[6], flat[7]],
    }
}

fn ensure_readback_target(
    device: &wgpu::Device,
    slot: &mut Option<ReadbackTarget>,
    width: u32,
    height: u32,
) {
    if slot
        .as_ref()
        .is_some_and(|t| t.width == width && t.height == height)
    {
        return;
    }
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_bpr = (width * 4).next_multiple_of(align);
    let tex = create_2d_texture(
        device,
        "lecam_readback_bgra",
        width,
        height,
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let view = tex.create_view(&Default::default());
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("lecam_readback_staging"),
        size: u64::from(padded_bpr) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    *slot = Some(ReadbackTarget {
        width,
        height,
        padded_bpr,
        tex,
        view,
        staging,
    });
}

fn map_and_unpack_readback(
    device: &wgpu::Device,
    submission_index: Option<wgpu::SubmissionIndex>,
    rb: &ReadbackTarget,
) -> Result<(u32, u32, Vec<u8>)> {
    let slice = rb.staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::Wait {
        submission_index,
        timeout: Some(std::time::Duration::from_secs(2)),
    });
    rx.recv()
        .context("GPU readback channel dropped")?
        .context("GPU readback map_async failed")?;

    let mapped = slice
        .get_mapped_range()
        .context("GPU get_mapped_range failed")?;
    let row_bytes = (rb.width * 4) as usize;
    let stride = rb.padded_bpr as usize;
    let mut out = Vec::with_capacity(row_bytes * rb.height as usize);
    for row in 0..(rb.height as usize) {
        let start = row * stride;
        out.extend_from_slice(&mapped[start..start + row_bytes]);
    }
    drop(mapped);
    rb.staging.unmap();
    Ok((rb.width, rb.height, out))
}

async fn create_headless_device() -> Result<(wgpu::Device, wgpu::Queue)> {
    // Enable all native GPU backends: DX12 & Vulkan on Windows, Metal on macOS, Vulkan & GL on Linux.
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY | wgpu::Backends::GL,
        flags: wgpu::InstanceFlags::default(),
        backend_options: wgpu::BackendOptions::default(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        display: None,
    });
    let adapter = match instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        })
        .await
    {
        Ok(a) => a,
        Err(_) => instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: true,
                apply_limit_buckets: false,
            })
            .await
            .context("no suitable wgpu adapter found (DX12/Metal/Vulkan/GL)")?,
    };

    let info = adapter.get_info();
    tracing::info!(
        "Initialized owned wgpu GPU adapter: {} ({:?})",
        info.name,
        info.backend
    );

    let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
    adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("lecam_headless_device"),
            required_features: wgpu::Features::empty(),
            required_limits: limits,
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            default_queue: wgpu::QueueDescriptor::default(),
        })
        .await
        .context("failed requesting headless wgpu device")
}

fn create_2d_texture(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn upload_cube_lut(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    lut: &CubeLut,
) -> (wgpu::TextureView, u32) {
    let sz = lut.size;
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: sz,
            height: sz,
            depth_or_array_layers: sz,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &lut.rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(sz * 4),
            rows_per_image: Some(sz),
        },
        wgpu::Extent3d {
            width: sz,
            height: sz,
            depth_or_array_layers: sz,
        },
    );
    (tex.create_view(&Default::default()), sz)
}

fn create_fullscreen_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    fs_entry: &str,
    target_format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fs_entry),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn run_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    dst_view: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    bind_group: &wgpu::BindGroup,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: dst_view,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
            depth_slice: None,
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[]);
    pass.draw(0..3, 0..1);
}

const fn tex_bgl_entry(
    binding: u32,
    view_dimension: wgpu::TextureViewDimension,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension,
            multisampled: false,
        },
        count: None,
    }
}

const fn sampler_bgl_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

const fn uniform_bgl_entry(binding: u32, min_size: u64) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: std::num::NonZeroU64::new(min_size),
        },
        count: None,
    }
}

pub fn full_effects_catalog(user_shaders: &[ParsedUserShader]) -> Vec<EffectMeta> {
    let mut all = builtin_effects_catalog();
    all.extend(user_shaders.iter().map(|s| s.meta.clone()));
    all
}

/// Encodes BGRA8 pixels into compact PNG bytes (used for off-screen preset preview swatches).
pub fn encode_bgra_png(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    use image::ImageEncoder as _;
    let mut rgba = vec![0u8; bgra.len()];
    for (src, dst) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    let mut out = Vec::with_capacity((width * height) as usize);
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(&rgba, width, height, image::ExtendedColorType::Rgba8)
        .context("failed encoding preset swatch PNG")?;
    Ok(out)
}

/// Computes a 32-bin normalized luminance histogram (`0..=255`) from BGRA8 pixels (`< 0.05 ms` on 64x36).
pub fn compute_luma_histogram_bgra(bgra: &[u8]) -> [u8; 32] {
    let mut counts = [0u32; 32];
    for px in bgra.as_chunks::<4>().0 {
        let b = f32::from(px[0]);
        let g = f32::from(px[1]);
        let r = f32::from(px[2]);
        let y = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 255.0);
        let bin = ((y / 256.0) * 32.0).min(31.0) as usize;
        counts[bin] += 1;
    }
    let peak = counts.iter().copied().max().unwrap_or(1).max(1);
    let mut out = [0u8; 32];
    for (i, &c) in counts.iter().enumerate() {
        out[i] = ((u64::from(c) * 255) / u64::from(peak)).min(255) as u8;
    }
    out
}

/// Gray-World 1-click Auto White Balance estimator returning `(temperature, tint)` offsets
/// calibrated directly to `color_grade`'s WGSL shader (`r += temp*0.15; b -= temp*0.15; g += tint*0.12`).
pub fn compute_gray_world_wb_bgra(bgra: &[u8]) -> Option<(f32, f32)> {
    let mut r_sum = 0.0f64;
    let mut g_sum = 0.0f64;
    let mut b_sum = 0.0f64;
    let mut n = 0u64;

    for px in bgra.as_chunks::<4>().0 {
        let b = f64::from(px[0]) / 255.0;
        let g = f64::from(px[1]) / 255.0;
        let r = f64::from(px[2]) / 255.0;
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        // Ignore crushed shadows and clipped highlights so lamps/walls don't skew balance.
        if (0.08..=0.92).contains(&luma) {
            r_sum += r;
            g_sum += g;
            b_sum += b;
            n += 1;
        }
    }
    if n < 16 {
        return None;
    }
    let nf = n as f64;
    let r_avg = r_sum / nf;
    let g_avg = g_sum / nf;
    let b_avg = b_sum / nf;
    let gray = (r_avg + g_avg + b_avg) / 3.0;

    // Solve: (r_avg + temp*0.15) - (b_avg - temp*0.15) = 0  => temp = (b_avg - r_avg) / 0.30
    // Solve: g_avg + tint*0.12 = gray                       => tint = (gray - g_avg) / 0.12
    let temp = ((b_avg - r_avg) / 0.30).clamp(-0.85, 0.85) as f32;
    let tint = ((gray - g_avg) / 0.12).clamp(-0.85, 0.85) as f32;
    Some(((temp * 50.0).round() / 50.0, (tint * 50.0).round() / 50.0))
}

/// Generates a compact synthetic YUYV studio gradient frame for rendering preset preview swatches
/// when no live camera frame is available yet.
pub fn make_studio_reference_frame(width: u32, height: u32) -> Frame {
    use lecam_core::{ColorInfo, ColorRange, ColorSpace, FrameFormat, PooledBuf};
    let w = (width.max(16) & !1) as usize;
    let h = (height.max(16) & !1) as usize;
    let mut yuyv = Vec::with_capacity(w * h * 2);
    for row in 0..h {
        let vf = row as f32 / (h.max(1) as f32);
        for col in (0..w).step_by(2) {
            let hf = col as f32 / (w.max(1) as f32);
            let y = (42.0 + hf * 165.0 + (1.0 - vf) * 28.0).clamp(16.0, 235.0) as u8;
            let u = (96.0 + (1.0 - hf) * 54.0).clamp(16.0, 240.0) as u8;
            let v = (108.0 + vf * 46.0).clamp(16.0, 240.0) as u8;
            yuyv.extend_from_slice(&[y, u, y, v]);
        }
    }
    let mut fmt = FrameFormat::new(PixelFormat::Yuyv, w as u32, h as u32, 30);
    fmt.colorspace = ColorInfo {
        space: ColorSpace::Bt601,
        range: ColorRange::Limited,
    };
    Frame {
        format: fmt,
        data: PooledBuf::from_vec_unpooled(yuyv),
        ts: std::time::Duration::ZERO,
        seq: 0,
    }
}

pub fn default_shaders_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(xdg).join("lecam").join("shaders")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".config")
            .join("lecam")
            .join("shaders")
    } else {
        PathBuf::from(".lecam-shaders")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lecam_core::{ColorInfo, ColorRange, ColorSpace, FrameFormat, PooledBuf};

    use super::*;

    #[test]
    fn builtin_wgsl_shaders_parse_cleanly() {
        for (name, src) in [
            ("convert.wgsl", CONVERT_WGSL),
            ("effects.wgsl", EFFECTS_WGSL),
            ("blit.wgsl", BLIT_WGSL),
        ] {
            if let Err(err) = naga::front::wgsl::parse_str(src) {
                panic!("{name} failed WGSL parse:\n{}", err.emit_to_string(src));
            }
        }
    }

    #[test]
    fn cube_lut_parser_handles_comments_and_domains() {
        let cube = "\
            # Sample 2x2x2 cube
            TITLE \"Identity\"
            LUT_3D_SIZE 2
            DOMAIN_MIN 0.0 0.0 0.0
            DOMAIN_MAX 1.0 1.0 1.0
            0.0 0.0 0.0
            1.0 0.0 0.0
            0.0 1.0 0.0
            1.0 1.0 0.0
            0.0 0.0 1.0
            1.0 0.0 1.0
            0.0 1.0 1.0
            1.0 1.0 1.0
        ";
        let lut = parse_cube_lut(cube).expect("parse cube");
        assert_eq!(lut.size, 2);
        assert_eq!(lut.rgba.len(), 2 * 2 * 2 * 4);
        assert_eq!(&lut.rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&lut.rgba[28..32], &[255, 255, 255, 255]);
    }

    #[test]
    fn user_shader_validation_accepts_valid_and_catches_syntax_errors() {
        let valid = r#"
            // @name Boost Red
            // @param gain 0.0..2.0 = 1.2
            @fragment
            fn fs_user(in: VsOut) -> @location(0) vec4<f32> {
                let c = textureSampleLevel(input_tex, linear_sampler, in.uv, 0.0);
                return vec4<f32>(c.r * user.p0.x, c.g, c.b, 1.0);
            }
        "#;
        let parsed = parse_and_validate_user_shader("boost_red", valid, PathBuf::from("test.wgsl"));
        assert!(parsed.meta.compile_error.is_none());
        assert_eq!(parsed.meta.name, "Boost Red");
        assert_eq!(parsed.meta.params.len(), 1);

        let broken = "@fragment fn fs_user(in: VsOut) -> @location(0) vec4<f32> { return 42; }";
        let bad = parse_and_validate_user_shader("broken", broken, PathBuf::from("bad.wgsl"));
        assert!(bad.meta.compile_error.is_some());
    }

    #[test]
    fn gpu_golden_yuyv_conversion_and_effects_pipeline() {
        let Ok(mut gpu) = GpuProcessor::new(GpuInit::Owned) else {
            eprintln!("Skipping GPU golden test: no Vulkan/GL adapter available in test sandbox");
            return;
        };

        // Pure BT.601 limited-range White YUYV frame (Y=235, U=128, V=128 -> RGB ~(255,255,255))
        let width = 16u32;
        let height = 16u32;
        let mut yuyv = Vec::with_capacity((width * height * 2) as usize);
        for _ in 0..(width * height / 2) {
            yuyv.extend_from_slice(&[235, 128, 235, 128]);
        }
        let mut fmt = FrameFormat::new(PixelFormat::Yuyv, width, height, 30);
        fmt.colorspace = ColorInfo {
            space: ColorSpace::Bt601,
            range: ColorRange::Limited,
        };
        let frame = Frame {
            format: fmt,
            data: PooledBuf::from_vec_unpooled(yuyv),
            ts: Duration::ZERO,
            seq: 1,
        };

        let chain = EffectChainSpec::default();
        let out = gpu
            .process(ProcessRequest {
                frame: &frame,
                effects: &chain,
                sw_controls: SoftwareControls::default(),
                auto_frame_ptz: None,
                zebra_enabled: false,
                readback_bgra: true,
                readback_bgra_preview_overlays: false,
                readback_sink_size: Some((8, 8)),
                readback_assist: true,
                readback_ai_size: None,
            })
            .expect("gpu process");

        let (rw, rh, bgra) = out.bgra_full.expect("full readback");
        assert_eq!((rw, rh), (16, 16));
        assert!(bgra[0] >= 250 && bgra[1] >= 250 && bgra[2] >= 250 && bgra[3] == 255);
        assert_eq!(out.bgra_assist.as_ref().map(Vec::len), Some(64 * 36 * 4));

        let (sw, sh, scaled) = out.bgra_sink.expect("scaled sink readback");
        assert_eq!((sw, sh), (8, 8));
        assert_eq!(scaled.len(), 8 * 8 * 4);

        // Now apply Monochrome Sepia effect and verify B < R (sepia warms R relative to B)
        let catalog = builtin_effects_catalog();
        let mono_meta = catalog.iter().find(|m| m.id == "monochrome").unwrap();
        let mut node = EffectNodeSpec::new(1, mono_meta);
        node.params
            .insert("style".to_owned(), lecam_core::ParamValue::Choice(1)); // Warm Sepia
        let sepia_chain = EffectChainSpec {
            nodes: vec![node],
            ..Default::default()
        };
        // Mid-grey input Y=126, U=128, V=128
        let mut grey_yuyv = Vec::with_capacity((width * height * 2) as usize);
        for _ in 0..(width * height / 2) {
            grey_yuyv.extend_from_slice(&[126, 128, 126, 128]);
        }
        let grey_frame = Frame {
            format: fmt,
            data: PooledBuf::from_vec_unpooled(grey_yuyv),
            ts: Duration::ZERO,
            seq: 2,
        };
        let sepia_out = gpu
            .process(ProcessRequest {
                frame: &grey_frame,
                effects: &sepia_chain,
                sw_controls: SoftwareControls::default(),
                auto_frame_ptz: None,
                zebra_enabled: true,
                readback_bgra: true,
                readback_bgra_preview_overlays: false,
                readback_sink_size: None,
                readback_assist: false,
                readback_ai_size: None,
            })
            .expect("sepia process");
        let (_, _, s_bgra) = sepia_out.bgra_full.unwrap();
        let (b, _g, r) = (s_bgra[0], s_bgra[1], s_bgra[2]);
        assert!(r > b, "sepia should boost R ({r}) above B ({b})");
    }

    #[test]
    fn histogram_and_gray_world_wb_behave_accurately() {
        // Cool blue-cast midtone BGRA image (B=180, G=128, R=100) -> positive temperature warms it
        let mut cool = Vec::with_capacity(64 * 4);
        for _ in 0..64 {
            cool.extend_from_slice(&[180, 128, 100, 255]);
        }
        let hist = compute_luma_histogram_bgra(&cool);
        assert_eq!(hist.iter().copied().max(), Some(255));
        let (temp, _tint) = compute_gray_world_wb_bgra(&cool).expect("wb estimate");
        assert!(
            temp > 0.5,
            "cool cast should produce positive warm temp: {temp}"
        );
    }
}
