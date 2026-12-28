# LeCam Production & Cross-Platform Shipping Roadmap

> **Goal:** Ship **LeCam v1.0** as a rock-solid, zero-friction native webcam studio for **Linux** first (Wayland + X11), keeping GPU zero-copy performance and sub-30 ms preview latency as hard invariants—then expand cleanly to **macOS** and **Windows** using the existing `lecam-core` / `lecam-gpu` / `lecam-engine` architecture.

---

## Architecture Readiness Assessment

LeCam already has strong cross-platform bones:
- **Platform-agnostic today:** `lecam-core`, `lecam-config`, `lecam-gpu` (`wgpu` + WGSL + `turbojpeg`), `lecam-engine` (headless command/event coordinator), and `lecam-app` (`gpui-fast` native UI — already supports Linux, macOS, and Windows).
- **Linux-specific today (behind clean crate boundaries):**
  - `lecam-capture`: V4L2 + `udev` hotplug
  - `lecam-output`: GStreamer recorder, PipeWire virtual camera, `v4l2loopback`, `librnnoise.so.0` dynamic loader, `xdg-open` / `FileManager1`

---

## Phase 1 — Linux v1.0 Production Hardening (Ship First)

### 1.1 Zero-Dependency Bundled RNNoise (Works for 100% of Users) — ✅ Completed in Sprint 1
- `lecam-output/src/dsp.rs` embeds **`nnnoiseless`** (pure-Rust port of Xiph RNNoise with built-in model weights, zero external C libraries, zero `unsafe` code) behind the default Cargo feature `bundled-rnnoise`, combined with a 2nd-order Butterworth 85 Hz HPF, neural VAD grace period (`200 ms`), and smooth hysteresis gate.
- **Result:** Every Linux, macOS, and Windows user gets RNNoise speech denoising automatically with **zero external library installs**.

### 1.2 Multi-App Camera Sharing & PipeWire Capture Backend — ✅ Completed in Sprint 2
- Implemented hybrid PipeWire capture in `lecam-capture/src/pipewire.rs` + `v4l2.rs`:
  - Automatically discovers WirePlumber's PipeWire `Video/Source` nodes (`Node::info` `api.v4l2.path` / `object.path`) and streams MJPEG/Raw frames via PipeWire with recycled `FramePool` buffering so **LeCam, OBS, Firefox, and Chromium share the physical webcam simultaneously** with zero `EBUSY` conflicts.
  - Keeps direct V4L2 `VIDIOC_G_CTRL`/`VIDIOC_S_CTRL` hardware controls (Exposure, Focus, Gain, White Balance, Zoom) active live while streaming over PipeWire, and automatically falls back to direct V4L2 `mmap` on non-PipeWire systems.
  - Retains the 1-click **Release camera** button in the top bar.

### 1.3 GStreamer / Recording Resilience & Codec Guarantees
- **Bundle/document codec expectations & auto-fallback:**
  - In Flatpak builds (`org.freedesktop.Platform`), `gstreamer`, `gst-plugins-base` (`opusenc`), `gst-plugins-good`, `gst-plugins-bad` (VA-API / NVENC), and `gst-plugin-pipewire` are provided cleanly by the runtime so **MKV (H.264/AV1 + Opus)**, **MP4 (H.264 + AAC/MP3)**, and **WebM (VP9/AV1 + Opus)** work identically on every distro.
  - ✅ **Hardware encoder health fallback (Sprint 1):** `GstRecorder` probes an ordered hardware-first + software-fallback candidate list, validates live startup health on the GStreamer bus, tears down broken drivers cleanly (e.g., powered-down hybrid dGPU), automatically retries with the next software encoder (`x264enc` / `openh264enc` / `vp9enc`), and notifies the user cleanly.
  - Persist audio/video sync test in CI using headless `audiotestsrc` + synthetic camera (`ffprobe` asserts exact A/V duration delta `< 150 ms`).

### 1.4 Packaging & Distribution for Linux Users
Ship 3 prioritized Linux distribution channels automatically via GitHub Actions on every `vX.Y.Z` tag (skipping AppImage):

| Priority | Format | Target Audience | Key Details |
|---|---|---|---|
| **P0** | **Flatpak (Flathub)** | Universal Linux (SteamOS, Fedora, Ubuntu, Mint, Arch) | `org.lecam.LeCam` on `org.freedesktop.Platform` (includes GStreamer + Opus + VA-API + PipeWire!). Permissions: `--device=all` (V4L2), `--socket=wayland`, `--socket=fallback-x11`, `--talk-name=org.freedesktop.portal.Camera`, `--filesystem=xdg-videos/LeCam:create`, `--filesystem=xdg-pictures/LeCam:create`. |
| **P0** | **AUR (`lecam` / `lecam-bin`)** | Arch, EndeavourOS, CachyOS, Manjaro | Scaffolded in [PKGBUILD](file:///home/lavn1sh/coding/projects/lecam/packaging/aur/PKGBUILD); built-in `nnnoiseless` means no `rnnoise` package dependency needed; keep `gst-plugins-base`, `gst-plugins-good`, `gst-plugin-pipewire`, and `v4l2loopback-dkms` (`optdepends`). |
| **P1** | **`.deb` & `.rpm`** | Ubuntu/Debian & Fedora/openSUSE | Generated via `cargo-deb` and `cargo-generate-rpm` in CI with exact runtime `Depends:` on GStreamer & PipeWire libs. |

### 1.5 Production Polish, Observability & First-Run UX
- **First-run onboarding card (dismissible):** Detects missing `v4l2loopback` or hardware encoders once, offers a clean 1-click setup summary without nagging.
- ✅ **Crash-safe panic hook + rolling log file (Sprint 1):** Rolling logs written to `~/.local/state/lecam/lecam.log` (2 MiB rotation to `lecam.log.1`), panic backtrace hook, plus **"Copy diagnostics"** and **"Log file"** buttons in **Camera → Formats & hardware details**.
- **Zero-copy performance CI gate:** Automated `lecam-cli --synthetic bench --seconds 5` check in CI ensuring `output_fps >= 29.5` and `dropped_frames == 0` in release mode.
- **AppStream & Desktop Integration:** Validate `assets/org.lecam.LeCam.metainfo.xml` with `appstreamcli validate` and `desktop-file-validate` in CI; install `256×256` PNG + SVG icon into `/usr/share/icons/hicolor/`.
- ✅ **Window geometry & live virtual-camera close guard (Sprint 1):** Persists window dimensions and inspector open state across restarts; minimizes instead of quitting when virtual camera is live (toggleable in Output → Virtual camera) and prompts before aborting an active recording.

---

## Phase 2 — Native macOS Port (`v1.1`)

`gpui-fast` and `wgpu` (Metal) already run natively on macOS with zero UI rewrites! Only 3 platform adapters are needed:
1. **Capture (`lecam-capture/src/macos.rs`)**: `AVFoundation` (`AVCaptureSession` + `AVCaptureVideoDataOutput` delivering `CVPixelBuffer` NV12/BGRA) + UVC control bridge (`IOKit` USB control requests for external USB webcams).
2. **Recording (`lecam-output/src/recorder_macos.rs`)**: `AVAssetWriter` + **VideoToolbox** hardware H.264/HEVC encoding + `AVAudioEngine` / `CoreAudio` mic capture routed through our exact same pure-Rust **`nnnoiseless` + Butterworth HPF + hysteresis gate** DSP!
3. **Virtual Camera (`lecam-output/src/vcam_macos.rs`)**: Modern **CoreMediaIO Camera Extension (`CMIOExtension`)** (macOS 12.3+, works natively in OBS, Zoom, Chrome, Safari, FaceTime—replaces deprecated DAL plugins).
4. **Packaging**: Universal2 `.app` bundle (Apple Silicon + Intel) + `.dmg`, signed with Apple Developer ID and notarized via `notarytool` in GitHub Actions.

---

## Phase 3 — Native Windows Port (`v1.2`)

`gpui-fast` and `wgpu` (DX12 / Vulkan) already run natively on Windows! Platform adapters needed:
1. **Capture (`lecam-capture/src/windows.rs`)**: **Windows Media Foundation** (`IMFSourceReader`) with hardware UVC control mapping (`IAMCameraControl` + `IAMVideoProcAmp` — maps 1:1 to `lecam-core::ControlDesc`!).
2. **Recording (`lecam-output/src/recorder_windows.rs`)**: **Media Foundation Sink Writer** (`IMFSinkWriter`) with hardware NVENC / Intel QSV / AMD AMF H.264/HEVC + **WASAPI** mic capture through the exact same pure-Rust `nnnoiseless` DSP!
3. **Virtual Camera (`lecam-output/src/vcam_windows.rs`)**: **Media Foundation Virtual Camera** (`MFCreateVirtualCamera`, built into Windows 11 22H2+ — zero third-party kernel drivers needed; falls back to DirectShow filter on Windows 10).
4. **Packaging**: `.msi` / `.exe` installer via `WiX` or `cargo-packager` + WinGet manifest, Authenticode code-signed in CI.

---

## Recommended Execution Order (Next Sprints)

1. **Sprint 1 (Core Production Readiness — Linux) — ✅ Completed:**
   - ✅ Pure-Rust `nnnoiseless` bundled by default so RNNoise works everywhere with zero system dependencies.
   - ✅ Hardware-to-software video encoder auto-fallback in `GstRecorder` with startup health validation.
   - ✅ Rolling file logs (`~/.local/state/lecam/lecam.log`) + crash panic hook + **"Copy diagnostics"** + window geometry persistence.
   - ✅ Live virtual-camera minimize-on-close guard + active-recording close confirmation overlay.
2. **Sprint 2 (Linux Multi-App & Packaging) — ✅ Completed:**
   - ✅ Implemented hybrid `PipeWire` capture backend (`lecam-capture/src/pipewire.rs`) for simultaneous LeCam + OBS + browser webcam sharing while preserving live hardware UVC controls.
   - ✅ Hardened `v4l2loopback` (`VIDIOC_S_PARM` 30 fps, immediate seed frames, keep-alive frames) and `PipeWireVirtualCam` (`YUY2`/`NV12` first, lower `priority.session = 500`) + made `MicLevelMonitor` strictly on-demand so browsers/Meet never suffer mic or camera contention.
   - ✅ Shipped validated Linux packaging for **Flatpak (Flathub)** (`packaging/flatpak/org.lecam.LeCam.yml`), **AUR (`lecam` & `lecam-bin`)**, **`.deb` + `.rpm`** (`crates/lecam-app/Cargo.toml`), local user installer (`packaging/install-local.sh`), and automated GitHub Actions CI + Release workflows (`.github/workflows/ci.yml`, `.github/workflows/release.yml`).
   - Next: tag **`v0.1.0` / `v1.0.0`** on GitHub to publish release artifacts + submit to Flathub & AUR.
3. **Sprint 3 (macOS v1.1):** `AVFoundation` capture + `AVAssetWriter`/VideoToolbox + `CMIOExtension` virtual camera + notarized `.dmg`.
4. **Sprint 4 (Windows v1.2):** Media Foundation capture + WASAPI + `IMFSinkWriter` + `MFCreateVirtualCamera` + WinGet installer.
