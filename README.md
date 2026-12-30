<div align="center">
  <img src="assets/lecam-logo.png" alt="LeCam Logo" width="140" />

  <h1>LeCam</h1>
  <p><strong>Native, GPU-accelerated cross-platform webcam studio for Linux, Windows &amp; macOS — built in Rust &amp; GPUI Kit</strong></p>
  <p>Zero webviews · Native OS capture &amp; hardware encoding · Real-time WGSL shaders · On-demand pure-Rust AI · iPhone &amp; Android Phone Link / RTMP / Screen sources · Studio RNNoise Vocal DSP · Virtual Camera · Live <code>theme.toml</code> sync</p>

  <p>
    <a href="https://github.com/Lavn1sh/lecam/actions/workflows/ci.yml"><img src="https://github.com/Lavn1sh/lecam/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
    <a href="https://github.com/Lavn1sh/lecam/releases"><img src="https://img.shields.io/github/v/release/Lavn1sh/lecam?include_prereleases&amp;label=release" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-e9c16c.svg" alt="MIT License" /></a>
  </p>
</div>

---

LeCam is a fast, native desktop webcam studio for **Linux**, **Windows 10/11**, and **macOS 13+** written in **Rust** with **GPUI Kit (`gpui-fast`)** and **`wgpu`** (Vulkan, DirectX 12, Metal). It renders directly on the GPU with zero Electron, Chromium, or webview overhead — combining native camera capture and hardware controls, a modular WGSL shader pipeline, optional on-demand local AI, smartphone/RTMP/screen virtual inputs, pure-Rust RNNoise studio microphone DSP, hardware-accelerated video recording, virtual camera outputs, remote IPC scripting, and customizable themes.

## Table of Contents

- [Platform Feature Matrix](#platform-feature-matrix)
- [Features Overview](#features-overview)
- [Installation](#installation)
  - [Windows (10 & 11, x86_64)](#windows-10--11-x86_64)
  - [macOS (Apple Silicon arm64, macOS 13+)](#macos-apple-silicon-arm64-macos-13)
  - [Linux (Flatpak, Arch/AUR, .deb, .rpm)](#linux-flatpak-archaur-deb-rpm)
- [Guides & How-To](#guides--how-to)
  - [Virtual Camera Setup (Meet, Zoom, Discord, OBS)](#virtual-camera-setup-meet-zoom-discord-obs)
  - [Using Your Phone as a Webcam (Android & iPhone)](#using-your-phone-as-a-webcam-android--iphone)
  - [Virtual Input Sources (Screen Share, Image, Video)](#virtual-input-sources-screen-share-image-video)
  - [Recording, Microphone Studio DSP & Snapshots](#recording-microphone-studio-dsp--snapshots)
  - [Effects, 3D LUTs, Overlays & Custom WGSL Shaders](#effects-3d-luts-overlays--custom-wgsl-shaders)
  - [On-Demand Local AI (Background Blur & Auto-Framing)](#on-demand-local-ai-background-blur--auto-framing)
  - [Color Schemes & Live Wallpaper Sync (Matugen / Noctalia / Pywal)](#color-schemes--live-wallpaper-sync-matugen--noctalia--pywal)
  - [Workspace Customization & Quick Search (`Ctrl+K`)](#workspace-customization--quick-search-ctrlk)
- [Keyboard Shortcuts](#keyboard-shortcuts)
- [CLI & Remote Control (`lecam-cli`)](#cli--remote-control-lecam-cli)
- [Building from Source](#building-from-source)
- [Troubleshooting & FAQ](#troubleshooting--faq)
- [Workspace Architecture](#workspace-architecture)
- [License](#license)

---

## Platform Feature Matrix

Every platform uses its **native OS media APIs** — zero bundled FFmpeg/GStreamer bloat on Windows or macOS, and zero paid certificates required.

| Capability | Linux | Windows 10 / 11 | macOS 13+ (Apple Silicon) |
|---|---|---|---|
| **Camera Capture & UVC Controls** | PipeWire + V4L2 (`mmap`, hotplug) | Media Foundation (`IAMCameraControl` + `IAMVideoProcAmp`) | AVFoundation (`AVCaptureDevice`) |
| **GPU Shader Pipeline** | `wgpu` Vulkan (Zero-Copy Shared Device) | `wgpu` DirectX 12 / Vulkan | `wgpu` Metal |
| **Video Recording** | GStreamer (VA-API / NVENC / x264) — `.mkv`, `.mp4`, `.webm` | Media Foundation `IMFSinkWriter` (HW H.264 / HEVC + AAC) — `.mp4` | `AVAssetWriter` / VideoToolbox (HW H.264 / HEVC + AAC) — `.mp4` |
| **Microphone Capture & Studio DSP** | PipeWire / PulseAudio + built-in pure-Rust RNNoise + Dynamics | WASAPI + built-in pure-Rust RNNoise + Dynamics | CoreAudio + built-in pure-Rust RNNoise + Dynamics |
| **Virtual Camera Output** | V4L2 Loopback (`/dev/video10`) + Rootless PipeWire | User-Mode DirectShow COM DLL (`lecam_vcam_win.dll`) | Syphon Metal (`IOSurface` zero-copy for OBS Studio) |
| **Phone Link (QR & USB)** | Pure-Rust HTTPS QR (Android & iOS) + `adb reverse` USB | Pure-Rust HTTPS QR (Android & iOS) + 1-click ADB USB | Pure-Rust HTTPS QR (Android & iOS) + `adb reverse` USB |
| **RTMP Push Ingest (Larix / OBS / Moblin)** | Pure-Rust RTMP + GStreamer HW H.264 decode | Pure-Rust RTMP + Media Foundation H.264 MFT (low-latency) | Pure-Rust RTMP + Apple VideoToolbox HW H.264 decode |
| **Desktop / Screen Virtual Input** | `xdg-desktop-portal` + PipeWire | Win32 GDI Desktop Capture | ScreenCaptureKit |
| **Local AI (Blur & Auto-Framing)** | On-demand pure-Rust `tract-onnx` (SHA-256 verified) | On-demand pure-Rust `tract-onnx` (SHA-256 verified) | On-demand pure-Rust `tract-onnx` (SHA-256 verified) |
| **IPC Remote Control (`lecam-cli ctl`)** | Unix Socket (`$XDG_RUNTIME_DIR/lecam.sock`) | Windows Named Pipe (`\\.\pipe\lecam-ctl-<user>`) | Unix Socket (`/tmp/lecam-<uid>.sock`) |

---

## Features Overview

- **Native GPU Pipeline**: Real-time `YUYV` / `NV12` / `I420` / `MJPEG` / `RGBA` decoding and modular WGSL shader passes on Vulkan, DirectX 12, or Metal with automatic device-loss recovery.
- **Organized Hardware & Sensor Controls**: Lens, Exposure, Focus, Gain, Zoom, and Pan/Tilt controls live in **Camera**; sensor Brightness, Contrast, Saturation, Hue, Gamma, Sharpness, and White Balance live alongside GPU looks in **Effects**.
- **Color & Exposure Assist**: One-click **Gray-World Auto White Balance**, preview-only **Overexposure Zebra Stripes** (>94% luma), **Live 10 Hz Luminance Histogram**, **Framing Guides** (`3×3` Rule of Thirds, Center Crosshair, `9:16` Vertical Safe Zone), and **draggable A/B Split-Screen Compare**.
- **Variable-Frame-Rate (VFR) Lip-Sync Recording**: Wall-clock timestamping anchors audio and video together on the first frame and excludes pause intervals, preventing audio/video drift or sped-up playback even when webcams drop FPS in dim light or under AI blur.
- **Studio Vocal Chain (Zero External C Libraries)**: Pure-Rust **RNNoise** (`nnnoiseless`) neural denoiser + 85 Hz Butterworth high-pass rumble filter + smooth hysteresis noise gate + 3:1 soft-knee vocal compressor + `-1 dBFS` brickwall peak limiter, with 1-click presets (**Natural**, **Broadcast**, **Noisy Room**, **Raw**).
- **On-Demand Microphone & One-Click Camera Release**: LeCam only opens your mic while actively recording or inspecting the **Output** tab, and lets you release/reconnect the physical camera with one click in the top bar.
- **Hybrid Gallery & Photo Lightbox**: Capture **PNG**, **JPEG**, **WebP**, or **AVIF** stills with self-timer (`0s–10s`), burst mode (`1×–10×`), and clipboard copy. Inspect photos directly inside LeCam's built-in lightbox (`G`), open recordings in your system player, or reveal any file in your file manager.
- **Precision Studio UI**: 9 built-in Dark + Light color schemes + live-reloading `theme.toml`, resizable & drag-to-dock Left/Right sidebar, `85%–145%` UI font scaling, calibrated sliders with tick marks + click-to-type numeric entry + hover `(i)` tooltips, auto-scrolling **`Ctrl+K` Quick Search**, and customizable single-key or combo shortcuts.

---

## Installation

Prebuilt packages for **Windows**, **macOS**, and **Linux** are published on [**GitHub Releases**](https://github.com/Lavn1sh/lecam/releases) alongside SHA-256 checksums.

### Windows (10 & 11, x86_64)

- **Installer (Recommended)**: Download `lecam-v*-windows-x86_64-setup.exe` from [GitHub Releases](https://github.com/Lavn1sh/lecam/releases). It installs `lecam.exe`, `lecam-cli.exe`, and automatically registers the user-mode **LeCam Virtual Camera** DLL (`lecam_vcam_win.dll`) for Chrome, Google Meet, Discord, Zoom, Teams, and OBS Studio — no kernel driver or GStreamer install needed.
- **Portable ZIP**: Download `lecam-v*-windows-x86_64.zip`, extract, and launch `lecam.exe`. To register the Virtual Camera, right-click `register-vcam.bat` → **Run as administrator** (or click **Register Virtual Camera DLL** in **Output → Virtual camera**).
- **Scoop / Winget**: Ready-to-use manifests live in [`packaging/windows/scoop/lecam.json`](packaging/windows/scoop/lecam.json) and [`packaging/windows/winget/Lavn1sh.LeCam.yaml`](packaging/windows/winget/Lavn1sh.LeCam.yaml).
- **SmartScreen note**: LeCam is open-source without a paid EV code-signing certificate. If Windows SmartScreen says *"Windows protected your PC"*, click **More info → Run anyway** (you can verify the file against `SHA256SUMS-windows.txt`).

### macOS (Apple Silicon `arm64`, macOS 13+)

- **DMG Installer**: Download `lecam-v*-macos-arm64.dmg` from [GitHub Releases](https://github.com/Lavn1sh/lecam/releases), mount it, and drag **LeCam.app** into **Applications**.
- **First-launch Gatekeeper note**: Because LeCam is ad-hoc signed without a paid Apple Developer ID, if macOS reports *"LeCam is damaged / cannot be verified"*, remove the quarantine attribute once in Terminal:
  ```bash
  xattr -dr com.apple.quarantine /Applications/LeCam.app
  ```
- **Homebrew Cask template**: [`packaging/macos/lecam.rb`](packaging/macos/lecam.rb).

### Linux (Flatpak, Arch/AUR, `.deb`, `.rpm`)

- **Flatpak (Universal Linux — Recommended)**:
  ```bash
  flatpak install --user org.lecam.LeCam-x86_64.flatpak
  flatpak run org.lecam.LeCam
  ```
  *(Uses `org.freedesktop.Platform//25.08`, bundling GStreamer, VA-API, PipeWire, and Vulkan out of the box.)*
- **Arch Linux / EndeavourOS / CachyOS / Manjaro (AUR)**:
  ```bash
  git clone https://github.com/Lavn1sh/lecam.git
  cd lecam/packaging/aur
  makepkg -si -p PKGBUILD-bin   # prebuilt binary, or `makepkg -si` to build from source
  ```
- **Ubuntu / Debian (`.deb`)**:
  ```bash
  sudo apt install ./lecam_*_amd64.deb
  ```
- **Fedora / openSUSE (`.rpm`)**:
  ```bash
  sudo dnf install ./lecam-*.x86_64.rpm
  ```

---

## Guides & How-To

### Virtual Camera Setup (Meet, Zoom, Discord, OBS)

Open **Output → Virtual camera** in the sidebar (or press `V` for quick toggle):

| OS & Target App | Output to Enable | Setup Steps |
|---|---|---|
| **Windows** (OBS, Chrome, Meet, Zoom, Discord, Teams) | **Windows virtual camera** | Registered automatically by the `.exe` installer. For portable ZIPs, run `register-vcam.bat` as Administrator (or click **Register Virtual Camera DLL** inside LeCam). Toggle it on and select **LeCam Virtual Camera** in your app. |
| **Linux — Browsers & Calls** (Meet, Chrome, Brave, Zen, Firefox, Discord) | **V4L2 loopback (`/dev/video10`)** | Install `v4l2loopback-dkms`, click **Load loopback module** inside **Output → Virtual camera → Size, slate & setup** (or run `sudo modprobe v4l2loopback devices=1 video_nr=10 card_label="LeCam Virtual Camera" exclusive_caps=1`), toggle **V4L2 loopback** on, and pick **LeCam Virtual Camera**. |
| **Linux — OBS Studio** | **PipeWire camera** *(rootless)* | Toggle **PipeWire camera** on — no kernel module needed. In OBS Studio, add **Video Capture Device (PipeWire)** and select **LeCam Virtual Camera**. |
| **macOS — OBS Studio** | **Syphon Metal camera** *(zero entitlements)* | Toggle **Syphon Metal camera** on. In OBS Studio, add a **Syphon Client** source and pick **LeCam** for 60 fps zero-copy sharing. *(An optional Xcode `CMIOExtensionProvider` scaffold for system-wide macOS webcam sharing is also included in [`packaging/macos/LeCamCameraExtension/`](packaging/macos/LeCamCameraExtension/).)* |

- **Privacy Slate & Output Scaling**: Expand **Size, slate & setup** to pause the virtual camera feed onto a clean slate or custom image (PNG/JPEG/WebP), or scale/crop output to `Match`, `720p`, `1080p`, `480p`, or `9:16` vertical.

### Using Your Phone as a Webcam (Android & iPhone)

Click the **Phone / Sources** button in the top bar (or press `Ctrl+K` → search `Phone Link`). LeCam supports **three** ways to connect your smartphone — all with full GPU filters, AI blur, recording, and Virtual Camera output:

#### 1. Phone Link (QR — Zero App Required, Android & iPhone)
- **Wi-Fi (Android & iPhone)**: Open the **Phone Link (QR)** tab and scan the QR code with your phone's camera app. LeCam generates a local pure-Rust ECDSA P-256 HTTPS certificate (`https://<lan-ip>:8765`, zero `openssl` dependency) so both **iOS Safari** and **Android Chrome** grant camera permission.
  - *First-time browser notice*: Because the certificate is local & self-signed, tap **Show Details → Visit this website** (iOS Safari) or **Advanced → Proceed** (Android Chrome), then tap **Start Camera**.
- **Wired Android USB Mode (Ultra-Low Latency, Zero Wi-Fi Jitter)**:
  1. Enable **USB Debugging** on your Android phone and plug in a USB cable.
  2. Toggle **Android USB mode (`adb reverse`)** on inside the Phone Link modal.
  3. If `adb` isn't installed yet, click LeCam's **1-Click Install Android Platform-Tools** button (automatically downloads Google's official `platform-tools` into LeCam's data directory — no manual PATH editing).
  4. Open `http://127.0.0.1:8765` in Chrome on your phone (plain HTTP over USB loopback — no HTTPS prompt needed).

#### 2. Larix Broadcaster / Mobile OBS / Moblin (RTMP Push — Android & iPhone, All OSes)
Works natively on **Linux** (GStreamer HW decode), **Windows** (Media Foundation low-latency H.264 MFT), and **macOS** (Apple VideoToolbox HW decode):
1. Switch to the **Larix / RTMP** tab — LeCam starts a local pure-Rust RTMP server and shows `rtmp://<your-lan-ip>:1935/live/lecam`.
2. In **Larix Broadcaster** (iOS/Android), **Moblin** (iOS), or **OBS**, add a new connection with that exact URL (**Mode: Video only**, **Codec: H.264 / AVC**).
3. Tap **Start** on your phone — LeCam automatically receives the hardware-decoded H.264 feed and switches to it.

#### 3. Pull Network Stream (IP Webcam, DroidCam, RTSP / HTTP MJPEG / SRT)
Switch to the **Network Stream** tab, give the camera a name, and paste any `http://.../video` (IP Webcam / DroidCam MJPEG), `rtsp://...`, or `srt://...` URL. Saved network cameras stay accessible directly in your top-bar device switcher.

### Virtual Input Sources (Screen Share, Image, Video)

Click the **Phone / Sources** button → **Virtual Sources** tab (or press `Ctrl+K` → `Screen Share`):
- **Desktop Screen / Window Share**: Stream your screen through LeCam's shaders, overlays, and Virtual Camera (Portal/PipeWire on Linux, GDI on Windows, ScreenCaptureKit on macOS).
- **Static Image or Looping Video File**: Browse for any image (`PNG` / `JPEG` / `WebP`) or video file to use as a live camera source (useful for testing LUTs, overlays, or displaying holding screens on a call).

### Recording, Microphone Studio DSP & Snapshots

Open the **Output** tab in the sidebar:
- **Container & Codec**:
  - **Windows & macOS**: Defaults cleanly to native hardware-accelerated **MP4** (`H.264` or `HEVC` + `48 kHz AAC`).
  - **Linux**: Defaults to crash-safe **MKV** and also supports **Fragmented MP4** and **WebM**, with **Auto HW** (NVENC / VA-API), `H.264`, `HEVC`, `AV1`, `VP9`, and automatic software fallback.
- **Bitrate & Pause/Resume**: Choose `3M`, `6M`, `12M`, or `20M` bitrate, pause/resume mid-recording without splitting the file, and rely on wall-clock VFR timestamps so audio and video always remain locked in sync.
- **Studio Microphone DSP**: Pick any system microphone, monitor the live dBFS level bar, and pick a 1-click preset (**Natural**, **Broadcast**, **Noisy Room**, **Raw**) — or expand **Audio DSP tuning** to dial in RNNoise suppression strength, gate threshold (`-60` to `-10 dB`), 85 Hz rumble filter, 3:1 vocal compressor, and `-1 dBFS` peak limiter.
- **Snapshots & Gallery**: Choose **PNG**, **JPEG**, **WebP**, or **AVIF**; adjust **Self-Timer** (`0s` / `3s` / `5s` / `10s`) and **Burst Count** (`1×` / `3×` / `5×` / `10×`) directly from the stage dock or Output tab; optionally copy every snapshot to your clipboard; and press `G` to open the built-in photo lightbox.

### Effects, 3D LUTs, Overlays & Custom WGSL Shaders

Open the **Effects** tab in the sidebar:
- **Modular Stack**: Click **Add effect** at the top to add shaders; reorder effects with up/down arrows, collapse/expand individual effect cards, reset single parameters or whole cards, and drag the **A/B Split Compare** divider (`B`) right on the video canvas.
- **Built-in GPU Effects**:
  - *AI & Matte*: **AI Background Blur & Matte** (Bokeh Blur, Virtual Background Image, Studio Desaturate, Dark Studio)
  - *Color & Tone*: **Color Grade**, **Tone Curves**, **3D `.cube` LUT**, **Monochrome / Sepia**, **Chroma Key**
  - *Detail & Lens*: **Unsharp Mask**, **Bilateral Denoise**, **Gaussian Blur**, **Vignette**, **Film Grain**, **Digital PTZ & Rotate**
  - *Overlays & Stylize*: **Corner Watermark** (independent image & placement), **Full-Frame Border Overlay** (independent image & opacity), **Pixelate**, **Edge Glow**, **CRT Scanlines**
- **Hardware Sensor Image Controls**: Expand **Camera image & color tuning** at the bottom of the Effects tab for direct hardware Brightness, Contrast, Saturation, Sharpness, Gamma, and White Balance (or search any control by name in `Ctrl+K` to jump straight to it).
- **Custom WGSL Shaders**: Drop `.wgsl` fragment shaders into your LeCam shaders folder (`~/.config/lecam/shaders/` on Linux, `%APPDATA%\LeCam\shaders\` on Windows, `~/Library/Application Support/LeCam/shaders/` on macOS — click **Folder →** in the Effect Library or **Settings → Diagnostics**). LeCam validates shaders with `naga` and hot-reloads them live.
- **Presets & Scene Profiles**: Switch to the **Presets** tab for 5 built-in looks (**Natural**, **Studio Crisp**, **Warm Cinema**, **Low Light Boost**, **Classic B&W**) with live rendered GPU thumbnail swatches, save your own per-camera presets, and bind global **Scene Profiles** (**Meeting**, **Streaming**, **Low Light**).

### On-Demand Local AI (Background Blur & Auto-Framing)

AI models are **never bundled** in the binary and run **100% locally on CPU** via pure-Rust `tract-onnx` on a background thread so preview FPS stays smooth:
- **AI Background Blur & Matte** *(452 KB Selfie Segmentation ONNX)*: Add the effect in **Effects** — LeCam prompts once to download the SHA-256 verified weights into your local models folder. Supports both landscape webcams and portrait phone streams, with **Virtual Background Image** (`PNG` / `JPEG` / `WebP`).
- **Smart Auto-Framing (Center Stage)** *(1.3 MB UltraFace-320 ONNX)*: Enable in **Camera → Smart Auto-Framing** to automatically pan and zoom smoothly around faces with configurable **Tightness** (Wide / Medium / Close), **Speed** (Calm / Balanced / Snappy), and **Headroom**.
- Manage or delete downloaded weights anytime in **Settings → Diagnostics → On-Demand AI Models**.

### Color Schemes & Live Wallpaper Sync (Matugen / Noctalia / Pywal)

Press `Alt+C` (or open **Settings → General → Color scheme**):
- **9 Built-in Dark + Light Schemes**: **LeCam Gold** (Default), **Catppuccin** (Mocha / Latte), **Gruvbox**, **Tokyo Night** (Night / Day), **Nord**, **Rosé Pine** (Main / Dawn), **Everforest**, **Kanagawa** (Wave / Lotus), and **Solarized**.
- **Custom `theme.toml` with Live Hot-Reload**: Select **Custom (`theme.toml`)** and LeCam automatically watches your `theme.toml` file, updating colors immediately on save with zero restart.
  - Click **Copy Matugen template** in **Settings → General** for a drop-in Material You template, or **Clone current to theme.toml** to customize any built-in palette.
  - Supports both `[dark]` / `[light]` tables and flat top-level keys; omitted roles derive automatically with contrast-safe foreground text.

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

### Workspace Customization & Quick Search (`Ctrl+K`)

- **`Ctrl+K` Quick Search**: Search any effect, camera control (e.g. `Brightness`, `Exposure`, `Focus`), color scheme, settings section (`Font Size`, `Capture Folders`, `AI Models`), preset, camera source, or action. Pressing **Enter** automatically opens the right tab or Settings section, expands its collapsible panel, **scrolls directly to that exact setting**, and highlights it.
- **Resizable & Drag-to-Dock Sidebar**: Drag the inner border of the sidebar to resize (`320–640 px`), or grab the grip handle (`⋮⋮`) next to the tab bar to drag-and-drop the sidebar between **Left** and **Right**.
- **Interface Font Scaling**: Adjust UI text size (`85%–145%`) via Small / Default / Large / XL presets or `−`/`+` 5% steps in **Settings → General**.
- **Calibrated Sliders**: Every slider features a tick scale, default anchor notch, 1-step `−`/`+` buttons, click-to-type exact numeric entry, hover `(i)` descriptions, and individual reset buttons.

---

## Keyboard Shortcuts

Rebind any built-in shortcut or create **Custom Shortcuts** (single key or modifier combo) to toggle specific shader effects, apply presets, switch cameras, or trigger studio features in **Settings → Shortcuts** (`Ctrl+,`). Live camera shortcuts are strictly scoped so they never fire while inside Settings, Gallery, Quick Search, or text fields.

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
| `F` | Toggle Focus Mode (hide UI chrome) |
| `H` | Toggle live performance HUD |
| `Esc` | Close active overlay, modal, or lightbox |
| `Ctrl+Q` | Quit LeCam |

---

## CLI & Remote Control (`lecam-cli`)

### Live IPC Remote Control (`lecam-cli ctl`)

While LeCam is running, it listens on a user-private local IPC channel (`$XDG_RUNTIME_DIR/lecam.sock` on Linux, `/tmp/lecam-<uid>.sock` on macOS, `\\.\pipe\lecam-ctl-<user>` on Windows) for Hyprland/Sway keybinds, Elgato Stream Deck, Waybar, AutoHotkey, or shell scripts:

```bash
lecam-cli --json ctl status                          # Live JSON status (camera, FPS, rec, vcam)
lecam-cli ctl snapshot                               # Take snapshot
lecam-cli ctl toggle-record                          # Start / stop recording
lecam-cli ctl toggle-vcam                            # Start / stop virtual camera
lecam-cli ctl vcam pause                             # Toggle privacy slate
lecam-cli ctl preset studio_crisp                    # Apply a camera preset
lecam-cli ctl effect background_matte toggle         # Toggle AI Background Blur
lecam-cli ctl auto-frame toggle                      # Toggle Smart Auto-Framing
lecam-cli ctl camera release                         # Release physical camera for OBS/Meet
```

### Standalone Headless CLI

```bash
lecam-cli devices                  # List cameras, virtual outputs, and microphones (add --json)
lecam-cli inspect                  # Inspect supported resolutions, FPS, pixel formats, and controls
lecam-cli snapshot --format png    # Capture a still photo headlessly
lecam-cli record --seconds 5       # Record a 5-second test video
lecam-cli bench --seconds 5        # Benchmark capture + GPU pipeline throughput
lecam-cli --synthetic bench        # Run without a physical webcam using the synthetic test feed
```

---

## Building from Source

### Linux

Install system dependencies:

- **Arch Linux**:
  ```bash
  sudo pacman -S rust clang pkgconf libjpeg-turbo gstreamer gst-plugins-base \
    gst-plugins-good gst-plugin-pipewire libpipewire systemd-libs libxkbcommon \
    libxcb wayland vulkan-icd-loader
  # Optional: hardware encoders, virtual camera loopback, wired Android USB Phone Link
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
    pipewire-devel pipewire-gstreamer libxkbcommon-devel libxkbcommon-x11-dev \
    libxcb-devel wayland-devel fontconfig-devel
  ```

Build & install into `~/.local` (or run directly):
```bash
./packaging/install-local.sh
# or:
cargo run -p lecam-app --release
```

### Windows

Requires Rust (MSVC toolchain), Visual Studio Build Tools (C++ desktop workload), and `cmake` + `nasm` (for `libjpeg-turbo` build):
```powershell
cargo build --release -p lecam-app -p lecam-cli
```
To also build the optional user-mode DirectShow Virtual Camera DLL (`lecam_vcam_win.dll`) from an x64 Native Tools Command Prompt:
```bat
cl /LD /O2 /EHsc /DUNICODE /D_UNICODE packaging\windows\vcam-dll\lecam_vcam_win.cpp /Fe:lecam_vcam_win.dll /link /DEF:packaging\windows\vcam-dll\lecam_vcam_win.def ole32.lib oleaut32.lib uuid.lib advapi32.lib user32.lib strmiids.lib
```

### macOS

Requires Xcode Command Line Tools (`xcode-select --install`), Rust (`aarch64-apple-darwin`), and `cmake` (`brew install cmake`):
```bash
cargo build --release -p lecam-app -p lecam-cli
./packaging/macos/bundle-dmg.sh   # optional: builds LeCam.app + LeCam.dmg
```

---

## Troubleshooting & FAQ

- **Another app (OBS / Chrome / Meet) can't open my webcam while LeCam is open**
  - *Recommended*: Enable LeCam's **Virtual Camera** (`V`) and select **LeCam Virtual Camera** in OBS/Meet/Zoom so every app gets your processed feed simultaneously.
  - *Or* click the **Release Camera** toggle in LeCam's top bar (or run `lecam-cli ctl camera release`) to temporarily yield the physical camera without closing LeCam. On Linux with PipeWire + WirePlumber, LeCam also automatically captures via PipeWire for multi-app camera sharing.
- **Windows: "LeCam Virtual Camera" doesn't appear in Chrome / Meet / OBS / Discord**
  - If you used the portable ZIP, right-click `register-vcam.bat` → **Run as administrator** (or click **Register Virtual Camera DLL** in **Output → Virtual camera**), then restart your browser/OBS.
- **Windows: SmartScreen warning on installer/exe**
  - Click **More info → Run anyway**. Releases are built directly from public GitHub Actions workflows and include `SHA256SUMS-windows.txt`.
- **macOS: "LeCam is damaged and can't be opened" or camera/mic stays blank**
  - Run `xattr -dr com.apple.quarantine /Applications/LeCam.app` once after copying to Applications.
  - Verify **System Settings → Privacy & Security → Camera** and **Microphone** allow **LeCam**, then reopen LeCam.
- **iPhone Safari shows a certificate warning when scanning the Phone Link QR code**
  - Expected for local LAN HTTPS! Tap **Show Details → Visit this website** once to allow camera access over your local Wi-Fi, or use **Larix Broadcaster / Moblin** via the **Larix / RTMP** tab for native H.264 streaming.
- **Android USB mode (`adb reverse`) doesn't detect my phone**
  - Enable **Developer Options → USB Debugging** on your phone, accept the *"Allow USB debugging?"* prompt on the phone screen, and ensure your USB cable supports data (not charge-only). Click LeCam's **Install Android Platform-Tools** button if `adb` is missing.
- **Linux: Google Meet shows an exclamation mark on PipeWire Virtual Camera**
  - Use **V4L2 loopback (`/dev/video10`)** for Chromium/Firefox/Google Meet/Discord, and **PipeWire camera** for OBS Studio.
- **Need to report a bug?**
  - Open **Settings → Diagnostics** (`Ctrl+,`) to inspect active backend/GPU/encoder info, run the live FPS verifier, and click **Copy Diagnostic JSON** or **Open Log File** to attach to a [GitHub Issue](https://github.com/Lavn1sh/lecam/issues).

---

## Workspace Architecture

See [docs/architecture.md](docs/architecture.md) for deep technical details on the GPU preview pipeline.

```text
lecam/
├── crates/
│   ├── lecam-core/      # Domain types, formats, controls, recycling FramePool
│   ├── lecam-config/    # Cross-platform settings, theme.toml, presets, profiles, custom shortcuts
│   ├── lecam-capture/   # PipeWire/V4L2, Windows MF, macOS AVFoundation/ScreenCaptureKit, Phone Link QR/USB (rustls/ECDSA), RTMP H.264 ingest (GStreamer/MF MFT/VideoToolbox), HTTP/RTSP/SRT & virtual sources
│   ├── lecam-gpu/       # Shared/owned wgpu pipeline (Vulkan/DX12/Metal), turbojpeg, WGSL effects, 3D LUTs, overlays
│   ├── lecam-ai/        # On-demand SHA-256 model manager + pure-Rust tract-onnx segmentation & auto-framing
│   ├── lecam-output/    # Pure-Rust nnnoiseless DSP + VFR RecordingClock, GStreamer / MF / VideoToolbox recorders, PipeWire / V4L2 / Win COM / macOS Syphon vcams
│   ├── lecam-engine/    # Headless coordinator, Unix-socket & Named Pipe IPC server, latest-wins PreviewMailbox
│   ├── lecam-app/       # Native GPUI Kit desktop studio, Quick Search with auto-scroll, Settings, Gallery, live theme watcher
│   └── lecam-cli/       # Headless inspection, capture, benchmark, and `ctl` IPC remote control CLI
├── shaders/             # Embedded WGSL color conversion, effects, AI matte, and A/B split shaders
├── assets/              # App icons (SVG, PNG, ICO), .desktop entry, AppStream metainfo, phone_link.html
└── packaging/
    ├── flatpak/         # Flathub-ready Flatpak manifest & build guide
    ├── aur/             # Arch Linux PKGBUILD & PKGBUILD-bin
    ├── windows/         # DirectShow Virtual Camera COM DLL, Inno Setup script, Scoop & Winget manifests
    ├── macos/           # Info.plist, DMG bundler, Homebrew Cask, optional CMIO Camera Extension scaffold
    └── install-local.sh # Local Linux ~/.local installer script
```

## License

Licensed under the [MIT License](LICENSE).
