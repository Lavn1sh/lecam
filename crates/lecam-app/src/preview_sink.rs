use std::sync::Arc;

use anyhow::Result;
use gpui_kit::{
    Bounds, Corners, DevicePixels, DynamicTexture, Pixels, RenderImage, Size, Window, bounds,
    point, px, size,
};
use gpui_renderer_wgpu::{WgpuContext, WgpuDynamicTexture, wgpu_context};
use lecam_engine::{Command, EngineHandle, PreviewFrame};
use lecam_gpu::GpuInit;

pub trait PreviewSink {
    fn present(&mut self, window: &mut Window, frame: PreviewFrame) -> Result<()>;
    fn paint(&self, window: &mut Window, container: Bounds<Pixels>) -> Result<()>;
    fn dimensions(&self) -> Option<(u32, u32)>;
    fn mode_label(&self) -> &'static str;
}

/// Computes letterboxed / pillarboxed bounds preserving exact frame aspect ratio.
pub fn aspect_fit_bounds(container: Bounds<Pixels>, tex_w: u32, tex_h: u32) -> Bounds<Pixels> {
    if tex_w == 0 || tex_h == 0 {
        return container;
    }
    let cw = f32::from(container.size.width).max(1.0);
    let ch = f32::from(container.size.height).max(1.0);
    let tex_aspect = tex_w as f32 / tex_h as f32;
    let cont_aspect = cw / ch;

    let (fit_w, fit_h) = if tex_aspect > cont_aspect {
        (cw, cw / tex_aspect)
    } else {
        (ch * tex_aspect, ch)
    };

    let ox = f32::from(container.origin.x) + (cw - fit_w) * 0.5;
    let oy = f32::from(container.origin.y) + (ch - fit_h) * 0.5;
    bounds(point(px(ox), px(oy)), size(px(fit_w), px(fit_h)))
}

/// Zero-copy shared-device `WgpuDynamicTexture` sink (`gpui-fast` M3+ default).
pub struct GpuDynamicTextureSink {
    ctx: WgpuContext,
    target: Option<(WgpuDynamicTexture, u32, u32)>,
}

impl GpuDynamicTextureSink {
    pub fn new(ctx: WgpuContext) -> Self {
        Self { ctx, target: None }
    }

    pub fn is_device_lost(&self) -> bool {
        self.ctx.device_lost()
    }
}

impl PreviewSink for GpuDynamicTextureSink {
    fn present(&mut self, window: &mut Window, frame: PreviewFrame) -> Result<()> {
        let PreviewFrame::Gpu { frame, blitter } = frame else {
            anyhow::bail!("GpuDynamicTextureSink expects PreviewFrame::Gpu");
        };
        anyhow::ensure!(!self.ctx.device_lost(), "wgpu device is lost");
        anyhow::ensure!(
            Arc::ptr_eq(&self.ctx.device, blitter.device()),
            "GPU frame produced on stale wgpu::Device"
        );

        let w = frame.width.max(1);
        let h = frame.height.max(1);
        let needs_alloc = self
            .target
            .as_ref()
            .is_none_or(|(_, tw, th)| *tw != w || *th != h);
        if needs_alloc {
            self.target = None;
            let dyn_tex = self.ctx.create_dynamic_texture(Size {
                width: DevicePixels(w as i32),
                height: DevicePixels(h as i32),
            })?;
            self.target = Some((dyn_tex, w, h));
        }

        if let Some((dyn_tex, _, _)) = &self.target {
            dyn_tex.render(window, |dst_view| blitter.blit(&frame.view, dst_view))?;
        }
        Ok(())
    }

    fn paint(&self, window: &mut Window, container: Bounds<Pixels>) -> Result<()> {
        if let Some((dyn_tex, w, h)) = &self.target {
            let dst = aspect_fit_bounds(container, *w, *h);
            dyn_tex.paint(window, dst)?;
        }
        Ok(())
    }

    fn dimensions(&self) -> Option<(u32, u32)> {
        self.target.as_ref().map(|(_, w, h)| (*w, *h))
    }

    fn mode_label(&self) -> &'static str {
        "GPU Zero-Copy"
    }
}

/// CPU in-place `DynamicTexture` sink (no sprite-atlas churn).
pub struct CpuDynamicTextureSink {
    tex: Option<(DynamicTexture, u32, u32)>,
}

impl CpuDynamicTextureSink {
    pub fn new() -> Self {
        Self { tex: None }
    }
}

impl Default for CpuDynamicTextureSink {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewSink for CpuDynamicTextureSink {
    fn present(&mut self, window: &mut Window, frame: PreviewFrame) -> Result<()> {
        let PreviewFrame::CpuBgra {
            width,
            height,
            bgra,
            ..
        } = frame
        else {
            anyhow::bail!("CpuDynamicTextureSink expects PreviewFrame::CpuBgra");
        };
        let w = width.max(1);
        let h = height.max(1);
        let bpr = w * 4;

        let same_size = self
            .tex
            .as_ref()
            .is_some_and(|(_, tw, th)| *tw == w && *th == h);
        if same_size {
            if let Some((tex, _, _)) = self.tex {
                let region = Bounds {
                    origin: point(DevicePixels(0), DevicePixels(0)),
                    size: size(DevicePixels(w as i32), DevicePixels(h as i32)),
                };
                // Ignore transient staged-upload refusals when window hasn't drained previous frame
                let _ = window.update_dynamic_texture(tex, region, &bgra, bpr);
            }
        } else {
            if let Some((old_tex, _, _)) = self.tex.take() {
                window.remove_dynamic_texture(old_tex);
            }
            let new_tex = window.create_dynamic_texture(
                size(DevicePixels(w as i32), DevicePixels(h as i32)),
                &bgra,
                bpr,
            )?;
            self.tex = Some((new_tex, w, h));
        }
        Ok(())
    }

    fn paint(&self, window: &mut Window, container: Bounds<Pixels>) -> Result<()> {
        if let Some((tex, w, h)) = self.tex {
            let dst = aspect_fit_bounds(container, w, h);
            window.paint_dynamic_texture(dst, tex)?;
        }
        Ok(())
    }

    fn dimensions(&self) -> Option<(u32, u32)> {
        self.tex.map(|(_, w, h)| (w, h))
    }

    fn mode_label(&self) -> &'static str {
        "CPU DynTex"
    }
}

impl Drop for CpuDynamicTextureSink {
    fn drop(&mut self) {
        if let Some((tex, _, _)) = self.tex.take() {
            tex.remove();
        }
    }
}

/// Fallback `RenderImage` sprite-atlas sink with immediate `drop_image` eviction.
pub struct RenderImageSink {
    current: Option<(Arc<RenderImage>, u32, u32)>,
}

impl RenderImageSink {
    pub fn new() -> Self {
        Self { current: None }
    }
}

impl Default for RenderImageSink {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewSink for RenderImageSink {
    fn present(&mut self, window: &mut Window, frame: PreviewFrame) -> Result<()> {
        let PreviewFrame::CpuBgra {
            width,
            height,
            bgra,
            ..
        } = frame
        else {
            anyhow::bail!("RenderImageSink expects PreviewFrame::CpuBgra");
        };
        let buf = image::RgbaImage::from_raw(width, height, (*bgra).clone())
            .ok_or_else(|| anyhow::anyhow!("invalid BGRA image size"))?;
        let next = Arc::new(RenderImage::new([image::Frame::new(buf)]));
        if let Some((old, _, _)) = self.current.replace((next, width, height)) {
            let _ = window.drop_image(old);
        }
        window.refresh();
        Ok(())
    }

    fn paint(&self, window: &mut Window, container: Bounds<Pixels>) -> Result<()> {
        if let Some((img, w, h)) = &self.current {
            let dst = aspect_fit_bounds(container, *w, *h);
            window.paint_image(dst, dst, Corners::default(), Arc::clone(img), 0, false)?;
        }
        Ok(())
    }

    fn dimensions(&self) -> Option<(u32, u32)> {
        self.current.as_ref().map(|(_, w, h)| (*w, *h))
    }

    fn mode_label(&self) -> &'static str {
        "Atlas Fallback"
    }
}

enum ActiveSink {
    None,
    Gpu(GpuDynamicTextureSink),
    Cpu(CpuDynamicTextureSink),
    Fallback(RenderImageSink),
}

/// Coordinates `wgpu_context()` attachment, device-loss `Command::GpuReset`, and automatic
/// fallback across `GpuDynamicTextureSink`, `CpuDynamicTextureSink`, and `RenderImageSink`.
pub struct AdaptivePreviewSink {
    sink: ActiveSink,
    bound_context: Option<WgpuContext>,
    owned_gpu_requested: bool,
}

impl AdaptivePreviewSink {
    pub fn new() -> Self {
        Self {
            sink: ActiveSink::None,
            bound_context: None,
            owned_gpu_requested: false,
        }
    }

    /// Synchronizes GPUI's thread-local `WgpuContext` with `lecam-engine`, handling both initial
    /// first-window attachment and seamless recovery after a GPU device loss.
    ///
    /// On Windows (DirectX 11 GPUI renderer) and macOS (native Metal GPUI renderer),
    /// `gpui_renderer_wgpu::wgpu_context()` is `None`, so we automatically initialize an owned
    /// DX12/Vulkan/Metal `wgpu::Device` (`GpuInit::Owned`) so all WGSL shader effects, AI blur,
    /// LUTs, watermarks, split-compare, and zebras run hardware-accelerated on GPU!
    pub fn sync_gpu_context(&mut self, engine: &EngineHandle) {
        if let Some(existing) = &self.bound_context
            && existing.device_lost()
        {
            tracing::warn!("GPUI WgpuContext device lost; dropping dynamic textures for recovery");
            self.sink = ActiveSink::None;
            self.bound_context = None;
        }

        let Some(ctx) = wgpu_context() else {
            if !self.owned_gpu_requested {
                self.owned_gpu_requested = true;
                engine.send(Command::GpuReset(GpuInit::Owned));
            }
            return;
        };
        if ctx.device_lost() {
            return;
        }

        let already_bound = self
            .bound_context
            .as_ref()
            .is_some_and(|b| Arc::ptr_eq(&b.device, &ctx.device));
        if !already_bound {
            self.owned_gpu_requested = false;
            engine.send(Command::GpuReset(GpuInit::Shared {
                device: Arc::clone(&ctx.device),
                queue: Arc::clone(&ctx.queue),
                preview_format: ctx.color_texture_format(),
            }));
            self.sink = ActiveSink::Gpu(GpuDynamicTextureSink::new(ctx.clone()));
            self.bound_context = Some(ctx);
        }
    }

    pub fn present(&mut self, window: &mut Window, frame: PreviewFrame, engine: &EngineHandle) {
        self.sync_gpu_context(engine);

        match frame {
            PreviewFrame::Gpu { .. } => {
                if !matches!(self.sink, ActiveSink::Gpu(_))
                    && let Some(ctx) = self.bound_context.clone()
                {
                    self.sink = ActiveSink::Gpu(GpuDynamicTextureSink::new(ctx));
                }
                if let ActiveSink::Gpu(gpu_sink) = &mut self.sink
                    && let Err(err) = gpu_sink.present(window, frame)
                {
                    tracing::debug!("GPU preview present skipped: {err}");
                    if gpu_sink.is_device_lost() {
                        self.sink = ActiveSink::None;
                        self.bound_context = None;
                    }
                }
            }
            PreviewFrame::CpuBgra { .. } => {
                if !matches!(self.sink, ActiveSink::Cpu(_) | ActiveSink::Fallback(_)) {
                    self.sink = ActiveSink::Cpu(CpuDynamicTextureSink::new());
                }
                match &mut self.sink {
                    ActiveSink::Cpu(cpu_sink) => {
                        if cpu_sink.present(window, frame.clone()).is_err() {
                            let mut fb = RenderImageSink::new();
                            let _ = fb.present(window, frame);
                            self.sink = ActiveSink::Fallback(fb);
                        }
                    }
                    ActiveSink::Fallback(fb) => {
                        let _ = fb.present(window, frame);
                    }
                    _ => {}
                }
            }
        }
    }

    pub fn paint(&self, window: &mut Window, container: Bounds<Pixels>) {
        let res = match &self.sink {
            ActiveSink::None => Ok(()),
            ActiveSink::Gpu(s) => s.paint(window, container),
            ActiveSink::Cpu(s) => s.paint(window, container),
            ActiveSink::Fallback(s) => s.paint(window, container),
        };
        if let Err(err) = res {
            tracing::debug!("Preview paint error: {err}");
        }
    }

    pub fn clear_frame(&mut self) {
        match &mut self.sink {
            ActiveSink::Gpu(s) => s.target = None,
            ActiveSink::Cpu(s) => s.tex = None,
            ActiveSink::Fallback(s) => s.current = None,
            ActiveSink::None => {}
        }
    }

    pub fn has_frame(&self) -> bool {
        self.dimensions().is_some()
    }

    pub fn dimensions(&self) -> Option<(u32, u32)> {
        match &self.sink {
            ActiveSink::None => None,
            ActiveSink::Gpu(s) => s.dimensions(),
            ActiveSink::Cpu(s) => s.dimensions(),
            ActiveSink::Fallback(s) => s.dimensions(),
        }
    }

    pub fn mode_label(&self) -> &'static str {
        match &self.sink {
            ActiveSink::None => "Waiting",
            ActiveSink::Gpu(s) => s.mode_label(),
            ActiveSink::Cpu(s) => {
                if self.owned_gpu_requested {
                    "GPU Shaders"
                } else {
                    s.mode_label()
                }
            }
            ActiveSink::Fallback(s) => s.mode_label(),
        }
    }
}
