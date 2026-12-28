<div align="center">
  <img src="assets/lecam-logo.png" alt="LeCam Logo" width="140" />

  <h1>LeCam</h1>
  <p><strong>Native, GPU-accelerated Linux webcam studio built with Rust &amp; GPUI Kit</strong></p>
  <p>Wayland &amp; X11 native · Zero webviews · Multi-app PipeWire capture · WGSL shaders · Built-in RNNoise · Virtual Camera</p>

  <p>
    <a href="https://github.com/Lavn1sh/lecam/actions/workflows/ci.yml"><img src="https://github.com/Lavn1sh/lecam/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
    <a href="https://github.com/Lavn1sh/lecam/releases"><img src="https://img.shields.io/github/v/release/Lavn1sh/lecam?include_prereleases&amp;label=release" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-e9c16c.svg" alt="MIT License" /></a>
  </p>
</div>

---

LeCam is a fast, native desktop webcam studio for Linux written in **Rust** using **GPUI Kit (`gpui-fast`)** and **shared-device `wgpu`**. It renders directly on the GPU with no Electron or webview overhead, combining deep camera hardware controls, real-time WGSL shader effects, built-in neural microphone denoising, hardware-accelerated video recording, and virtual camera outputs for OBS, browsers, and video conferencing apps.

## Features

### Native GPU Pipeline & Multi-App Capture
- **Zero-Copy Shared-GPU Preview**: Shares GPUI's active `wgpu::Device` and `wgpu::Queue` (`WgpuDynamicTexture`) to decode, convert (`YUYV`/`NV12`/`I420`/`MJPEG`), and apply effects directly on GPU without GPU→CPU→GPU round-trips, with automatic fallback and device-loss recovery.
- **Multi-App PipeWire Capture + Live V4L2 Controls**: Automatically streams physical cameras through PipeWire (`Video/Source`) when managed by WirePlumber so multiple PipeWire apps can share the camera, while preserving direct V4L2 `VIDIOC_G_CTRL`/`VIDIOC_S_CTRL` hardware controls (Exposure, Focus, Gain, White Balance, Zoom) and falling back seamlessly to direct V4L2 `mmap` when PipeWire is absent.
- **One-Click Camera Release & Hotplug**: Instantly release/reconnect the active camera from the top bar, plus automatic `udev` hotplug detection and warm device switching.

### Controls, Effects & Presets
- **Hardware UVC Controls & Software Fallbacks**: Full extended V4L2 control enumeration (`VIDIOC_QUERY_EXT_CTRL`) with live auto-mode flag updates, per-setting modified indicators, and one-click per-setting resets.
- **Real-Time WGSL Shader Stack**: Modular, collapsible GPU effect pipeline including **Color Grade**, **Tone Curves**, **3D `.cube` LUTs**, **Monochrome/Sepia**, **Unsharp Mask**, **Bilateral Denoise**, **Gaussian Blur**, **Vignette**, **Film Grain**, **Digital PTZ & Rotate**, **Pixelate**, **Edge Glow**, **CRT Scanlines**, and **Chroma Key**.
- **Draggable A/B Split Comparison**: Drag the split-screen divider directly on the video stage to compare the unprocessed camera feed against active effects in real time.
- **Live Custom Shaders**: Drop `.wgsl` fragment shaders into `~/.config/lecam/shaders/` — validated with `naga` and hot-reloaded live.
- **Built-In Presets & Scene Profiles**: Comes with 5 distinct looks (**Natural**, **Studio Crisp**, **Warm Cinema**, **Low Light Boost**, **Classic B&W**) and scene profiles (**Meeting**, **Streaming**, **Low Light**) persisted per camera in `~/.config/lecam/`.

### Recording, Built-In RNNoise & Hybrid Gallery
- **Built-In Pure-Rust RNNoise Speech Denoising**: Embeds `nnnoiseless` (pure-Rust port of Xiph RNNoise, zero external C libraries) paired with an 85 Hz 2nd-order Butterworth high-pass filter, 200 ms neural VAD grace period, and smooth hysteresis gate—stripping fan, keyboard, and room noise while keeping speech clean.
- **Resilient Hardware-to-Software Recording**: Records to **MKV**, **Fragmented MP4**, or **WebM** via GStreamer (`vah264enc`, `nvh264enc`, `vaav1enc`, etc.) with automatic runtime health verification and transparent fallback to software encoders (`x264enc`, `openh264enc`, `vp9enc`) if a GPU driver fails.
- **On-Demand Microphone Access**: LeCam only opens your microphone while actively recording or inspecting the **Output** tab—never holding your mic open while idle or in calls.
- **Snapshots & Hybrid In-App Lightbox**: Capture **PNG**, **JPEG**, or **WebP** snapshots with countdown timers (`0s`–`10s`), burst mode (`1×`–`20×`), and Wayland/X11 clipboard copy. View photos immediately in the built-in GPU lightbox (`G`), open recorded videos in your system player, or highlight files directly in your file manager (`org.freedesktop.FileManager1`).

### Dual Virtual Cameras & Studio Ergonomics
- **V4L2 Loopback (`/dev/video10`)**: Kernel virtual webcam output with explicit 30 fps `VIDIOC_S_PARM`, instant startup seed frames, and automatic keep-alive frames—recommended for **Google Meet**, **Chrome/Brave**, **Zen/Firefox**, and **Discord**.
- **Rootless PipeWire Virtual Camera**: Publishes `LeCam Virtual Camera` (`YUY2`, `NV12`, `BGRx`, `BGRA`, `RGBA`) directly into PipeWire for **OBS Studio** (`Video Capture Device (PipeWire)`) and PipeWire-enabled browsers without requiring kernel modules.
- **Live Close Guard & Diagnostics**: Remembers window dimensions, minimizes instead of quitting while a virtual camera is live (configurable), prompts before aborting an active recording, writes rolling logs to `~/.local/state/lecam/lecam.log`, and provides a one-click **Copy diagnostics** bundle under **Camera → Formats & hardware details**.

---

## Installation (Linux)

Prebuilt packages are built automatically on GitHub Actions and published on the [**Releases**](https://github.com/Lavn1sh/lecam/releases) page.

### 1. Flatpak (Universal Linux — Recommended)

Download `org.lecam.LeCam-x86_64.flatpak` from [GitHub Releases](https://github.com/Lavn1sh/lecam/releases):

```bash
flatpak install --user org.lecam.LeCam-x86_64.flatpak
flatpak run org.lecam.LeCam
```

*(Flatpak uses `org.freedesktop.Platform//24.08`, which bundles GStreamer, Opus, VA-API, PipeWire, and Vulkan out of the box.)*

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
  # Optional: hardware encoders & virtual camera loopback
  sudo pacman -S gst-plugins-bad gst-plugins-ugly v4l2loopback-dkms linux-headers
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

## Virtual Camera Setup (Google Meet, OBS, Discord)

| Target App | Recommended Output | Setup |
|---|---|---|
| **Google Meet / Chrome / Brave / Zen / Discord** | **V4L2 loopback (`/dev/video10`)** | Install `v4l2loopback-dkms`, load `/dev/video10` from **Output → Virtual camera** (or `sudo modprobe v4l2loopback devices=1 video_nr=10 card_label="LeCam Virtual Camera" exclusive_caps=1`), toggle **V4L2 loopback** on, and select **LeCam Virtual Camera** in your browser. |
| **OBS Studio** | **PipeWire camera** *(rootless, no kernel module)* | Toggle **PipeWire camera** on in **Output → Virtual camera**, then in OBS add **Video Capture Device (PipeWire)** → **LeCam Virtual Camera**. |

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Space` | Take snapshot |
| `R` | Start / stop video recording |
| `V` | Toggle virtual camera |
| `M` | Toggle horizontal mirror |
| `B` | Toggle A/B split-screen effect comparison |
| `G` | Open / close recent captures gallery & photo lightbox |
| `Left` / `Right` | Step through captures inside the gallery |
| `Esc` | Close active overlay or lightbox |
| `F` | Toggle compact preview-only mode |
| `H` | Toggle live performance HUD |
| `Ctrl+Q` | Quit LeCam |

---

## Headless CLI (`lecam-cli`)

LeCam ships a companion CLI for scripting, diagnostics, and CI benchmarks:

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
│   ├── lecam-config/    # XDG settings, per-device presets, scene profiles (TOML)
│   ├── lecam-capture/   # Multi-app PipeWire + V4L2 mmap/UVC controls, udev hotplug
│   ├── lecam-gpu/       # Shared/headless wgpu pipeline, turbojpeg, WGSL effects, 3D LUTs
│   ├── lecam-output/    # Pure-Rust nnnoiseless DSP, GStreamer recorder, PipeWire & V4L2 vcam
│   ├── lecam-engine/    # Headless coordinator & latest-wins PreviewMailbox
│   ├── lecam-app/       # Native GPUI Kit desktop application, gallery, diagnostics
│   └── lecam-cli/       # Headless inspection, capture, and benchmark CLI
├── shaders/             # Embedded WGSL color conversion, effects, and A/B split shaders
├── assets/              # App icons (SVG, 256px, 512px), .desktop entry, AppStream metainfo
└── packaging/
    ├── flatpak/         # Flathub-ready Flatpak manifest & build guide
    ├── aur/             # Arch Linux PKGBUILD & PKGBUILD-bin
    └── install-local.sh # Local ~/.local installer script
```

## License

Licensed under the [MIT License](LICENSE).
