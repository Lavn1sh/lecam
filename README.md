# LeCam

Native, GPU-accelerated Linux webcam studio built with **Rust** and **GPUI Kit (`gpui-fast`)** — supporting both **Wayland** and **X11** natively without webviews.

## Highlights

- **Zero-Copy Shared-GPU Live Preview**: Shares `gpui-fast`'s active `WgpuContext` (`wgpu::Device` / `wgpu::Queue`) so camera colour conversion and shader effects render directly into a `WgpuDynamicTexture` without GPU→CPU→GPU round-trips, with automatic `DynamicTexture` and `RenderImage` fallbacks plus GPU device-loss recovery.
- **Camera Dashboard & Hotplug**: Automatic V4L2 camera discovery (filtering out UVC metadata-only nodes), `udev` hotplug detection, warm 2.5s device switching, format/resolution/FPS capability matrix, actual sensor FPS measurement, and JSON hardware report export.
- **Advanced Hardware & Software Controls**: Enumerates extended V4L2 controls (`VIDIOC_QUERY_EXT_CTRL`), menus, and live `V4L2_EVENT_CTRL` status/flag changes (`INACTIVE` auto-mode tracking), automatically synthesizing software GPU fallbacks (`SW` badge) for Digital Zoom, Pan, Tilt, White Balance, and Brightness when absent on hardware.
- **Per-Device Presets & Global Profiles**: Persistent TOML presets (`~/.config/lecam/devices/<id>.toml`) applied in safe auto-before-manual dependency order, plus global profiles (`Meeting`, `Streaming`, `Low Light`) with optional auto-apply on connect.
- **Real-Time WGSL Shader Pipeline**: Ping-pong effect chain (Colour Grade, Tone Curves, `.cube` 3D LUTs, Monochrome/Sepia, Unsharp Mask, Bilateral Denoise, Blur, Vignette, Film Grain, Digital PTZ & Rotate, Pixelate, Neon Edge Detect, CRT Scanlines, Chroma Key), A/B split-screen comparison, and live hot-reloaded custom user shaders in `~/.config/lecam/shaders/*.wgsl` validated via `naga`.
- **Snapshots & Hardware-Accelerated Recording**: PNG/JPEG/WebP snapshots (countdown timer, burst mode, Wayland/X11 clipboard copy) and GStreamer `appsrc` + PipeWire microphone recording probing VA-API / NVENC / software encoders into MKV, Fragmented MP4, or WebM with a live dBFS level meter.
- **Dual Virtual Webcam Outputs**: Rootless **PipeWire Camera Node** (`media.role=Camera`, visible to Firefox, Chromium, and OBS) alongside **`v4l2loopback`** output (with an interactive `pkexec` / `modprobe` setup assistant and a paused slate frame).

## Workspace Layout

```text
lecam/
├── crates/
│   ├── lecam-core/      # Shared types, formats, controls, recycling FramePool
│   ├── lecam-config/    # XDG settings, per-device presets, global profiles (TOML)
│   ├── lecam-capture/   # V4L2 mmap + poll/eventfd backend, udev hotplug, synthetic source
│   ├── lecam-gpu/       # Shared/headless wgpu pipeline, turbojpeg decode, WGSL effects, LUTs
│   ├── lecam-output/    # Snapshots, GStreamer recorder + mic meter, PipeWire & loopback vcam
│   ├── lecam-engine/    # Headless command/event coordinator & latest-wins PreviewMailbox
│   ├── lecam-app/       # Native GPUI Kit (`lecam`) desktop application
│   └── lecam-cli/       # Headless inspection, control tuning, snapshot & benchmark CLI
├── shaders/             # Embedded WGSL conversion, effects, and A/B blit shaders
├── assets/              # Desktop entry, AppStream metainfo, application SVG icon
├── packaging/aur/       # Arch Linux PKGBUILD
└── docs/                # Approved plan and architecture documentation
```

## Building & Running

### System Dependencies (Arch Linux)

```bash
sudo pacman -S rust clang pkgconf libjpeg-turbo gstreamer gst-plugins-base-libs \
  gst-plugins-good gst-plugin-pipewire libpipewire systemd-libs libxkbcommon libxcb wayland
```

### Run Desktop Studio

```bash
cargo run -p lecam-app --release
```

Keyboard shortcuts inside the studio window:
- `Space` — Take snapshot
- `R` — Start / stop recording
- `V` — Toggle virtual camera
- `M` — Toggle horizontal mirror
- `B` — Toggle A/B split-view effect comparison
- `F` — Toggle compact preview-only mode
- `H` — Toggle live performance HUD
- `Ctrl+Q` — Quit

### Headless CLI & Benchmark

```bash
# List cameras, microphone sources, and v4l2loopback status
cargo run -p lecam-cli -- devices

# Inspect formats, resolutions, intervals, and controls of the primary camera
cargo run -p lecam-cli -- inspect

# Record a 5-second video + microphone test clip
cargo run -p lecam-cli -- record --seconds 5

# Self-test the rootless PipeWire virtual camera stream (for OBS PipeWire Camera)
cargo run -p lecam-cli -- vcam --verify-consumer

# Benchmark capture + GPU shader pipeline for 5 seconds
cargo run -p lecam-cli --release -- bench --seconds 5
```

### Virtual Camera in OBS Studio

- **Recommended (rootless, no kernel module needed):** Enable **PipeWire camera** in LeCam's **Output** tab (or press `V`), then in OBS Studio add a **PipeWire Camera** source and select **LeCam Virtual Camera**.
- **Optional V4L2 loopback (for legacy V4L2-only apps):** Install `v4l2loopback-dkms` and kernel headers for your running kernel (e.g., on Arch Linux: `sudo pacman -S v4l2loopback-dkms linux-headers`), then click **Load v4l2loopback (pkexec)** in the **Output** tab.

## License

MIT — see [LICENSE](LICENSE).
