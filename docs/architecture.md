# LeCam Architecture Notes

## Overview

LeCam is structured as a multi-crate Rust workspace separating the headless multimedia/GPU engine from the GPUI Kit (`gpui-fast`) desktop frontend:

- **`lecam-core`**: Zero-IO domain types (`DeviceId`, `PixelFormat`, `FrameFormat`, `FormatCaps`, `ControlDesc`, `ControlGroup`, `FramePool`, `EffectChainSpec`, `PipelineStats`).
- **`lecam-config`**: Persistent user configuration, per-device presets (`~/.config/lecam/devices/<id>.toml`), and global profiles (`~/.config/lecam/profiles/<name>.toml`) using XDG paths.
- **`lecam-capture`**: Hardware and synthetic video capture behind `CaptureBackend` / `CaptureDevice`. Implements V4L2 `mmap` streaming with `poll()` + `eventfd`, extended control enumeration/events (`VIDIOC_QUERY_EXT_CTRL`, `V4L2_EVENT_CTRL`), and `udev` hotplug monitoring.
- **`lecam-gpu`**: `wgpu` (`31.0.1`) processing pipeline supporting both `GpuInit::Shared` (reusing `gpui_renderer_wgpu::wgpu_context()`'s `Arc<wgpu::Device>` and `Arc<wgpu::Queue>` for zero-copy UI blitting) and `GpuInit::Owned` (headless CLI/tests). Includes `turbojpeg` SIMD MJPEG decoding, WGSL YUV/NV12/YUYV colour conversion (BT.601/BT.709, full/limited range), ping-pong effect chain, 3D `.cube` LUT loader, custom user WGSL shaders with `naga` validation and `notify` hot-reload, 3-slot result texture ring, and async NV12/YUYV/BGRA readback ring.
- **`lecam-output`**: Snapshot writer (PNG/JPEG/WebP + clipboard), GStreamer `appsrc` video + `pipewiresrc` audio recorder (probing VA-API, NVENC, and software encoders into MKV/MP4/WebM with live dB level metering), `v4l2loopback` virtual webcam output + setup assistant, and rootless PipeWire `Video/Source` (`media.role=Camera`) virtual camera node.
- **`lecam-engine`**: Headless coordinator managing capture threads, warm device switching, GPU processing thread, frame fan-out (latest-wins preview & virtual cam mailboxes, bounded recorder queue), control dependency ordering, and 1 Hz `PipelineStats`.
- **`lecam-app`**: Native Linux desktop UI built on `gpui-kit =1.2.0` (`gpui-fast =0.1.25` + `gpui-fast-wgpu =0.1.25`) supporting both Wayland and X11 natively, featuring zero-copy `WgpuDynamicTexture` preview, CPU `DynamicTexture` fallback, and device-loss recovery (`Command::GpuReset`).
- **`lecam-cli`**: Headless inspection, control manipulation, snapshot, and pipeline benchmark utility.

## Zero-Copy Preview Synchronisation

1. When the first GPUI window opens on Linux, `gpui_renderer_wgpu::wgpu_context()` exposes the active `WgpuContext` (`Arc<wgpu::Device>`, `Arc<wgpu::Queue>`, and `color_texture_format()`).
2. `lecam-app` sends `Command::InitGpu(GpuInit::Shared { .. })` to `lecam-engine`.
3. The GPU worker thread renders each processed frame into slot `k` (`0..3`) of an owned ring of `wgpu::Texture`s (`RENDER_ATTACHMENT | TEXTURE_BINDING | COPY_SRC`), calls `queue.submit()`, and publishes the slot view into a latest-wins `PreviewMailbox` before waking the UI.
4. On the UI thread, `GpuDynamicTextureSink` calls `WgpuDynamicTexture::render(window, |dst_view| blit(slot_view -> dst_view))` and paints the dynamic texture inside the preview element bounds. Because both threads submit to the same `wgpu::Queue`, submission order guarantees hazard-free sampling without CPU stalls or GPU→CPU→GPU copies.
