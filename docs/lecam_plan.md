# LeCam: Native Linux Webcam Studio (Rust + GPUI Kit on gpui-fast)

LeCam is a fast, native (no webview) webcam app for Linux that runs on X11 and Wayland. It covers a camera dashboard, advanced controls, presets and profiles, shader effects, a virtual webcam, recording and snapshots, and adds ML-based processing later. Think "Webcamoid, but with a modern UI, a GPU pipeline and deeper V4L2 integration". **License: MIT.**

> [!NOTE]
> **Revision 2 (Approved).** Changes since v1:
> - Builds on **gpui-fast**, and the preview uses its **dynamic textures**.
> - The "patch GPUI" track is dropped.
> - The GPU-choice question is gone, because we reuse GPUI's GPU.
> - License is **MIT**.
> - Every remaining open question is decided (see *Decisions*).

---

## Research Findings (what shapes the design)

| Area | Finding | Impact |
|---|---|---|
| UI toolkit | `gpui-kit 1.2.0` has a `gpui-fast` feature that swaps upstream `gpui 0.3.0` for **`gpui-fast 0.1.25`**, Longbridge's fork. On Linux, rendering goes through `gpui-fast-wgpu 0.1.25` (imported as `gpui_renderer_wgpu`), which uses **wgpu 31.0.1**. Wayland and X11 are both supported. | We get X11 and Wayland out of the box. Our pipeline uses the same wgpu 31, so we compile one wgpu. |
| Video in GPUI | Upstream gpui only supports `paint_surface` on macOS. gpui-fast adds **dynamic textures**: (a) `Window::create/update/paint_dynamic_texture` keeps a BGRA8 texture **outside the sprite atlas** and updates it in place from the CPU; (b) `gpui_renderer_wgpu::wgpu_context()` hands out **GPUI's own `WgpuContext`**, whose `device`/`queue` are public `Arc`s, and `ctx.create_dynamic_texture()` returns a `WgpuDynamicTexture` that we render into on the GPU and paint as a sprite. GPUI keeps clipping, opacity and z-order, and queue ordering means no CPU wait. | **Zero-copy preview without patching GPUI.** Effects run on GPUI's device, so the hybrid-GPU problem goes away. |
| gpui-fast caveats | `wgpu_context()` is thread-local: it's only available on the UI thread, and only after the first window exists. Dynamic textures have `TEXTURE_BINDING \| RENDER_ATTACHMENT` usage but no `COPY_DST`. After a device loss, the textures have to be recreated. gpui-fast is a 0.1.x fork maintained by Longbridge. | Clone `Arc<Device>`/`Arc<Queue>` to the processing thread. The last pass *renders* into the texture rather than copying. Device-loss recovery goes in `PreviewSink`. Pin exact versions. |
| Your hardware | HP TrueVision HD: MJPEG up to 1280×720@30, YUYV up to 640×480@30. Controls: brightness, contrast, saturation, hue, gamma, gain, WB auto/temp, sharpness, backlight, power line, exposure auto/absolute. **No focus, zoom or pan/tilt.** Hybrid GPU (GTX 1650 + Vega), Mesa 26, PipeWire 1.6.12, GStreamer 1.28.10. | The fast MJPEG decoder matters most. Software zoom, pan and white balance are worth building. The `vivid` test driver covers control and format breadth. |
| Crates (current) | `v4l 0.14`, `v4l2r 0.0.9`, `pipewire 0.10.1`, `gstreamer 0.25`, `turbojpeg 1.6`, `zune-jpeg 0.5`, `udev 0.9`, `ashpd 0.14`, `ort 2.0.0-rc.15`, `directories 6`, `crossbeam-channel 0.5`, `triple_buffer 9`, `image 0.25`, `notify` | All available. Versions get pinned in M0. |

---

## Decisions

| Topic | Decision |
|---|---|
| UI stack | **gpui-kit 1.2.0 with `gpui-fast`**: gpui-fast 0.1.25 plus gpui-fast-wgpu 0.1.25, all pinned with `=` |
| Preview | gpui-fast dynamic textures: the **CPU-upload path** in M1, then the **shared-device zero-copy path** from M3 onward |
| GPU device | Reuse **GPUI's** `WgpuContext`, so there's no separate adapter selection |
| Capture | V4L2 directly first, behind `CaptureBackend`. PipeWire/portal backend in M7 |
| Virtual webcam | Both **v4l2loopback** and a **PipeWire camera node** |
| Recording | **GStreamer** through `appsrc`, with hardware encoder probing (VA-API/NVENC) and a software fallback |
| Audio | Microphone via PipeWire (`pipewiresrc`), with a device picker and level meter |
| Distribution | Native first (AUR PKGBUILD, `cargo install`). Flatpak after M7 |
| License | **MIT**. A `LICENSE` file plus `license = "MIT"` in every crate. Dependencies are MIT/Apache, plus GStreamer and PipeWire, which are LGPL and dynamically linked, so that's fine. GPL GStreamer plugins such as `x264enc` load at runtime only if the user has them installed. |
| Custom shaders | **WGSL** in v1, validated by naga, with hot reload. Importing GLSL fragment shaders (Shadertoy-style) through naga's GLSL frontend comes later (M3 stretch or M8). |
| UI layout | Device sidebar, central preview with a floating toolbar, a tabbed inspector and a status bar (see the mockup below) |
| Multi-camera | **One active camera at a time with fast switching in v1.** The engine is built for multiple devices from the start, and the multi-camera grid/PiP UI ships in M8. |
| Docs | Copy these plan docs into the repo under `docs/` during M0 |
| Name | `lecam` |

---

## User Review Required

> [!IMPORTANT]
> **The app is built on a fork.** gpui-fast tracks upstream GPUI but has its own release cadence. We pin `=` versions and keep every GPUI call inside `lecam-app`. The engine doesn't depend on GPUI at all. If we ever have to leave gpui-fast, the only thing to replace is `PreviewSink` (with a fallback that uses `RenderImage`).

> [!IMPORTANT]
> **Engine and UI are separate.** All camera, GPU and output work lives in a headless `lecam-engine` crate with a command/event API. The GPUI app is a thin client. The engine receives a `wgpu::Device`/`Queue` from the app at startup, or creates its own when headless (CLI, tests).

> [!WARNING]
> **v4l2loopback needs root to load the module.** The app never runs `sudo` silently. Instead, a setup assistant offers an explicit `pkexec modprobe v4l2loopback …` action, a command you can copy, and a persistent `/etc/modprobe.d` snippet. The PipeWire virtual camera needs no setup, so it's the default.

---

## Architecture

### High-level

```mermaid
flowchart LR
    subgraph App["lecam-app (GPUI Kit on gpui-fast, UI thread)"]
        UI["Views: Sidebar / Preview / Inspector"]
        PV["PreviewSink (WgpuDynamicTexture)"]
        CTX["wgpu_context() → Arc Device/Queue"]
    end

    subgraph Engine["lecam-engine (headless)"]
        CMD["Command bus"]
        EVT["Event bus"]
        DEV["Device thread(s) - V4L2 mmap + poll"]
        DEC["Decode stage (turbojpeg)"]
        GPU["GPU processor on GPUI's device: convert, effects, scale"]
        FAN["Frame fan-out"]
    end

    subgraph Outputs["lecam-output"]
        VC1["v4l2loopback sink"]
        VC2["PipeWire camera node"]
        REC["GStreamer recorder + mic"]
        SNAP["Snapshot writer"]
    end

    CTX -- "shared device at startup" --> GPU
    HP["udev hotplug monitor"] --> EVT
    UI -- commands --> CMD
    EVT -- events/stats --> UI
    DEV --> DEC --> GPU --> FAN
    FAN -- "GPU texture handle (latest wins)" --> PV
    FAN -- "readback NV12/YUYV (latest wins)" --> VC1 & VC2
    FAN -- "readback NV12 + PTS (bounded)" --> REC
    FAN -- "readback full-res BGRA (one-shot)" --> SNAP
    CMD --> DEV & GPU & Outputs
```

### Threads and frame flow (M3+ zero-copy path)

```mermaid
sequenceDiagram
    participant D as Device thread
    participant P as Processor thread (shared wgpu device)
    participant U as UI thread (gpui-fast)
    participant S as Sinks (vcam / rec)
    D->>D: poll(video_fd, eventfd) → DQBUF (mmap)
    D->>P: RawFrame{pooled buf, fmt, ts}
    D->>D: QBUF back right after copy/decode
    P->>P: MJPEG→planar YUV (turbojpeg) or YUYV passthrough
    P->>P: upload planes → convert → effects → result texture (slot k of 3)
    P->>P: queue.submit()
    P-->>U: mailbox.put(slot k) + wake (latest wins)
    U->>U: tex.render(window, |view| blit(slot k → view)) → refresh
    U->>U: paint: tex.paint(window, bounds)
    P-->>S: async readback NV12/YUYV only if a sink is active
```

The processor renders into a ring of three result textures that it owns. On the UI thread, `WgpuDynamicTexture::render` runs one cheap full-screen blit from the latest slot into the dynamic texture. This is needed because dynamic textures have no `COPY_DST` and can only be touched on the UI thread. Both threads submit to the same queue, so ordering is guaranteed.

**M1 path (before the GPU pipeline exists):** turbojpeg decodes to BGRA, then `window.update_dynamic_texture(tex, full_bounds, bgra)`. This is an in-place upload with no atlas churn.

**Key performance rules**
- **No per-frame allocations.** Use a `FramePool` of recycled buffers, a ring of result textures and staging buffers, and pipelines cached per format.
- **Never block the device thread.** Preview and vcam take the latest frame and drop older ones. The recorder has a bounded queue, and frames it has to drop are counted in the HUD.
- **Convert colour on the GPU.** MJPEG decodes to planar YUV, and YUYV/NV12 upload unchanged. WGSL handles the conversion (BT.601/709, limited or full range from V4L2 colorimetry).
- **Read back only for CPU consumers.** That means vcam, the recorder and snapshots, and only while one is active. The preview never reads back.
- **Use V4L2 buffer timestamps** (`CLOCK_MONOTONIC`) for recorder PTS and latency stats.

---

## Proposed Workspace Layout

```
lecam/
├── Cargo.toml                 # [workspace], shared deps & lints, edition 2024, license = "MIT"
├── LICENSE                    # MIT
├── rust-toolchain.toml        # stable
├── crates/
│   ├── lecam-core/            # DeviceId, PixelFormat, FrameFormat, Control model, Frame, errors
│   ├── lecam-capture/         # CaptureBackend trait, v4l2 backend, udev hotplug; (M7) pipewire backend
│   ├── lecam-gpu/             # wgpu (external or own device), conversion shaders, effect chain, readback ring
│   ├── lecam-output/          # snapshots, recorder (gstreamer), vcam: v4l2loopback + pipewire
│   ├── lecam-config/          # settings, per-device presets, profiles (serde + toml, XDG paths)
│   ├── lecam-engine/          # orchestration: threads, command/event API, stats
│   ├── lecam-app/             # GPUI Kit (gpui-fast) binary `lecam`
│   └── lecam-cli/             # dev tool: list/inspect devices, dump controls, headless bench
├── shaders/                   # built-in effect WGSL (include_str!)
├── assets/                    # icons, .desktop, AppStream metainfo
├── packaging/aur/PKGBUILD
└── docs/                      # plan docs, architecture notes
```

### lecam-app dependency sketch

```toml
[dependencies]
gpui-kit = { version = "=1.2.0", default-features = false, features = ["gpui-fast", "component", "assets", "x11"] }
# Direct access to wgpu_context() / WgpuDynamicTexture (same crate gpui-fast-platform uses on Linux)
gpui_renderer_wgpu = { package = "gpui-fast-wgpu", version = "=0.1.25" }
lecam-engine = { path = "../lecam-engine" }
```

Exact feature names get confirmed in the M0 spike. Cargo features keep the core light: `lecam-output/gstreamer`, `lecam-output/pipewire`, `lecam-capture/pipewire`, and later `lecam-engine/ml`.

---

### lecam-core: key types (sketch)

```rust
pub struct DeviceId(pub String);           // "usb-<vid>:<pid>-<serial>" or by-path fallback

pub enum PixelFormat { Mjpeg, Yuyv, Nv12, Yu12, Rgb24, Bgra, H264, Other(u32 /* fourcc */) }

pub struct FrameFormat { pub fourcc: PixelFormat, pub width: u32, pub height: u32,
                         pub interval: Fraction, pub colorspace: ColorInfo }

pub struct FormatCaps { pub fourcc: PixelFormat, pub description: String, pub sizes: Vec<SizeCaps> }
pub struct SizeCaps   { pub width: u32, pub height: u32, pub intervals: Vec<Fraction> }

pub enum ControlKind { Integer{min:i64,max:i64,step:i64}, Boolean, Menu(Vec<MenuItem>),
                       IntegerMenu(Vec<(u32,i64)>), Button, Bitmask }
pub struct ControlDesc { pub id: u32, pub name: String, pub kind: ControlKind,
                         pub default: i64, pub flags: ControlFlags, pub group: ControlGroup }
pub enum ControlGroup { Exposure, Focus, Gain, WhiteBalance, Zoom, PanTilt, Image, Power, Other }

pub struct Frame { pub format: FrameFormat, pub data: PooledBuf, pub ts: Duration, pub seq: u64 }
```

### lecam-capture: backend trait

```rust
pub trait CaptureBackend: Send + Sync {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>>;
    fn open(&self, id: &DeviceId) -> Result<Box<dyn CaptureDevice>>;
    fn hotplug(&self) -> Option<Receiver<HotplugEvent>>;
}

pub trait CaptureDevice: Send {
    fn info(&self) -> &DeviceInfo;
    fn formats(&self) -> Result<Vec<FormatCaps>>;   // ENUM_FMT / FRAMESIZES / FRAMEINTERVALS
    fn controls(&self) -> Result<Vec<ControlDesc>>; // QUERY_EXT_CTRL + QUERYMENU
    fn get_control(&self, id: u32) -> Result<i64>;
    fn set_control(&self, id: u32, v: i64) -> Result<i64>; // returns driver-clamped value
    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle>;
}
```

The V4L2 backend streams through mmap with 4 buffers and calls `poll()` on the device fd plus an `eventfd` for commands. It subscribes to `V4L2_EVENT_CTRL` so the UI updates live. **Spike C in M0 picks between `v4l` and `v4l2r`**, and any gaps get a thin `nix` ioctl shim.

### lecam-gpu

```rust
pub enum GpuInit { Shared { device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>, preview_format: wgpu::TextureFormat },
                   Owned /* headless: CLI, tests */ }

pub trait Effect: Send {
    fn id(&self) -> &'static str;
    fn params(&self) -> &[ParamDesc];              // drives auto-generated UI
    fn encode(&mut self, cx: &mut EffectCx, input: &wgpu::TextureView, output: &wgpu::TextureView);
}
```

- **Effect chain:** ordered, reorderable and toggleable per node. It ping-pongs between intermediate textures allocated once per resolution.
- **User shaders:** WGSL in `~/.config/lecam/shaders/`. Parameters are declared in header comments (`// @param strength f32 0.0..1.0 = 0.5`), files hot-reload via `notify`, and naga errors show inline.

| Category | Built-in effects |
|---|---|
| Colour | exposure/contrast/saturation/temperature/tint, curves, 3D LUT (`.cube`), grayscale/sepia |
| Detail | sharpen, bilateral denoise, blur, vignette, film grain |
| Geometry | mirror/flip, rotate, **software digital zoom & pan**, crop/aspect |
| Fun | pixelate, edge, CRT/scanlines, chroma key |
| Software controls | software WB and brightness, used automatically when the camera lacks the hardware control (badged "SW") |

### lecam-app: PreviewSink

```rust
pub trait PreviewSink {
    fn present(&mut self, window: &mut Window, frame: PreviewFrame) -> anyhow::Result<()>;
    fn paint(&self, window: &mut Window, bounds: Bounds<Pixels>) -> anyhow::Result<()>;
}
// Implementations:
//  CpuDynamicTextureSink  – update_dynamic_texture(BGRA)            (M1)
//  GpuDynamicTextureSink  – WgpuDynamicTexture::render(blit slot k) (M3+, default)
//  RenderImageSink        – fallback if dynamic textures unavailable
```

Device loss: when `ctx.device_lost()` returns true, drop the textures, fetch a fresh `wgpu_context()`, and reinitialise the engine's GPU stage with `Command::GpuReset`.

### lecam-output

- **Snapshots:** PNG/JPEG/WebP, with or without effects, timer, burst, copy to clipboard. Saved to `~/Pictures/LeCam`.
- **Recorder:**
  - Pipeline: `appsrc(NV12, PTS) ! queue ! <encoder> ! <mux> ! filesink`, plus an audio branch `pipewiresrc ! audioconvert ! audioresample ! level ! opusenc ! mux`.
  - Encoder probe order: `vah264enc`/`vah265enc`/`vaav1enc` → `nvh264enc` → `openh264enc`/`svtav1enc`/`vp9enc`/`x264enc`.
  - Containers: MKV (default, survives crashes), fragmented MP4, WebM.
  - Supports pause/resume. Saved to `~/Videos/LeCam`.
- **v4l2loopback:** detected by driver name. LeCam sets the output format (`S_FMT` on OUTPUT) and `write()`s frames. The output resolution and fps can differ from the input. While paused it shows a placeholder image.
- **PipeWire camera node:** a `pw_stream` Video/Source with `media.role=Camera` and description "LeCam Virtual Camera", offering NV12/YUY2/BGRx.

### lecam-config: presets and profiles

- **Device identity:** udev `ID_VENDOR_ID:ID_MODEL_ID` + `ID_SERIAL_SHORT`, falling back to `ID_PATH`.
- **Preset (per device):** format, resolution, fps, control values, effect chain, vcam/record options.
- **Profile (global, named):** maps devices to presets, with an optional auto-apply when a device connects. Profiles can be imported and exported.
- **Storage:** `~/.config/lecam/{settings.toml, devices/<id>.toml, profiles/*.toml}`.
- **Safe apply order:** auto modes go first, then manual values. Driver-clamped values are written back.

### lecam-engine: API

```rust
pub enum Command {
    OpenDevice(DeviceId), CloseDevice(DeviceId), SetFormat(DeviceId, FrameFormat),
    SetControl(DeviceId, u32, i64), ResetControls(DeviceId), ApplyPreset(DeviceId, PresetId),
    SetEffects(DeviceId, EffectChainSpec), Snapshot(SnapshotSpec),
    StartRecording(RecordSpec), StopRecording, SetVirtualCam(VcamSpec), GpuReset(GpuInit), /* … */
}
pub enum Event {
    DevicesChanged(Vec<DeviceInfo>), Opened{ id, formats, controls }, ControlChanged{ id, ctrl, value, flags },
    Stats(PipelineStats), RecordingState(..), VcamState(..), Error(EngineError),
}
```

### lecam-app: UI layout

```
┌──────────────┬───────────────────────────────────────┬─────────────────────────┐
│ DEVICES      │                                       │ [Format][Controls]      │
│ ● TrueVision │            LIVE PREVIEW               │ [Effects][Output][Info] │
│ ○ vivid      │      (HUD: 30.0 fps · 18 ms · 0 drop) │                         │
│ ○ LeCam vcam │                                       │  Exposure  ▾ Auto       │
│              │                                       │  ├ Time  ━━━●━━  156    │
│ PROFILES     │                                       │  Gain     ━●━━━━   4    │
│  Meeting ✓   │  [📷] [⏺ Rec] [🎥 VCam] [⇋ Mirror] [⛶] │  White balance ▾ Auto   │
├──────────────┴───────────────────────────────────────┴─────────────────────────┤
│ 1280×720 MJPG @30 · VCam: /dev/video10 + PipeWire · REC 00:01:23 · Mic ▮▮▮▯▯   │
└────────────────────────────────────────────────────────────────────────────────┘
```

Tabs:
- **Format:** cascading pickers plus a capability table and a "measure actual fps" button.
- **Controls:** generated from `ControlDesc`. Auto/manual controls disable the settings that depend on them. Each control resets individually, and there's a reset-all.
- **Effects:** the effect chain with drag-to-reorder, auto-generated parameter editors and an A/B split view.
- **Output:** virtual camera setup, recorder, microphone with meter, snapshot options.
- **Info:** driver, card, bus, capabilities, USB IDs, serial, colorimetry, media-controller nodes. Exportable as JSON.

Also planned: light/dark themes, keyboard shortcuts (Space snapshot, R record, V vcam, F fullscreen, M mirror) and a compact preview-only mode. Switching cameras from the sidebar keeps the previous device warm for about 2 seconds so switching back is fast.

---

## Roadmap / Milestones

```mermaid
flowchart LR
    M0["M0 Foundations & spikes"] --> M1["M1 Camera dashboard"] --> M2["M2 Controls & presets"]
    M2 --> M3["M3 GPU pipeline & effects (zero-copy preview)"] --> M4["M4 Snapshots & recording"]
    M3 --> M5["M5 Virtual webcam"]
    M4 --> M6["M6 Polish & packaging"]
    M5 --> M6 --> M7["M7 PipeWire capture + portal → Flatpak"] --> M8["M8 Advanced processing + multi-cam"]
```

| # | Scope | Exit criteria |
|---|---|---|
| **M0** | Workspace, MIT license, lints, CI (fmt/clippy/test), docs copied into `docs/`. GPUI Kit with gpui-fast hello-window on Wayland **and** X11. **Spike A:** V4L2 → turbojpeg → `update_dynamic_texture` preview at 720p30. **Spike B:** `wgpu_context()` + `WgpuDynamicTexture` with a test pattern rendered from a worker thread on the shared device, then a UI-thread blit. **Spike C:** `v4l` vs `v4l2r`. | Both preview paths run smoothly on both display servers. CPU use is measured. Crate choices are locked. |
| **M1** | Device list + udev hotplug, Info tab, format discovery, format/res/fps selection, live preview through the CPU dynamic texture, stats HUD, last device and format remembered. | Hotplug shows up within 1 s. Format switches take under 500 ms. GPU memory stays flat over 10 min. |
| **M2** | Control enumeration and grouping, live control events, auto/manual dependencies, reset, per-device presets, global profiles, auto-apply, import/export. | Works on TrueVision + `vivid`. Presets save and load without loss. |
| **M3** | GPU processor on the shared device, colour-conversion shaders, `GpuDynamicTextureSink` (zero-copy preview), effect chain + UI, built-in effects, LUTs, software PTZ/WB, user WGSL + hot reload, A/B split, device-loss recovery. | 720p30 with 3 effects stays under 10% CPU with zero preview readbacks. Shader errors don't crash the app. |
| **M4** | Snapshots (formats, timer, burst, clipboard). GStreamer recorder with encoder probing, MKV/MP4/WebM, mic + level meter, pause/resume. | A 10-min 720p30 recording keeps A/V in sync and drops no frames. |
| **M5** | v4l2loopback sink + setup assistant, PipeWire camera node, independent output res/fps, placeholder while paused. | Works with `ffplay`, OBS, Firefox, Chromium, Discord/Zoom. |
| **M6** | Shortcuts, themes, error UX, compact mode, `.desktop` + icon + metainfo, AUR PKGBUILD, user docs. | Installs from the PKGBUILD. First run is clean. |
| **M7** | PipeWire capture backend (portal via `ashpd`, libcamera), PipeWire control props, Flatpak manifest. | Runs sandboxed through the camera portal. |
| **M8** | Background blur/replace (`ort` segmentation), auto-framing, temporal denoise, low-light enhancement, overlays, **multi-camera grid/PiP**, QR scanning, GLSL shader import. | Each ships behind a feature flag, and ML runs at its own rate separate from the camera framerate. |

---

## Verification Plan

### Automated Tests
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo test -p lecam-gpu --features golden          # headless wgpu (Owned device); CI via Mesa lavapipe
cargo run -p lecam-cli --release -- bench --device /dev/videoX --seconds 30
```
- **Unit tests:** fourcc parsing, control grouping and ordering, preset TOML save/load, device-ID derivation, PTS math.
- **GPU golden tests:** YUYV/I420/NV12 → RGBA, and each built-in effect checked against reference PNGs.
- **Integration (opt-in):** `sudo modprobe vivid` for fake cameras. `v4l2loopback` + `gst-launch-1.0 videotestsrc ! v4l2sink` to simulate a camera. Our vcam output is checked with `v4l2src … ! fakesink` and `pipewiresrc`.

### Manual Verification
- Wayland (native) and X11 (an X11 session, or `WAYLAND_DISPLAY` unset): preview, HiDPI, fullscreen, popups.
- Check the HUD stats and run `pidstat -p $(pidof lecam) 1`. GPU memory should stay flat over 10 minutes.
- Use the vcam in Firefox, OBS and Discord. Play recordings in `mpv` and check A/V sync.

---

## Risks & Mitigations

| Risk | Mitigation |
|---|---|
| gpui-fast fork churn or abandonment | Pin `=` versions. GPUI code stays confined to `lecam-app`. `PreviewSink` keeps a `RenderImage` fallback, and switching back to upstream gpui is a feature flip in gpui-kit. |
| `wgpu_context()` lifecycle (UI-thread only, `None` before the first window, device loss) | Initialise the engine's GPU stage after the first window opens. The engine starts on CPU preview until then. Handle `GpuReset`. |
| Cross-thread use of the shared device | wgpu `Device`/`Queue` are `Send + Sync`. Result textures are ring-buffered, so the UI blit never reads a slot that's still being written (fence via `on_submitted_work_done`). |
| MJPEG decode cost at high resolutions | turbojpeg decoding to planar YUV, an optional decode worker pool, and VA-API JPEG decode later. |
| Driver quirks (UVC clamping, control order) | Write back clamped values, apply in dependency order, and test against `vivid` plus real devices. |
| v4l2loopback compatibility (`exclusive_caps`) | The setup assistant recommends `exclusive_caps=1`, and LeCam keeps writing frames even when no app is consuming them. |
