<div align="center">
  <img src="assets/lecam-logo.png" alt="LeCam Logo" width="140" />

  <h1>LeCam</h1>
  <p><strong>Native, GPU-accelerated cross-platform webcam studio (Linux, Windows &amp; macOS) built with Rust &amp; GPUI Kit</strong></p>
  <p>Zero webviews · Native OS capture &amp; hardware encoding · WGSL shaders · On-demand pure-Rust AI · Phone/RTMP/Screen inputs · Built-in RNNoise · Virtual Camera · Live theme.toml sync</p>

  <p>
    <a href="https://github.com/Lavn1sh/lecam/actions/workflows/ci.yml"><img src="https://github.com/Lavn1sh/lecam/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
    <a href="https://github.com/Lavn1sh/lecam/releases"><img src="https://img.shields.io/github/v/release/Lavn1sh/lecam?include_prereleases&amp;label=release" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-e9c16c.svg" alt="MIT License" /></a>
  </p>
</div>

---

LeCam is a fast, native desktop webcam studio for **Linux, Windows, and macOS** written in **Rust** using **GPUI Kit (`gpui-fast`)** and **shared-device `wgpu`**. It renders directly on the GPU with zero Electron or webview overhead—combining native camera capture & hardware controls (V4L2/PipeWire, Windows Media Foundation, macOS AVFoundation), real-time WGSL shader effects, optional on-demand pure-Rust AI background blur & auto-framing, smartphone/RTMP/screen virtual inputs, studio vocal DSP with built-in RNNoise, hardware-accelerated video recording (GStreamer VA-API/NVENC, Windows Media Foundation, Apple VideoToolbox), virtual camera outputs, IPC remote control, and live wallpaper-synced theming.

## Features

### Native GPU Pipeline & Multi-App Capture
- **Zero-Copy Shared-GPU Preview**: Shares GPUI's active `wgpu::Device` and `wgpu::Queue` (`WgpuDynamicTexture`) to decode, convert (`YUYV` / `NV12` / `I420` / `MJPEG`), and run shader effects directly on the GPU without GPU→CPU→GPU round-trips, with automatic fallback and device-loss recovery.
- **Multi-App PipeWire Capture + Live V4L2 Controls**: Automatically streams physical cameras through PipeWire (`Video/Source`) when managed by WirePlumber so multiple PipeWire apps can share the camera, while preserving direct V4L2 `VIDIOC_G_CTRL`/`VIDIOC_S_CTRL` hardware controls (Exposure, Focus, Gain, White Balance, Zoom) and falling back cleanly to direct V4L2 `mmap` when PipeWire is absent.
- **One-Click Camera Release & Hotplug**: Instantly release or reconnect the active camera from the top bar, plus automatic `udev` hotplug detection and warm device switching.

### Optional On-Demand Pure-Rust AI (`lecam-ai`)
- **Zero Base-Binary Bloat**: AI models are never bundled in the executable. Enabling an AI feature prompts to download compact, **SHA-256 verified** ONNX weights into `~/.local/share/lecam/models/` and runs them locally on CPU via pure-Rust `tract-onnx` on a decoupled worker thread so preview FPS never stalls.
- **AI Background Blur & Matte** *(452 KB Selfie Segmentation)*: Joint bilateral edge refinement in WGSL with 4 modes — **Bokeh Blur**, **Virtual Background Image** (PNG / JPEG / WebP with content-sniffed decoding & automatic texture downscaling), **Studio Desaturate**, and **Dark Studio**, preserving both landscape webcams and portrait phone feeds.
- **Smart Auto-Framing (Center Stage)** *(1.3 MB UltraFace-320)*: Critically-damped spring Digital PTZ that smoothly tracks solo or group faces with configurable **Framing Tightness** (Wide / Medium / Close), **Tracking Speed** (Calm / Balanced / Snappy), and **Headroom**.

### Smartphone, Network & Virtual Input Sources
- **Phone Link (Zero-App QR & Wired USB)**: Stream your Android or iPhone camera straight from the mobile browser via QR code over Wi-Fi, or toggle **Android USB mode (`adb reverse`)** for ultra-low-latency wired streaming over USB with zero Wi-Fi jitter.
- **Larix Broadcaster / RTMP Push Ingest**: Built-in pure-Rust RTMP server (`rtmp://<lan-ip>:1935/live/lecam`) with hardware H.264 decoding for Larix Broadcaster or mobile OBS streams.
- **Pull Network Streams**: Connect IP Webcam, DroidCam, or RTSP / HTTP MJPEG / SRT cameras by URL.
- **Virtual Input Sources**: Feed a **Desktop Screen / Window Share** (via `xdg-desktop-portal` + PipeWire), **Static Image**, or **Looping Video File** through LeCam's full GPU effects stack and out to your Virtual Camera or recorder.

### Controls, Effects, Overlays & Color Tools
- **Organized Hardware & Sensor Controls**: Lens, Exposure, Focus, Gain, Zoom, and Pan/Tilt controls live in **Camera**; sensor Brightness, Contrast, Saturation, Hue, Gamma, Sharpness, and White Balance live alongside GPU looks in **Effects**.
- **Real-Time WGSL Shader Stack**: Modular, reorderable GPU pipeline with **Add Effect** pinned at the top, including **AI Background Blur & Matte**, **Color Grade**, **Tone Curves**, **3D `.cube` LUTs**, **Monochrome/Sepia**, **Unsharp Mask**, **Bilateral Denoise**, **Gaussian Blur**, **Vignette**, **Film Grain**, **Digital PTZ & Rotate**, **Corner Watermark**, **Full-Frame Border Overlay**, **Pixelate**, **Edge Glow**, **CRT Scanlines**, and **Chroma Key**.
- **Color & Exposure Assist**: **1-Click Gray-World Auto White Balance**, preview-only **Overexposure Zebra Stripes** (>94% luma), **Live 10 Hz Luminance Histogram**, and **Framing Guides** (`3×3` Rule of Thirds, Center Crosshair, and `9:16` Vertical Safe Zone).
- **Draggable A/B Split Comparison**: Drag the split-screen divider directly on the video stage to compare the unprocessed camera feed against active effects in real time.
- **Live Custom WGSL Shaders**: Drop `.wgsl` fragment shaders into `~/.config/lecam/shaders/` — validated with `naga` and hot-reloaded live.
- **Built-In Presets with Live Swatches & Scene Profiles**: 5 built-in looks (**Natural**, **Studio Crisp**, **Warm Cinema**, **Low Light Boost**, **Classic B&W**) with live rendered thumbnail previews plus global scene profiles (**Meeting**, **Streaming**, **Low Light**) persisted per camera in `~/.config/lecam/`.

### Recording, Studio Vocal DSP & Hybrid Gallery
- **Studio Vocal Chain (Pure-Rust RNNoise + Dynamics)**: Embeds `nnnoiseless` (pure-Rust Xiph RNNoise, zero external C libraries) with an 85 Hz high-pass rumble filter, smooth hysteresis noise gate, **3:1 soft-knee Vocal Compressor**, and **-1 dBFS Peak Limiter**, plus 1-click **Audio Presets** (**Natural**, **Broadcast**, **Noisy Room**, **Raw**).
- **Resilient Recording with Pause / Resume**: Records to **MKV**, **Fragmented MP4**, or **WebM** via GStreamer (`vah264enc`, `nvh264enc`, `vaav1enc`, etc.) with live pause/resume, dynamic resolution handling (for portrait/landscape phone feeds), and transparent fallback to software encoders (`x264enc`, `openh264enc`, `vp9enc`).
- **On-Demand Microphone Access**: LeCam only opens your microphone while actively recording or inspecting the **Output** tab—never holding your mic open while idle or in calls.
- **Snapshots & Hybrid In-App Lightbox**: Capture **PNG**, **JPEG**, **WebP**, or **AVIF** snapshots with quick-access dock controls for **Self-Timer** (`0s` / `3s` / `5s` / `10s`), **Burst Mode** (`1×` / `3×` / `5×` / `10×`), and Wayland/X11 clipboard copy. View photos immediately in the built-in GPU lightbox (`G`), open videos in your system player, or reveal files directly in your file manager.

### Dual Virtual Cameras & Studio Workspace
- **V4L2 Loopback (`/dev/video10`)**: Kernel virtual webcam output with explicit 30 fps `VIDIOC_S_PARM`, instant startup seed frames, custom **Privacy Slate** pause image, and optional output scaling (`Match` / `720p` / `1080p` / `480p` / `9:16`)—recommended for **Google Meet**, **Chrome/Brave**, **Zen/Firefox**, and **Discord**.
- **Rootless PipeWire Virtual Camera**: Publishes `LeCam Virtual Camera` (`YUY2`, `NV12`, `BGRx`, `BGRA`, `RGBA`) directly into PipeWire for **OBS Studio** (`Video Capture Device (PipeWire)`) and PipeWire-enabled browsers without requiring kernel modules.
- **Polished, Customizable Workspace**:
  - **9 Built-in Dark + Light Color Schemes**: **LeCam Gold** (Default), **Catppuccin** (Mocha / Latte), **Gruvbox**, **Tokyo Night** (Night / Day), **Nord**, **Rosé Pine** (Main / Dawn), **Everforest**, **Kanagawa** (Wave / Lotus), and **Solarized**.
  - **Live Custom Color Schemes (`theme.toml`)**: Auto-reloads `~/.config/lecam/theme.toml` on save for seamless wallpaper color syncing with **Matugen**, **Noctalia**, or **Pywal**.
  - **Resizable & Drag-to-Dock Sidebar**: Drag the inner edge to resize width (`320–640 px`) or grab the header grip to drag-and-drop the controls sidebar to the **Left** or **Right** side of the window.
  - **Interface Font Scaling**: Scale the entire UI (`85%–145%`) with Small / Default / Large / XL presets and 5% step buttons.
  - **Calibrated Precision Controls**: Every slider includes a tick ruler, neutral anchor notch, 1-step `−`/`+` buttons, click-to-type exact numeric entry, hover `(i)` info tooltips, and per-setting resets.
  - **`Ctrl+K` Quick Search & Command Palette**: Instantly search and jump to any effect, camera control, color scheme, settings section, connected camera, preset, or studio action.
  - **Customizable Built-in & Custom Shortcuts**: Rebind any built-in shortcut (single key or modifier combo) and create custom shortcuts to toggle specific effects, apply presets, or run studio actions—strictly isolated so live camera keys never fire while inside Settings or Gallery.
  - **Unix-Socket Remote Control (`lecam-cli ctl`)**: Control LeCam from Hyprland/Sway keybinds, Elgato Stream Deck, Waybar modules, or shell scripts over a user-private (`0600`) Unix socket.

---

## Installation

Prebuilt packages for **Linux**, **Windows**, and **macOS** are built automatically on GitHub Actions and published on the [**Releases**](https://github.com/Lavn1sh/lecam/releases) page.

### Windows (Windows 10 & Windows 11, x86_64)

- **Installer (Recommended)**: Download `lecam-v*-windows-x86_64-setup.exe` from [GitHub Releases](https://github.com/Lavn1sh/lecam/releases). It installs `lecam.exe`, `lecam-cli.exe`, and automatically registers the user-mode **LeCam Virtual Camera** DLL (`lecam_vcam_win.dll`) for Chrome, Google Meet, Discord, Zoom, Teams, and OBS Studio—with zero kernel drivers or GStreamer runtime required.
- **Portable ZIP**: Download `lecam-v*-windows-x86_64.zip`, extract, and run `lecam.exe`. To enable the Virtual Camera in Chrome/OBS/Discord, right-click `register-vcam.bat` → **Run as administrator** (or click **Register Virtual Camera DLL** inside **Output → Virtual camera**).
- **Scoop / Winget manifests**: Templates live in [`packaging/windows/scoop/lecam.json`](packaging/windows/scoop/lecam.json) and [`packaging/windows/winget/Lavn1sh.LeCam.yaml`](packaging/windows/winget/Lavn1sh.LeCam.yaml).
- *SmartScreen note*: Because LeCam is open-source and distributed without a paid EV code-signing certificate, Windows SmartScreen may show *"Windows protected your PC"* on first launch—click **More info → Run anyway** (or verify against `SHA256SUMS-windows.txt`).

### macOS (Apple Silicon `arm64`, macOS 13 Ventura+)

- **DMG Installer**: Download `lecam-v*-macos-arm64.dmg` from [GitHub Releases](https://github.com/Lavn1sh/lecam/releases), open it, and drag **LeCam.app** into **Applications**.
- **First-launch Gatekeeper note**: Because LeCam is ad-hoc signed without a paid Apple Developer ID (`$0` free distribution), if macOS says *"LeCam is damaged / cannot be verified"*, run once in Terminal:
  ```bash
  xattr -dr com.apple.quarantine /Applications/LeCam.app
  ```
- **OBS Studio Virtual Camera (Zero Entitlements)**: Toggle **Syphon Metal camera** on in **Output → Virtual camera**, then in OBS Studio add a **Syphon Client** source and select **LeCam** for 60 fps zero-copy sharing.
- **Homebrew Cask template**: [`packaging/macos/lecam.rb`](packaging/macos/lecam.rb).

### Linux

#### 1. Flatpak (Universal Linux — Recommended)

Download `org.lecam.LeCam-x86_64.flatpak` from [GitHub Releases](https://github.com/Lavn1sh/lecam/releases):

```bash
flatpak install --user org.lecam.LeCam-x86_64.flatpak
flatpak run org.lecam.LeCam
```

*(Flatpak uses `org.freedesktop.Platform//25.08`, which bundles GStreamer, Opus, VA-API, PipeWire, and Vulkan out of the box.)*

### 2. Arch Linux / EndeavourOS / CachyOS / Manjaro (AUR)

Package definitions live in [`packaging/aur/`](packaging/aur/):
- **Prebuilt binary (`lecam-bin`)**: [`packaging/aur/PKGBUILD-bin`](packaging/aur/PKGBUILD-bin)
- **Build from source (`lecam`)**: [`packaging/aur/PKGBUILD`](packaging/aur/PKGBUILD)

```bash
git clone https://github.com/Lavn1sh/lecam.git
cd lecam/packaging/aur
makepkg -si -p PKGBUILD-bin   # or `makepkg -si` to build from source
```

### 3. Ubuntu / Debian (`.deb`)

Download `lecam_*.deb` from [GitHub Releases](https://github.com/Lavn1sh/lecam/releases):

```bash
sudo apt install ./lecam_*_amd64.deb
```

### 4. Fedora / openSUSE (`.rpm`)

Download `lecam-*.rpm` from [GitHub Releases](https://github.com/Lavn1sh/lecam/releases):

```bash
sudo dnf install ./lecam-*.x86_64.rpm
```

### 5. Build & Install Locally from Source

#### System Dependencies

- **Arch Linux**:
  ```bash
  sudo pacman -S rust clang pkgconf libjpeg-turbo gstreamer gst-plugins-base \
    gst-plugins-good gst-plugin-pipewire libpipewire systemd-libs libxkbcommon \
    libxcb wayland vulkan-icd-loader
  # Optional: hardware encoders, virtual camera loopback, wired Android Phone Link
  sudo pacman -S gst-plugins-bad gst-plugins-ugly v4l2loopback-dkms linux-headers android-tools
  ```
- **Ubuntu / Debian**:
  ```bash
  sudo apt install clang libclang-dev pkg-config libturbojpeg0-dev libudev-dev \
    libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev gstreamer1.0-plugins-base \
    gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly \
    gstreamer1.0-pipewire libpipewire-0.3-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
    libwayland-dev libfontconfig1-dev
  ```
- **Fedora**:
  ```bash
  sudo dnf install clang clang-devel pkgconf-pkg-config turbojpeg-devel systemd-devel \
    gstreamer1-devel gstreamer1-plugins-base-devel gstreamer1-plugins-good \
    pipewire-devel pipewire-gstreamer libxkbcommon-devel libxkbcommon-x11-devel \
    libxcb-devel wayland-devel fontconfig-devel
  ```

#### Build & Install into `~/.local`

```bash
./packaging/install-local.sh
```

Or run directly:

```bash
cargo run -p lecam-app --release
```

---

## Guides

### Virtual Camera Setup (Google Meet, OBS, Discord)

| Platform & Target App | Recommended Output | Setup |
|---|---|---|
| **Linux — Meet / Chrome / Zen / Discord** | **V4L2 loopback (`/dev/video10`)** | Install `v4l2loopback-dkms`, load `/dev/video10` from **Output → Virtual camera → Size, slate & setup** (or `sudo modprobe v4l2loopback devices=1 video_nr=10 card_label="LeCam Virtual Camera" exclusive_caps=1`), toggle **V4L2 loopback** on, and select **LeCam Virtual Camera** in your browser. |
| **Linux — OBS Studio** | **PipeWire camera** *(rootless, no kernel module)* | Toggle **PipeWire camera** on in **Output → Virtual camera**, then in OBS add **Video Capture Device (PipeWire)** → **LeCam Virtual Camera**. |
| **Windows — OBS / Chrome / Meet / Zoom / Discord** | **Windows virtual camera** *(user-mode COM DLL)* | Installed & registered automatically by the `.exe` installer (or run `register-vcam.bat` as Administrator in the portable ZIP). Toggle **Windows virtual camera** on and pick **LeCam Virtual Camera**. |
| **macOS — OBS Studio** | **Syphon Metal camera** *(`$0` zero entitlements)* | Toggle **Syphon Metal camera** on in **Output → Virtual camera**, then add a **Syphon Client** source in OBS and select **LeCam**. |

### Using Your Phone as a Webcam

Click the **Phone / Sources** button in the top bar (or search `Phone Link` in `Ctrl+K`):
1. **Phone Link (QR — Zero App)**: Start the server and scan the QR code with your phone browser over Wi-Fi, or enable **Android USB mode (`adb reverse`)** with USB Debugging enabled to stream over a USB cable (`http://127.0.0.1:8765`) with minimal latency.
2. **Larix Broadcaster (RTMP Push)**: Switch to the **Larix / RTMP** tab, start the RTMP ingest server, and paste the displayed `rtmp://<your-lan-ip>:1935/live/lecam` URL into Larix Broadcaster's Connections list.
3. **Pull Network Stream**: Switch to **Network Stream** and enter any HTTP MJPEG (e.g., IP Webcam), RTSP, or SRT URL.

### Custom Color Schemes with Matugen, Noctalia, or Pywal

Press `Alt+C` (or open **Settings → General → Color scheme**) and select **Custom (`theme.toml`)**. LeCam automatically watches `~/.config/lecam/theme.toml` and live-reloads colors whenever the file changes—no restart needed.

- Click **Copy Matugen template** inside **Settings → General** to copy a ready-to-use Material You template targeting `~/.config/lecam/theme.toml`, or click **Clone current to theme.toml** to export any built-in palette as a starting point.
- Both `[dark]` / `[light]` tables and flat top-level keys (e.g. `background`, `surface`, `primary`, `foreground`) are supported; any omitted color role automatically derives with contrast-safe foreground text.

```toml
# ~/.config/lecam/theme.toml (Matugen / Noctalia example)
name = "Matugen Dynamic"

[dark]
background = "{{colors.background.dark.hex}}"
surface = "{{colors.surface_container_low.dark.hex}}"
elevated = "{{colors.surface_container_high.dark.hex}}"
muted = "{{colors.surface_container_highest.dark.hex}}"
border = "{{colors.outline_variant.dark.hex}}"
foreground = "{{colors.on_surface.dark.hex}}"
muted_foreground = "{{colors.on_surface_variant.dark.hex}}"
primary = "{{colors.primary.dark.hex}}"
primary_foreground = "{{colors.on_primary.dark.hex}}"
danger = "{{colors.error.dark.hex}}"
```

### Custom WGSL Shaders

Drop any `.wgsl` fragment shader into `~/.config/lecam/shaders/` (or open the folder from **Effects → Effect library → Folder →** or **Settings → Diagnostics**). LeCam validates shaders with `naga` and reloads them live when edited or when clicking **Reload custom WGSL**.

### Remote Control & Automation (`lecam-cli ctl`)

When LeCam is running, it exposes a user-private (`0600`) Unix socket at `$XDG_RUNTIME_DIR/lecam.sock`. Use `lecam-cli ctl` in Hyprland/Sway keybinds, Elgato Stream Deck, Waybar, or scripts:

```bash
lecam-cli --json ctl status                          # Live status JSON
lecam-cli ctl snapshot                               # Trigger snapshot
lecam-cli ctl toggle-record                          # Start / stop recording
lecam-cli ctl toggle-vcam                            # Start / stop virtual camera
lecam-cli ctl vcam pause                             # Toggle privacy slate
lecam-cli ctl preset studio_crisp                    # Apply a camera preset
lecam-cli ctl effect background_matte toggle         # Toggle AI Background Blur
lecam-cli ctl auto-frame toggle                      # Toggle Smart Auto-Framing
lecam-cli ctl camera release                         # Release camera for OBS/Meet
```

---

## Keyboard Shortcuts

All shortcuts can be customized live in **Settings → Shortcuts** (`Ctrl+,`) using either a **single key** or a **modifier combo**. You can also add **Custom Shortcuts** to toggle any specific shader effect, apply any preset, switch cameras, cycle timer/burst/framing guide, toggle the sidebar, or cycle color schemes. Camera shortcuts only trigger on the live camera view (never while editing Settings, Gallery, or text inputs).

| Default Shortcut | Action |
|---|---|
| `Ctrl+K` | Open Quick Search / Command Palette |
| `Ctrl+,` | Open Studio Settings & Shortcuts |
| `Alt+T` | Toggle Dark / Light Mode |
| `Alt+C` | Open Color Schemes & Custom Theme (`theme.toml`) |
| `Space` | Take snapshot |
| `R` | Start / stop video recording |
| `V` | Toggle virtual camera |
| `M` | Toggle horizontal mirror |
| `B` | Toggle A/B split-screen effect comparison |
| `G` | Open / close recent captures gallery & photo lightbox |
| `Left` / `Right` | Step through captures inside the gallery |
| `F` | Toggle Focus Mode (hide chrome) |
| `H` | Toggle live performance HUD |
| `Esc` | Close active overlay, modal, or lightbox |
| `Ctrl+Q` | Quit LeCam |

---

## Headless CLI (`lecam-cli`)

In addition to live `ctl` remote control, `lecam-cli` supports standalone inspection, capture, and benchmarking:

```bash
# List cameras, loopback nodes, and microphone sources (add --json for JSON)
lecam-cli devices

# Inspect formats, resolutions, frame rates, and controls
lecam-cli inspect

# Take a snapshot or record a test clip
lecam-cli snapshot --format png
lecam-cli record --seconds 5

# Benchmark capture + GPU pipeline throughput
lecam-cli bench --seconds 5

# Run without a physical webcam using the built-in synthetic test generator
lecam-cli --synthetic bench --seconds 3
```

---

## Workspace Architecture

See [docs/architecture.md](docs/architecture.md) for deep technical details on the shared-device zero-copy GPU preview pipeline.

```text
lecam/
├── crates/
│   ├── lecam-core/      # Domain types, formats, controls, recycling FramePool
│   ├── lecam-config/    # XDG settings, theme.toml, presets, scene profiles, custom shortcuts
│   ├── lecam-capture/   # PipeWire + V4L2 capture, Phone Link QR/USB, RTMP/RTSP, Portal Screen/Image/Video sources
│   ├── lecam-gpu/       # Shared/headless wgpu pipeline, turbojpeg, WGSL effects, 3D LUTs, overlays
│   ├── lecam-ai/        # On-demand SHA-256 model manager + pure-Rust tract-onnx segmentation & face auto-framing
│   ├── lecam-output/    # Pure-Rust nnnoiseless DSP + dynamics, GStreamer recorder, PipeWire & V4L2 vcam
│   ├── lecam-engine/    # Headless coordinator, Unix-socket IPC server, & latest-wins PreviewMailbox
│   ├── lecam-app/       # Native GPUI Kit desktop studio, Quick Search, Settings, Gallery, live theme watcher
│   └── lecam-cli/       # Headless inspection, capture, benchmark, and `ctl` IPC remote control CLI
├── shaders/             # Embedded WGSL color conversion, effects, AI matte, and A/B split shaders
├── assets/              # App icons (SVG, 256px, 512px), .desktop entry, AppStream metainfo, phone_link.html
└── packaging/
    ├── flatpak/         # Flathub-ready Flatpak manifest & build guide
    ├── aur/             # Arch Linux PKGBUILD & PKGBUILD-bin
    └── install-local.sh # Local ~/.local installer script
```

## License

Licensed under the [MIT License](LICENSE).
