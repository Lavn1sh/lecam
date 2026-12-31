//! Global Quick Search / Command Palette (`Ctrl+K`) for instantly finding and jumping to
//! any effect, filter, camera control, setting, preset, profile, virtual source, or action.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        scroll::ScrollableElement as _,
    },
    prelude::FluentBuilder as _,
    *,
};
use lecam_config::{ColorSchemeId, CompositionGuide, PanelSide};
use lecam_core::{ControlGroup, DeviceId, EffectNodeSpec, RecordingState};
use lecam_engine::Command;

use crate::{
    app::{InspectorHighlight, InspectorTab, LeCamApp, clean_device_display_name},
    help_copy::{control_description, effect_description},
    inspector::text_input_box,
    keybinds::format_keycap_display,
    phone_modal::PhoneModalTab,
    settings_modal::{SettingsSection, SettingsTab},
    theme::apply_ui_font_scale,
};

#[derive(Clone, Debug)]
enum SearchTarget {
    AddOrFocusEffect(String),
    ApplyPreset(String),
    ToggleProfile(String),
    JumpCameraTab {
        expand_advanced: bool,
    },
    JumpCameraControl(u32),
    JumpEffectsHwControl(u32),
    JumpOutputVcam {
        expand_advanced: bool,
    },
    JumpOutputRecording {
        expand_format: bool,
        expand_dsp: bool,
    },
    JumpOutputSnapshots {
        expand_advanced: bool,
    },
    JumpPresetsTab,
    OpenSettings(SettingsTab),
    OpenSettingsSection(SettingsTab, SettingsSection),
    OpenPhoneModal(PhoneModalTab),
    OpenScreenCast,
    ActionSnapshot,
    ActionToggleRecord,
    ActionToggleRecordPause,
    ActionCycleTimer,
    ActionCycleBurst,
    ActionCycleFramingGuide,
    ActionCycleCamera,
    ActionSwitchCamera(DeviceId),
    ActionToggleVcam,
    ActionToggleMirror,
    ActionToggleSplit,
    ActionToggleZebras,
    ActionToggleHistogram,
    ActionToggleAutoFrame,
    ActionAutoWb,
    ActionToggleHud,
    ActionToggleCompact,
    ActionToggleSidebar,
    ActionToggleGallery,
    ActionToggleTheme,
    ActionSetColorScheme(ColorSchemeId),
    ActionCycleColorScheme,
    ActionTogglePanelSide,
    ActionAdjustFontScale(f32),
    ActionToggleCameraConn,
    ActionRefreshDevices,
    ActionReloadShaders,
}

#[derive(Clone)]
struct SearchItem {
    title: String,
    subtitle: String,
    category: &'static str,
    keywords: String,
    icon: IconName,
    shortcut_action: Option<&'static str>,
    active_badge: Option<&'static str>,
    target: SearchTarget,
}

impl LeCamApp {
    pub(crate) fn open_search_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_modal_open = false;
        self.phone_modal_open = false;
        self.search_modal_open = true;
        self.search_selected_index = 0;
        self.search_query_input.update(cx, |st, cx| {
            st.set_value("", window, cx);
            st.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn close_search_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_modal_open = false;
        self.search_selected_index = 0;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn build_search_items(&self) -> Vec<SearchItem> {
        let mut items: Vec<SearchItem> = Vec::with_capacity(72);

        // 1. Core Studio Actions
        items.push(SearchItem {
            title: "Take Snapshot".to_owned(),
            subtitle: "Capture a still photo with current format, timer, and burst".to_owned(),
            category: "Action",
            keywords: "photo picture screenshot still capture shutter".to_owned(),
            icon: IconName::Camera,
            shortcut_action: Some("snapshot"),
            active_badge: None,
            target: SearchTarget::ActionSnapshot,
        });
        items.push(SearchItem {
            title: "Start / Stop Video Recording".to_owned(),
            subtitle: "Record video clip with optional RNNoise-filtered microphone".to_owned(),
            category: "Action",
            keywords: "record video movie clip mkv mp4 webm".to_owned(),
            icon: IconName::Video,
            shortcut_action: Some("record"),
            active_badge: None,
            target: SearchTarget::ActionToggleRecord,
        });
        items.push(SearchItem {
            title: "Pause / Resume Recording".to_owned(),
            subtitle: "Pause or resume the currently active video recording".to_owned(),
            category: "Action",
            keywords: "pause resume recording hold video".to_owned(),
            icon: IconName::Pause,
            shortcut_action: None,
            active_badge: match self.recording_state {
                RecordingState::Active { paused: true, .. } => Some("Paused"),
                RecordingState::Active { paused: false, .. } => Some("Recording"),
                _ => None,
            },
            target: SearchTarget::ActionToggleRecordPause,
        });
        items.push(SearchItem {
            title: "Cycle Snapshot Self-Timer".to_owned(),
            subtitle: format!(
                "Cycle countdown timer 0s / 3s / 5s / 10s (currently {}s)",
                self.snapshot_spec.delay_secs
            ),
            category: "Action",
            keywords: "timer countdown delay self snapshot 3s 5s 10s".to_owned(),
            icon: IconName::Timer,
            shortcut_action: None,
            active_badge: (self.snapshot_spec.delay_secs > 0).then_some("On"),
            target: SearchTarget::ActionCycleTimer,
        });
        items.push(SearchItem {
            title: "Cycle Snapshot Burst Count".to_owned(),
            subtitle: format!(
                "Cycle multi-shot burst 1× / 3× / 5× / 10× (currently {}×)",
                self.snapshot_spec.burst_count.max(1)
            ),
            category: "Action",
            keywords: "burst multi shot photos sequence 3x 5x 10x".to_owned(),
            icon: IconName::Layers,
            shortcut_action: None,
            active_badge: (self.snapshot_spec.burst_count > 1).then_some("Burst"),
            target: SearchTarget::ActionCycleBurst,
        });
        items.push(SearchItem {
            title: "Cycle Framing Guide Overlay".to_owned(),
            subtitle: format!(
                "Step through Off / Rule of Thirds / Center Crosshair / 9:16 (now {})",
                match self.composition_guide {
                    CompositionGuide::Off => "Off",
                    CompositionGuide::RuleOfThirds => "3×3 Thirds",
                    CompositionGuide::Crosshair => "Center +",
                    CompositionGuide::Portrait9x16 => "9:16 Safe Zone",
                }
            ),
            category: "Action",
            keywords: "framing guide grid thirds crosshair 9:16 portrait overlay cycle".to_owned(),
            icon: IconName::Grid3x3,
            shortcut_action: None,
            active_badge: (self.composition_guide != CompositionGuide::Off).then_some("On"),
            target: SearchTarget::ActionCycleFramingGuide,
        });
        items.push(SearchItem {
            title: "Switch / Cycle Camera Source".to_owned(),
            subtitle: "Jump to the next connected webcam, phone camera, or virtual source"
                .to_owned(),
            category: "Action",
            keywords: "switch cycle next camera webcam phone source device".to_owned(),
            icon: IconName::Camera,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionCycleCamera,
        });
        items.push(SearchItem {
            title: if self.panel_open {
                "Hide Controls Sidebar"
            } else {
                "Show Controls Sidebar"
            }
            .to_owned(),
            subtitle: "Toggle visibility of the Camera / Effects / Output / Presets sidebar"
                .to_owned(),
            category: "Action",
            keywords: "sidebar panel show hide toggle inspector collapse expand".to_owned(),
            icon: if self.panel_side == PanelSide::Left {
                IconName::PanelLeft
            } else {
                IconName::PanelRight
            },
            shortcut_action: None,
            active_badge: self.panel_open.then_some("Open"),
            target: SearchTarget::ActionToggleSidebar,
        });
        items.push(SearchItem {
            title: "Toggle Virtual Camera".to_owned(),
            subtitle: if cfg!(target_os = "linux") {
                "Start or stop PipeWire / V4L2 virtual camera for OBS, Meet, Discord"
            } else if cfg!(target_os = "windows") {
                "Start or stop Windows virtual camera for OBS, Chrome, Zoom, Teams"
            } else {
                "Start or stop Syphon virtual camera for OBS Studio"
            }
            .to_owned(),
            category: "Action",
            keywords: "vcam virtual webcam obs meet zoom discord pipewire loopback syphon"
                .to_owned(),
            icon: IconName::Radio,
            shortcut_action: Some("vcam"),
            active_badge: self.vcam_state.any_active().then_some("Live"),
            target: SearchTarget::ActionToggleVcam,
        });
        items.push(SearchItem {
            title: "Auto White Balance (1-Click)".to_owned(),
            subtitle: "Sample current frame midtones to neutralize warm or cool casts".to_owned(),
            category: "Action",
            keywords: "wb color balance temperature tint gray world fix".to_owned(),
            icon: IconName::Sparkles,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionAutoWb,
        });
        items.push(SearchItem {
            title: "Mirror Horizontal".to_owned(),
            subtitle: "Flip preview and output left-to-right".to_owned(),
            category: "Action",
            keywords: "flip horizontal reverse selfie mirror".to_owned(),
            icon: IconName::FlipHorizontal2,
            shortcut_action: Some("mirror"),
            active_badge: self.effects_chain.mirror_horizontal.then_some("On"),
            target: SearchTarget::ActionToggleMirror,
        });
        items.push(SearchItem {
            title: "A/B Split Compare".to_owned(),
            subtitle: "Draggable before/after divider comparing Original vs Effects".to_owned(),
            category: "Action",
            keywords: "compare before after divider split preview".to_owned(),
            icon: IconName::Columns2,
            shortcut_action: Some("split_compare"),
            active_badge: self.effects_chain.split_compare.then_some("On"),
            target: SearchTarget::ActionToggleSplit,
        });
        items.push(SearchItem {
            title: "Overexposure Zebra Stripes".to_owned(),
            subtitle: "Preview-only animated stripes highlighting clipped highlights (>94% luma)"
                .to_owned(),
            category: "Assist",
            keywords: "exposure zebras clipping bright highlights assist".to_owned(),
            icon: IconName::Contrast,
            shortcut_action: None,
            active_badge: self.show_zebras.then_some("On"),
            target: SearchTarget::ActionToggleZebras,
        });
        items.push(SearchItem {
            title: "Smart Auto-Framing (Center Stage)".to_owned(),
            subtitle: "Face-tracking digital PTZ with critically-damped smooth zoom & pan"
                .to_owned(),
            category: "AI",
            keywords: "ai face tracking center stage auto framing zoom ptz follow".to_owned(),
            icon: IconName::Sparkles,
            shortcut_action: None,
            active_badge: self.auto_frame.enabled.then_some("On"),
            target: SearchTarget::ActionToggleAutoFrame,
        });
        items.push(SearchItem {
            title: "Luminance Histogram".to_owned(),
            subtitle: "Live 10 Hz brightness distribution chart in preview".to_owned(),
            category: "Assist",
            keywords: "histogram luma exposure graph levels assist".to_owned(),
            icon: IconName::ChartBar,
            shortcut_action: None,
            active_badge: self.show_histogram.then_some("On"),
            target: SearchTarget::ActionToggleHistogram,
        });
        items.push(SearchItem {
            title: "Keyboard Shortcuts".to_owned(),
            subtitle: "View, customize, or reset studio keybinds".to_owned(),
            category: "Settings",
            keywords: "keybinds hotkeys shortcuts keys bindings".to_owned(),
            icon: IconName::Keyboard,
            shortcut_action: Some("settings"),
            active_badge: None,
            target: SearchTarget::OpenSettings(SettingsTab::Shortcuts),
        });
        items.push(SearchItem {
            title: "Remote Control & IPC Socket".to_owned(),
            subtitle:
                "Inspect Unix socket and copy `lecam-cli ctl` commands for Stream Deck / Hyprland"
                    .to_owned(),
            category: "Settings",
            keywords: "ipc socket cli ctl hyprland sway stream deck waybar remote automation"
                .to_owned(),
            icon: IconName::Terminal,
            shortcut_action: None,
            active_badge: self.engine.ipc_socket_path().is_some().then_some("Active"),
            target: SearchTarget::OpenSettings(SettingsTab::RemoteIpc),
        });
        items.push(SearchItem {
            title: "Studio Settings & Capture Folders".to_owned(),
            subtitle: "Theme, close behavior, snapshots folder, and recordings folder".to_owned(),
            category: "Settings",
            keywords: "preferences config folders directory path dark light theme".to_owned(),
            icon: IconName::Settings,
            shortcut_action: Some("settings"),
            active_badge: None,
            target: SearchTarget::OpenSettings(SettingsTab::General),
        });
        items.push(SearchItem {
            title: "Hardware Info, FPS Verifier & Diagnostics".to_owned(),
            subtitle: "Camera driver details, 3s FPS test, logs, JSON report, custom WGSL shaders"
                .to_owned(),
            category: "Settings",
            keywords: "diagnostics logs debug json driver usb fps measure shaders".to_owned(),
            icon: IconName::Activity,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenSettings(SettingsTab::Diagnostics),
        });
        items.push(SearchItem {
            title: "Phone Link (Zero-App QR & USB)".to_owned(),
            subtitle: "Use your Android or iPhone as a low-latency webcam via QR or USB".to_owned(),
            category: "Source",
            keywords: "smartphone phone qr android iphone usb adb mobile camera".to_owned(),
            icon: IconName::Smartphone,
            shortcut_action: None,
            active_badge: self.phone_link_state.running.then_some("Live"),
            target: SearchTarget::OpenPhoneModal(PhoneModalTab::QrLink),
        });
        items.push(SearchItem {
            title: "Larix Broadcaster / RTMP Push Ingest".to_owned(),
            subtitle: "Hardware-decoded RTMP server for Larix or OBS mobile streams".to_owned(),
            category: "Source",
            keywords: "larix rtmp push ingest h264 stream mobile".to_owned(),
            icon: IconName::Radio,
            shortcut_action: None,
            active_badge: self.rtmp_ingest_state.running.then_some("Live"),
            target: SearchTarget::OpenPhoneModal(PhoneModalTab::LarixRtmp),
        });
        items.push(SearchItem {
            title: "Pull Network Stream (HTTP / RTSP / SRT)".to_owned(),
            subtitle: "Connect IP Webcam, DroidCam, or network cameras by URL".to_owned(),
            category: "Source",
            keywords: "ip webcam droidcam rtsp http mjpeg srt url network stream".to_owned(),
            icon: IconName::Globe,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenPhoneModal(PhoneModalTab::NetworkStream),
        });
        items.push(SearchItem {
            title: "Screen / Window Share (Virtual Source)".to_owned(),
            subtitle: "Share a desktop monitor or window through LeCam's GPU pipeline".to_owned(),
            category: "Source",
            keywords: "screen share window monitor desktop portal pipewire capture".to_owned(),
            icon: IconName::Monitor,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenScreenCast,
        });
        items.push(SearchItem {
            title: "Image / Video File Virtual Source".to_owned(),
            subtitle: "Feed a static image or looping video clip into your virtual camera"
                .to_owned(),
            category: "Source",
            keywords: "image video file slide presentation virtual source loop".to_owned(),
            icon: IconName::Image,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenPhoneModal(PhoneModalTab::VirtualSources),
        });
        items.push(SearchItem {
            title: "Captures Gallery".to_owned(),
            subtitle: "Browse recent snapshots and recordings in the lightbox".to_owned(),
            category: "Action",
            keywords: "gallery photos videos recent captures viewer lightbox".to_owned(),
            icon: IconName::Images,
            shortcut_action: Some("gallery"),
            active_badge: None,
            target: SearchTarget::ActionToggleGallery,
        });
        items.push(SearchItem {
            title: "Interface Font Size & Text Scale".to_owned(),
            subtitle: format!(
                "Open Settings → General to pick Small / Default / Large / XL or step size (now {}%)",
                (self.ui_font_scale * 100.0).round() as i32
            ),
            category: "Setting",
            keywords: "font size text scale readability zoom bigger smaller ui".to_owned(),
            icon: IconName::Settings,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenSettingsSection(
                SettingsTab::General,
                SettingsSection::FontSize,
            ),
        });
        items.push(SearchItem {
            title: "Controls Sidebar Position & Width".to_owned(),
            subtitle: format!(
                "Open Settings → General to dock Left/Right or reset width (now {}, {} px)",
                if self.panel_side == PanelSide::Left {
                    "Left"
                } else {
                    "Right"
                },
                self.panel_width.round() as i32
            ),
            category: "Setting",
            keywords: "sidebar panel position left right dock width layout resize".to_owned(),
            icon: if self.panel_side == PanelSide::Left {
                IconName::PanelLeft
            } else {
                IconName::PanelRight
            },
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenSettingsSection(
                SettingsTab::General,
                SettingsSection::SidebarLayout,
            ),
        });
        items.push(SearchItem {
            title: "Color Schemes & Custom Theme (theme.toml)".to_owned(),
            subtitle: format!(
                "Open Settings → General to browse all 9 Dark/Light schemes or configure Matugen / Noctalia theme.toml (now {})",
                self.color_scheme.label()
            ),
            category: "Setting",
            keywords: "color scheme schemes list palette theme custom theme.toml matugen noctalia pywal wallpaper gruvbox catppuccin nord tokyo rose everforest kanagawa solarized".to_owned(),
            icon: IconName::Sparkles,
            shortcut_action: Some("color_schemes"),
            active_badge: None,
            target: SearchTarget::OpenSettingsSection(
                SettingsTab::General,
                SettingsSection::ColorSchemes,
            ),
        });
        items.push(SearchItem {
            title: "Studio Theme (Dark / Light Mode)".to_owned(),
            subtitle: "Open Settings → General to switch Dark and warm off-white Light themes"
                .to_owned(),
            category: "Setting",
            keywords: "theme appearance dark light mode gold color".to_owned(),
            icon: if self.dark_mode {
                IconName::Moon
            } else {
                IconName::Sun
            },
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenSettingsSection(SettingsTab::General, SettingsSection::Theme),
        });
        items.push(SearchItem {
            title: "Snapshots & Recordings Output Folders".to_owned(),
            subtitle: "Open Settings → General to browse or reset photo and video save paths"
                .to_owned(),
            category: "Setting",
            keywords: "folder directory path save storage pictures videos output".to_owned(),
            icon: IconName::FolderOpen,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenSettingsSection(
                SettingsTab::General,
                SettingsSection::CaptureFolders,
            ),
        });
        items.push(SearchItem {
            title: "Window Close & Background Virtual Cam Behavior".to_owned(),
            subtitle: "Open Settings → General to control minimize-to-keep-VCam and HUD".to_owned(),
            category: "Setting",
            keywords: "close minimize background window keep live hud".to_owned(),
            icon: IconName::Settings,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenSettingsSection(
                SettingsTab::General,
                SettingsSection::WindowBehavior,
            ),
        });
        items.push(SearchItem {
            title: "Custom Effect & Preset Shortcuts".to_owned(),
            subtitle: "Open Settings → Shortcuts to bind any key to toggle an effect or preset"
                .to_owned(),
            category: "Setting",
            keywords: "custom shortcut hotkey keybind effect preset toggle bind remap".to_owned(),
            icon: IconName::Keyboard,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenSettingsSection(
                SettingsTab::Shortcuts,
                SettingsSection::ShortcutsCustom,
            ),
        });
        items.push(SearchItem {
            title: "AI Models & On-Demand Cache".to_owned(),
            subtitle: "Open Settings → Diagnostics to download or delete Selfie Seg & UltraFace"
                .to_owned(),
            category: "Setting",
            keywords: "ai models onnx download delete cache selfie ultraface blur framing"
                .to_owned(),
            icon: IconName::Sparkles,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::OpenSettingsSection(
                SettingsTab::Diagnostics,
                SettingsSection::AiModels,
            ),
        });
        items.push(SearchItem {
            title: if self.panel_side == PanelSide::Right {
                "Move Controls Sidebar to Left"
            } else {
                "Move Controls Sidebar to Right"
            }
            .to_owned(),
            subtitle: "Quick action: immediately swap sidebar to the opposite edge".to_owned(),
            category: "Action",
            keywords: "sidebar panel left right dock move swap".to_owned(),
            icon: if self.panel_side == PanelSide::Right {
                IconName::PanelLeft
            } else {
                IconName::PanelRight
            },
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionTogglePanelSide,
        });
        items.push(SearchItem {
            title: "Increase Interface Font Size (+10%)".to_owned(),
            subtitle: format!(
                "Quick action: bump text scale (currently {}%)",
                (self.ui_font_scale * 100.0).round() as i32
            ),
            category: "Action",
            keywords: "font size text bigger larger zoom scale".to_owned(),
            icon: IconName::Plus,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionAdjustFontScale(0.10),
        });
        items.push(SearchItem {
            title: "Decrease Interface Font Size (-10%)".to_owned(),
            subtitle: format!(
                "Quick action: reduce text scale (currently {}%)",
                (self.ui_font_scale * 100.0).round() as i32
            ),
            category: "Action",
            keywords: "font size text smaller compact scale".to_owned(),
            icon: IconName::Minus,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionAdjustFontScale(-0.10),
        });
        items.push(SearchItem {
            title: "Switch Dark / Light Theme".to_owned(),
            subtitle: "Toggle between Dark and Light mode for the active color scheme".to_owned(),
            category: "Action",
            keywords: "theme appearance dark light mode switch toggle".to_owned(),
            icon: if self.dark_mode {
                IconName::Sun
            } else {
                IconName::Moon
            },
            shortcut_action: Some("toggle_theme"),
            active_badge: None,
            target: SearchTarget::ActionToggleTheme,
        });
        items.push(SearchItem {
            title: "Cycle Color Scheme".to_owned(),
            subtitle: format!(
                "Step to the next palette (currently {})",
                self.color_scheme.label()
            ),
            category: "Action",
            keywords: "color scheme palette theme cycle gruvbox catppuccin nord custom".to_owned(),
            icon: IconName::Sparkles,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionCycleColorScheme,
        });
        for &scheme in ColorSchemeId::ALL {
            let active = self.color_scheme == scheme;
            let extra_kw = if scheme == ColorSchemeId::Custom {
                "custom theme.toml matugen noctalia pywal wallpaper dynamic colors"
            } else {
                "color scheme theme palette dark light"
            };
            items.push(SearchItem {
                title: format!("Color Scheme: {}", scheme.label()),
                subtitle: if scheme == ColorSchemeId::Custom {
                    "Apply live-reloaded custom colors from ~/.config/lecam/theme.toml".to_owned()
                } else {
                    format!(
                        "Switch to {} ({} mode)",
                        scheme.label(),
                        if self.dark_mode { "Dark" } else { "Light" }
                    )
                },
                category: "Theme",
                keywords: format!("{} {}", scheme.label().to_ascii_lowercase(), extra_kw),
                icon: IconName::Sparkles,
                shortcut_action: None,
                active_badge: active.then_some("Active"),
                target: SearchTarget::ActionSetColorScheme(scheme),
            });
        }
        items.push(SearchItem {
            title: "Performance Overlay (HUD)".to_owned(),
            subtitle: "Toggle live FPS, latency, and GPU timing telemetry".to_owned(),
            category: "Action",
            keywords: "hud fps stats latency telemetry performance".to_owned(),
            icon: IconName::CircleGauge,
            shortcut_action: Some("hud"),
            active_badge: self.show_hud.then_some("On"),
            target: SearchTarget::ActionToggleHud,
        });
        items.push(SearchItem {
            title: "Focus Mode (Hide Chrome)".to_owned(),
            subtitle: "Show full-bleed camera preview with minimal floating dock".to_owned(),
            category: "Action",
            keywords: "focus compact fullscreen minimal hide sidebar".to_owned(),
            icon: IconName::Maximize2,
            shortcut_action: Some("compact"),
            active_badge: self.compact_mode.then_some("On"),
            target: SearchTarget::ActionToggleCompact,
        });
        items.push(SearchItem {
            title: if self.active_device.is_some() {
                "Release Camera (Disconnect)"
            } else {
                "Reconnect Camera"
            }
            .to_owned(),
            subtitle: "Free camera for OBS/browser or reconnect last device".to_owned(),
            category: "Action",
            keywords: "release disconnect reconnect camera obs free".to_owned(),
            icon: IconName::CameraOff,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionToggleCameraConn,
        });
        items.push(SearchItem {
            title: "Rescan Cameras".to_owned(),
            subtitle: "Re-enumerate connected USB, PipeWire, and virtual video devices".to_owned(),
            category: "Action",
            keywords: "refresh rescan detect cameras usb devices".to_owned(),
            icon: IconName::RefreshCw,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionRefreshDevices,
        });
        items.push(SearchItem {
            title: "Reload Custom WGSL Shaders".to_owned(),
            subtitle: "Recompile user `.wgsl` shader files from your shaders folder".to_owned(),
            category: "Action",
            keywords: "wgsl custom shader reload compile".to_owned(),
            icon: IconName::RefreshCw,
            shortcut_action: None,
            active_badge: None,
            target: SearchTarget::ActionReloadShaders,
        });

        // 2. Settings & Config jump targets (auto-expand the right section!)
        let setting_jumps: &[(&str, &str, &str, IconName, SearchTarget)] = &[
            (
                "Resolution & Frame Rate",
                "Change camera capture size (720p, 1080p) and FPS",
                "resolution fps size capture mode 1080p 720p",
                IconName::Camera,
                SearchTarget::JumpCameraTab {
                    expand_advanced: false,
                },
            ),
            (
                "Framing Guides (Thirds / Center / 9:16)",
                "Preview-only composition lines and vertical 9:16 safe zone",
                "guides grid rule of thirds crosshair 9:16 portrait framing",
                IconName::Camera,
                SearchTarget::JumpCameraTab {
                    expand_advanced: false,
                },
            ),
            (
                "Pixel Format (MJPG / YUYV / NV12)",
                "Select raw sensor encoding format in Camera → Advanced",
                "fourcc pixel format mjpg yuyv nv12 raw encoding",
                IconName::SlidersHorizontal,
                SearchTarget::JumpCameraTab {
                    expand_advanced: true,
                },
            ),
            (
                "Virtual Camera & Output Setup",
                "Open Output → Virtual camera to enable PipeWire / V4L2 / Windows / Syphon webcam sharing",
                "virtual camera vcam webcam obs meet zoom discord pipewire loopback syphon output",
                IconName::Radio,
                SearchTarget::JumpOutputVcam {
                    expand_advanced: false,
                },
            ),
            (
                "Privacy Slate & Custom Image",
                "Pause virtual camera feed or set a custom fallback image",
                "privacy slate pause fallback image vcam",
                IconName::Radio,
                SearchTarget::JumpOutputVcam {
                    expand_advanced: true,
                },
            ),
            (
                "Virtual Camera Output Size (720p / 1080p / 9:16)",
                "Scale or center-crop virtual camera output dimensions",
                "vcam output size resolution 9:16 vertical portrait",
                IconName::Radio,
                SearchTarget::JumpOutputVcam {
                    expand_advanced: true,
                },
            ),
            (
                "Recording Container, Bitrate & Codec",
                "Choose MKV / MP4 / WebM, bitrate (3M–20M), and H.264 / HEVC / AV1 / VP9",
                "container mkv mp4 webm bitrate codec h264 hevc av1 vp9 encoder",
                IconName::Video,
                SearchTarget::JumpOutputRecording {
                    expand_format: true,
                    expand_dsp: false,
                },
            ),
            (
                "Microphone Noise Filter (RNNoise), Gate & Vocal Compressor",
                "Tune RNNoise suppression, gate threshold, rumble filter, compressor, and limiter",
                "microphone mic audio denoise rnnoise noise gate compressor limiter rumble preset",
                IconName::Mic,
                SearchTarget::JumpOutputRecording {
                    expand_format: false,
                    expand_dsp: true,
                },
            ),
            (
                "Snapshot Format (PNG / JPEG / WebP / AVIF), Timer & Burst",
                "Configure still image format, self-timer delay, burst count, and clipboard copy",
                "snapshot photo png jpeg webp avif timer burst clipboard",
                IconName::Camera,
                SearchTarget::JumpOutputSnapshots {
                    expand_advanced: true,
                },
            ),
            (
                "Camera Presets & Scene Profiles",
                "Switch camera looks with live preview swatches or bind scene profiles",
                "presets profiles swatches looks save",
                IconName::Bookmark,
                SearchTarget::JumpPresetsTab,
            ),
        ];
        for (title, sub, kw, icon, target) in setting_jumps {
            items.push(SearchItem {
                title: (*title).to_owned(),
                subtitle: (*sub).to_owned(),
                category: "Setting",
                keywords: (*kw).to_owned(),
                icon: *icon,
                shortcut_action: None,
                active_badge: None,
                target: target.clone(),
            });
        }

        // 3. All Shader Effects & Filters
        for meta in &self.effects_catalog {
            let active = self
                .effects_chain
                .nodes
                .iter()
                .any(|n| n.effect_id == meta.id && n.enabled);
            let param_names = meta
                .params
                .iter()
                .map(|p| p.label.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            items.push(SearchItem {
                title: meta.name.clone(),
                subtitle: effect_description(&meta.id).to_owned(),
                category: "Effect",
                keywords: format!(
                    "{} {} {} filter shader",
                    meta.id,
                    meta.category.label(),
                    param_names
                ),
                icon: IconName::Sparkles,
                shortcut_action: None,
                active_badge: active.then_some("Active"),
                target: SearchTarget::AddOrFocusEffect(meta.id.clone()),
            });
        }

        // 4. Hardware Camera Controls on active device
        for ctrl in self.controls.iter().filter(|c| !c.is_software) {
            let in_effects = matches!(ctrl.group, ControlGroup::Image | ControlGroup::WhiteBalance);
            items.push(SearchItem {
                title: ctrl.name.clone(),
                subtitle: control_description(&ctrl.slug, ctrl.group).to_owned(),
                category: "Control",
                keywords: format!("{} {} hardware v4l2 camera", ctrl.slug, ctrl.group.label()),
                icon: IconName::SlidersHorizontal,
                shortcut_action: None,
                active_badge: (ctrl.value != ctrl.default && ctrl.flags.is_writable())
                    .then_some("Modified"),
                target: if in_effects {
                    SearchTarget::JumpEffectsHwControl(ctrl.id)
                } else {
                    SearchTarget::JumpCameraControl(ctrl.id)
                },
            });
        }

        // 5. Camera Presets
        for preset in &self.presets {
            let active = self.active_preset.as_deref() == Some(preset.id.as_str());
            items.push(SearchItem {
                title: preset.name.clone(),
                subtitle: format!(
                    "Apply camera preset ({} effects)",
                    preset.effects.nodes.len()
                ),
                category: "Preset",
                keywords: format!("preset look style {}", preset.id),
                icon: IconName::Bookmark,
                shortcut_action: None,
                active_badge: active.then_some("Active"),
                target: SearchTarget::ApplyPreset(preset.id.clone()),
            });
        }

        // 6. Scene Profiles
        for prof in &self.profiles {
            let active = self.active_profile.as_deref() == Some(prof.id.as_str());
            items.push(SearchItem {
                title: format!("{} Profile", prof.name),
                subtitle: "Activate or toggle global scene profile".to_owned(),
                category: "Profile",
                keywords: format!("profile scene {}", prof.id),
                icon: IconName::Bookmark,
                shortcut_action: None,
                active_badge: active.then_some("Active"),
                target: SearchTarget::ToggleProfile(prof.id.clone()),
            });
        }

        // 7. Connected Cameras & Virtual Sources
        for dev in self.devices.iter().filter(|d| !d.is_loopback) {
            let active = self.active_device.as_ref().is_some_and(|a| a.id == dev.id);
            let display = clean_device_display_name(&dev.name);
            items.push(SearchItem {
                title: format!("Switch Camera: {display}"),
                subtitle: format!("Open {} ({})", dev.path, dev.driver),
                category: "Camera",
                keywords: format!("camera device source switch {} {}", display, dev.path),
                icon: IconName::Camera,
                shortcut_action: None,
                active_badge: active.then_some("Active"),
                target: SearchTarget::ActionSwitchCamera(dev.id.clone()),
            });
        }

        items
    }

    fn filtered_search_items(&self, cx: &App) -> Vec<SearchItem> {
        let query = self.search_query_input.read(cx).value().trim().to_owned();
        let all = self.build_search_items();
        if query.is_empty() {
            return all.into_iter().take(24).collect();
        }
        let mut scored: Vec<(i32, SearchItem)> = all
            .into_iter()
            .filter_map(|item| {
                let score = score_search_item(&query, &item)?;
                Some((score, item))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
        scored.into_iter().take(28).map(|(_, it)| it).collect()
    }

    pub(crate) fn handle_search_key_nav(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.search_modal_open {
            return false;
        }
        let key = ev.keystroke.key.trim().to_ascii_lowercase();
        let results = self.filtered_search_items(cx);
        match key.as_str() {
            "escape" => {
                self.close_search_modal(window, cx);
                true
            }
            "down" => {
                if !results.is_empty() {
                    self.search_selected_index = (self.search_selected_index + 1) % results.len();
                    cx.notify();
                }
                true
            }
            "up" => {
                if !results.is_empty() {
                    self.search_selected_index = if self.search_selected_index == 0 {
                        results.len() - 1
                    } else {
                        self.search_selected_index - 1
                    };
                    cx.notify();
                }
                true
            }
            "enter" | "return" => {
                if let Some(item) = results.get(self.search_selected_index).cloned() {
                    self.execute_search_target(item.target, window, cx);
                }
                true
            }
            _ => false,
        }
    }

    fn execute_search_target(
        &mut self,
        target: SearchTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_search_modal(window, cx);
        match target {
            SearchTarget::AddOrFocusEffect(effect_id) => {
                let target_inst = if let Some(existing) = self
                    .effects_chain
                    .nodes
                    .iter_mut()
                    .find(|n| n.effect_id == effect_id)
                {
                    existing.enabled = true;
                    let inst = existing.instance_id;
                    self.expanded_effects.insert(inst);
                    self.push_effects_chain(cx);
                    Some(inst)
                } else if let Some(meta) = self
                    .effects_catalog
                    .iter()
                    .find(|m| m.id == effect_id)
                    .cloned()
                {
                    let id = self.next_effect_instance_id;
                    self.next_effect_instance_id += 1;
                    self.effects_chain
                        .nodes
                        .push(EffectNodeSpec::new(id, &meta));
                    self.expanded_effects.insert(id);
                    self.show_effect_library = false;
                    self.push_effects_chain(cx);
                    Some(id)
                } else {
                    None
                };
                if let Some(inst) = target_inst {
                    self.jump_inspector(
                        InspectorTab::Effects,
                        InspectorHighlight::EffectNode(inst),
                        cx,
                    );
                } else {
                    self.panel_open = true;
                    self.compact_mode = false;
                    self.active_tab = InspectorTab::Effects;
                    self.sync_mic_monitor();
                }
            }
            SearchTarget::ApplyPreset(preset_id) => {
                self.jump_inspector(InspectorTab::Presets, InspectorHighlight::PresetsTop, cx);
                self.engine.send(Command::ApplyPreset { preset_id });
            }
            SearchTarget::ToggleProfile(profile_id) => {
                let next = if self.active_profile.as_deref() == Some(profile_id.as_str()) {
                    None
                } else {
                    Some(profile_id)
                };
                self.engine.send(Command::ActivateProfile(next));
            }
            SearchTarget::JumpCameraTab { expand_advanced } => {
                if expand_advanced {
                    self.show_camera_details = true;
                }
                self.jump_inspector(
                    InspectorTab::Camera,
                    if expand_advanced {
                        InspectorHighlight::CameraDetails
                    } else {
                        InspectorHighlight::CameraCapture
                    },
                    cx,
                );
            }
            SearchTarget::JumpCameraControl(ctrl_id) => {
                self.jump_inspector(
                    InspectorTab::Camera,
                    InspectorHighlight::Control(ctrl_id),
                    cx,
                );
            }
            SearchTarget::JumpEffectsHwControl(ctrl_id) => {
                self.show_fx_hw_image = true;
                self.jump_inspector(
                    InspectorTab::Effects,
                    InspectorHighlight::Control(ctrl_id),
                    cx,
                );
            }
            SearchTarget::JumpOutputVcam { expand_advanced } => {
                if expand_advanced {
                    self.show_vcam_advanced = true;
                }
                self.jump_inspector(
                    InspectorTab::Output,
                    if expand_advanced {
                        InspectorHighlight::OutputVcamAdvanced
                    } else {
                        InspectorHighlight::OutputVcam
                    },
                    cx,
                );
            }
            SearchTarget::JumpOutputRecording {
                expand_format,
                expand_dsp,
            } => {
                if expand_format {
                    self.show_rec_format = true;
                }
                if expand_dsp {
                    self.show_audio_dsp = true;
                }
                let hl = if expand_format {
                    InspectorHighlight::OutputRecordingFormat
                } else if expand_dsp {
                    InspectorHighlight::OutputAudioDsp
                } else {
                    InspectorHighlight::OutputRecording
                };
                self.jump_inspector(InspectorTab::Output, hl, cx);
            }
            SearchTarget::JumpOutputSnapshots { expand_advanced } => {
                if expand_advanced {
                    self.show_snap_advanced = true;
                }
                self.jump_inspector(
                    InspectorTab::Output,
                    InspectorHighlight::OutputSnapshots,
                    cx,
                );
            }
            SearchTarget::JumpPresetsTab => {
                if self.preset_swatches.is_empty() {
                    self.engine.send(Command::GeneratePresetSwatches);
                }
                self.jump_inspector(InspectorTab::Presets, InspectorHighlight::PresetsTop, cx);
            }
            SearchTarget::OpenSettings(tab) => {
                self.open_settings_modal(tab, cx);
            }
            SearchTarget::OpenSettingsSection(tab, section) => {
                self.open_settings_section(tab, section, cx);
            }
            SearchTarget::OpenPhoneModal(tab) => {
                self.open_phone_modal(tab, cx);
            }
            SearchTarget::OpenScreenCast => {
                self.engine.send(Command::OpenScreenCast);
            }
            SearchTarget::ActionSnapshot => {
                self.engine
                    .send(Command::TakeSnapshot(self.snapshot_spec.clone()));
            }
            SearchTarget::ActionToggleRecord => {
                self.toggle_recording_public();
            }
            SearchTarget::ActionToggleRecordPause => {
                self.toggle_record_pause(cx);
            }
            SearchTarget::ActionCycleTimer => {
                self.cycle_snapshot_timer(cx);
            }
            SearchTarget::ActionCycleBurst => {
                self.cycle_snapshot_burst(cx);
            }
            SearchTarget::ActionCycleFramingGuide => {
                self.cycle_framing_guide(cx);
            }
            SearchTarget::ActionCycleCamera => {
                self.cycle_camera_source(cx);
            }
            SearchTarget::ActionSwitchCamera(dev_id) => {
                self.engine.send(Command::OpenDevice(dev_id));
            }
            SearchTarget::ActionToggleSidebar => {
                self.panel_open = !self.panel_open;
                self.persist_ui_prefs();
                self.sync_mic_monitor();
            }
            SearchTarget::ActionToggleVcam => {
                self.toggle_quick_vcam_public(cx);
            }
            SearchTarget::ActionToggleMirror => {
                self.effects_chain.mirror_horizontal = !self.effects_chain.mirror_horizontal;
                self.push_effects_chain(cx);
            }
            SearchTarget::ActionToggleSplit => {
                self.effects_chain.split_compare = !self.effects_chain.split_compare;
                self.push_effects_chain(cx);
            }
            SearchTarget::ActionToggleZebras => {
                self.show_zebras = !self.show_zebras;
                self.engine.send(Command::SetZebraEnabled(self.show_zebras));
                self.persist_ui_prefs();
            }
            SearchTarget::ActionToggleHistogram => {
                self.show_histogram = !self.show_histogram;
                self.engine
                    .send(Command::SetHistogramEnabled(self.show_histogram));
                self.persist_ui_prefs();
            }
            SearchTarget::ActionToggleAutoFrame => {
                let next = !self.auto_frame.enabled;
                self.panel_open = true;
                self.compact_mode = false;
                self.active_tab = InspectorTab::Camera;
                self.request_enable_auto_frame(next, cx);
            }
            SearchTarget::ActionAutoWb => {
                self.engine.send(Command::AutoWhiteBalance);
            }
            SearchTarget::ActionToggleHud => {
                self.show_hud = !self.show_hud;
                self.persist_ui_prefs();
            }
            SearchTarget::ActionToggleCompact => {
                self.compact_mode = !self.compact_mode;
                self.persist_ui_prefs();
                self.sync_mic_monitor();
            }
            SearchTarget::ActionToggleGallery => {
                self.gallery_open = !self.gallery_open;
                if self.gallery_open {
                    self.refresh_recent_captures();
                    self.ensure_thumbnails_queued(cx);
                }
            }
            SearchTarget::ActionToggleTheme => {
                self.toggle_dark_light_theme(Some(window), cx);
            }
            SearchTarget::ActionSetColorScheme(scheme) => {
                self.set_color_scheme(scheme, Some(window), cx);
            }
            SearchTarget::ActionCycleColorScheme => {
                self.cycle_color_scheme(Some(window), cx);
            }
            SearchTarget::ActionTogglePanelSide => {
                self.panel_side = match self.panel_side {
                    PanelSide::Right => PanelSide::Left,
                    PanelSide::Left => PanelSide::Right,
                };
                self.panel_open = true;
                self.persist_ui_prefs();
            }
            SearchTarget::ActionAdjustFontScale(delta) => {
                self.ui_font_scale = (self.ui_font_scale + delta).clamp(0.85, 1.45);
                apply_ui_font_scale(self.ui_font_scale, window, cx);
                self.persist_ui_prefs();
            }
            SearchTarget::ActionToggleCameraConn => {
                self.toggle_camera_connection(cx);
            }
            SearchTarget::ActionRefreshDevices => {
                self.engine.send(Command::RefreshDevices);
                self.show_toast("Rescanned video devices".to_owned(), false, cx);
            }
            SearchTarget::ActionReloadShaders => {
                self.engine.send(Command::ReloadShaders);
                self.show_toast("Reloaded custom WGSL shaders".to_owned(), false, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn render_search_modal(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let card_bg = cx.theme().popover;
        let well_bg = cx.theme().muted;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;
        let success = cx.theme().success;

        let results = self.filtered_search_items(cx);
        if self.search_selected_index >= results.len() {
            self.search_selected_index = 0;
        }
        let selected_idx = self.search_selected_index;
        let resolved_kb = self.resolved_keybindings();

        let result_rows: Vec<AnyElement> = results
            .into_iter()
            .enumerate()
            .map(|(idx, item)| {
                let is_sel = idx == selected_idx;
                let target = item.target.clone();
                let shortcut_hint = item.shortcut_action.and_then(|aid| {
                    let k = resolved_kb.get(aid).map(String::as_str).unwrap_or("");
                    (!k.trim().is_empty()).then(|| format_keycap_display(k))
                });

                div()
                    .id(("search-res", idx))
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .cursor_pointer()
                    .bg(if is_sel {
                        primary.opacity(0.16)
                    } else {
                        transparent_black()
                    })
                    .border_1()
                    .border_color(if is_sel {
                        primary.opacity(0.55)
                    } else {
                        transparent_black()
                    })
                    .hover(|s| s.bg(well_bg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.execute_search_target(target.clone(), window, cx);
                        }),
                    )
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_flex()
                            .items_center()
                            .gap_2p5()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(26.0))
                                    .rounded_md()
                                    .bg(well_bg)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(if is_sel { primary } else { muted })
                                    .child(Icon::new(item.icon).xsmall()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(fg)
                                                    .child(item.title),
                                            )
                                            .when_some(item.active_badge, |d, badge| {
                                                d.child(
                                                    div()
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded_sm()
                                                        .bg(success.opacity(0.16))
                                                        .text_xs()
                                                        .text_color(success)
                                                        .child(badge),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .overflow_hidden()
                                            .child(item.subtitle),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .when_some(shortcut_hint, |d, keycap| {
                                d.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(well_bg)
                                        .border_1()
                                        .border_color(border)
                                        .text_xs()
                                        .text_color(fg)
                                        .child(keycap),
                                )
                            })
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(well_bg)
                                    .text_xs()
                                    .text_color(muted)
                                    .child(item.category),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        let search_input = self.search_query_input.clone();

        div()
            .id("search-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.58))
            .flex()
            .items_start()
            .justify_center()
            .pt(px(76.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_search_modal(window, cx);
                }),
            )
            .child(
                div()
                    .id("search-modal-card")
                    .w(px(580.0))
                    .max_h(px(500.0))
                    .p_3p5()
                    .rounded_2xl()
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .text_color(fg)
                    .shadow_lg()
                    .v_flex()
                    .gap_2p5()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .pb_2()
                            .border_b_1()
                            .border_color(border)
                            .child(Icon::new(IconName::Search).small().text_color(muted))
                            .child(text_input_box(Input::new(&search_input).small()))
                            .child(
                                Button::new("search-close-btn")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .tooltip("Close (Esc)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_search_modal(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("search-results-scroll")
                            .flex_1()
                            .max_h(px(370.0))
                            .v_flex()
                            .gap_1()
                            .overflow_y_scrollbar()
                            .when(result_rows.is_empty(), |d| {
                                d.child(
                                    div()
                                        .py_8()
                                        .text_center()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("No matching feature, effect, setting, or preset."),
                                )
                            })
                            .children(result_rows),
                    )
                    .child(
                        div()
                            .pt_1p5()
                            .border_t_1()
                            .border_color(border.opacity(0.6))
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .text_xs()
                            .text_color(muted)
                            .child("Type any effect, control, preset, or setting name")
                            .child("↑↓ Navigate  ·  Enter Open  ·  Esc Close"),
                    ),
            )
    }
}

/// Priority tier bonus so main **Setting** & **Control** destinations rank above granular
/// quick-actions or individual scheme switches when a query matches both equally well
/// (e.g. searching `color scheme` shows the Color Schemes setting #1, with specific themes below).
fn category_priority_bonus(category: &str) -> i32 {
    match category {
        "Setting" | "Settings" => 36,
        "Control" => 30,
        "Source" => 26,
        "AI" => 24,
        "Effect" => 22,
        "Assist" => 18,
        "Preset" | "Profile" => 14,
        "Camera" => 10,
        "Action" => 6,
        "Theme" => 0,
        _ => 0,
    }
}

/// Strips spaces and punctuation, keeping only lowercase ASCII alphanumerics so compound queries
/// like `colorscheme`, `fontsize`, `whitebalance`, or `themetoml` match spaced titles identically.
fn collapse_alnum(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Splits text into lowercase alphanumeric words plus adjacent 2-word compounds
/// (e.g. `["color", "scheme", "colorscheme"]`) for typo-tolerant word matching.
fn words_with_compounds(s: &str) -> Vec<String> {
    let words: Vec<String> = s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect();
    let mut out = words.clone();
    for pair in words.windows(2) {
        out.push(format!("{}{}", pair[0], pair[1]));
    }
    out
}

/// Optimal String Alignment (Damerau-Levenshtein) edit distance supporting insertions, deletions,
/// substitutions, and adjacent character transpositions (e.g. `brigtness`, `colrscheme`, `catpucin`).
fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let n = a.len();
    let m = b.len();
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate().take(n + 1) {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate().take(m + 1) {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[n][m]
}

/// Returns the smallest edit distance `<= max_dist` between `tok` and any candidate word/compound.
fn best_word_edit_distance(tok: &str, candidates: &[String], max_dist: usize) -> Option<usize> {
    let tok_len = tok.len();
    let mut best: Option<usize> = None;
    for cand in candidates {
        let clen = cand.len();
        if clen.abs_diff(tok_len) > max_dist {
            continue;
        }
        let dist = damerau_levenshtein(tok, cand);
        if dist <= max_dist && best.is_none_or(|b| dist < b) {
            best = Some(dist);
            if dist == 0 {
                break;
            }
        }
    }
    best
}

/// Compact ordered-subsequence fuzzy match (e.g. `clrscm` -> `colorschemes`, `fntsz` -> `fontsize`).
/// Rejects overly scattered matches so unrelated titles don't pollute search results.
fn compact_subsequence_score(needle: &str, haystack: &str) -> Option<i32> {
    let n: Vec<char> = needle.chars().collect();
    if n.len() < 3 {
        return None;
    }
    let h: Vec<char> = haystack.chars().collect();
    if h.len() < n.len() {
        return None;
    }
    let mut ni = 0usize;
    let mut first_pos: Option<usize> = None;
    let mut last_pos = 0usize;
    let mut prev_pos: Option<usize> = None;
    let mut consecutive = 0i32;

    for (hi, &ch) in h.iter().enumerate() {
        if ch == n[ni] {
            if first_pos.is_none() {
                first_pos = Some(hi);
            }
            if prev_pos.is_some_and(|p| p + 1 == hi) {
                consecutive += 1;
            }
            prev_pos = Some(hi);
            last_pos = hi;
            ni += 1;
            if ni == n.len() {
                break;
            }
        }
    }
    if ni < n.len() {
        return None;
    }
    let span = last_pos - first_pos.unwrap_or(0) + 1;
    let max_span = n.len() * 3 + 3;
    if span > max_span {
        return None;
    }
    let tightness = (max_span - span) as i32;
    Some(42 + (consecutive * 3).min(12) + tightness.min(8))
}

#[allow(clippy::too_many_arguments)]
fn score_token(
    tok_raw: &str,
    tok_c: &str,
    title_l: &str,
    title_c: &str,
    title_words: &[String],
    cat_l: &str,
    kw_l: &str,
    kw_c: &str,
    kw_words: &[String],
    sub_l: &str,
    sub_c: &str,
) -> Option<i32> {
    if tok_c.is_empty() {
        return Some(0);
    }

    // 1. Direct & spaceless title matches
    if title_l == tok_raw || title_c == tok_c {
        return Some(135);
    }
    if title_l.starts_with(tok_raw) || title_c.starts_with(tok_c) {
        return Some(102);
    }
    if title_words.iter().any(|w| w == tok_c) {
        return Some(96);
    }
    if title_words.iter().any(|w| w.starts_with(tok_c)) {
        return Some(86);
    }
    if title_l.contains(tok_raw) || title_c.contains(tok_c) {
        return Some(72);
    }

    // 2. Typo tolerance on title words & adjacent compounds
    let max_dist = match tok_c.len() {
        0..=3 => 0,
        4..=6 => 1,
        _ => 2,
    };
    if max_dist > 0
        && let Some(dist) = best_word_edit_distance(tok_c, title_words, max_dist)
    {
        return Some(76 - (dist as i32) * 8);
    }

    // 3. Compact ordered-subsequence match on collapsed title (e.g. `clrscm`, `fntsz`)
    if let Some(subseq) = compact_subsequence_score(tok_c, title_c) {
        return Some(subseq);
    }

    // 4. Category, keyword (exact + spaceless + typo), and subtitle fallback
    if cat_l.contains(tok_raw) {
        return Some(36);
    }
    if kw_l.contains(tok_raw) || kw_c.contains(tok_c) {
        return Some(32);
    }
    if max_dist > 0
        && let Some(dist) = best_word_edit_distance(tok_c, kw_words, max_dist)
    {
        return Some(26 - (dist as i32) * 6);
    }
    if sub_l.contains(tok_raw) || sub_c.contains(tok_c) {
        return Some(18);
    }

    None
}

fn score_search_item(query: &str, item: &SearchItem) -> Option<i32> {
    let query_l = query.trim().to_ascii_lowercase();
    let full_c = collapse_alnum(&query_l);
    if full_c.is_empty() {
        return None;
    }

    let title_l = item.title.to_ascii_lowercase();
    let title_c = collapse_alnum(&title_l);
    let title_words = words_with_compounds(&title_l);
    let cat_l = item.category.to_ascii_lowercase();
    let kw_l = item.keywords.to_ascii_lowercase();
    let kw_c = collapse_alnum(&kw_l);
    let kw_words = words_with_compounds(&kw_l);
    let sub_l = item.subtitle.to_ascii_lowercase();
    let sub_c = collapse_alnum(&sub_l);

    let tokens: Vec<&str> = query_l.split_whitespace().collect();
    let mut token_sum = 0i32;
    let mut all_tokens_matched = true;
    for tok in &tokens {
        let tok_c = collapse_alnum(tok);
        if let Some(s) = score_token(
            tok,
            &tok_c,
            &title_l,
            &title_c,
            &title_words,
            &cat_l,
            &kw_l,
            &kw_c,
            &kw_words,
            &sub_l,
            &sub_c,
        ) {
            token_sum += s;
        } else {
            all_tokens_matched = false;
            break;
        }
    }

    // Average per-token score so `color scheme` (2 tokens) and `colorscheme` (1 token)
    // produce comparable rankings against title phrase bonuses & category priority!
    let mut score = if all_tokens_matched {
        token_sum / (tokens.len().max(1) as i32)
    } else {
        // Fallback: match the full spaceless query directly (handles arbitrary spacing like `col or scheme`)
        score_token(
            &query_l,
            &full_c,
            &title_l,
            &title_c,
            &title_words,
            &cat_l,
            &kw_l,
            &kw_c,
            &kw_words,
            &sub_l,
            &sub_c,
        )?
    };

    // Whole-query phrase bonus (works identically for `color scheme` and `colorscheme`)
    if title_c == full_c {
        score += 60;
    } else if title_c.starts_with(&full_c) {
        score += 36;
    } else if title_c.contains(&full_c) {
        score += 24;
    } else if kw_c.contains(&full_c) {
        score += 10;
    }

    score += category_priority_bonus(item.category);
    if item.active_badge.is_some() {
        score += 4;
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(title: &str, category: &'static str, keywords: &str, active: bool) -> SearchItem {
        SearchItem {
            title: title.to_owned(),
            subtitle: String::new(),
            category,
            keywords: keywords.to_owned(),
            icon: IconName::Sparkles,
            shortcut_action: None,
            active_badge: active.then_some("Active"),
            target: SearchTarget::JumpPresetsTab,
        }
    }

    fn rank<'a>(query: &str, items: &'a [SearchItem]) -> Vec<&'a str> {
        let mut scored: Vec<(i32, &str)> = items
            .iter()
            .filter_map(|it| score_search_item(query, it).map(|s| (s, it.title.as_str())))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        scored.into_iter().map(|(_, t)| t).collect()
    }

    #[::core::prelude::v1::test]
    fn color_scheme_setting_ranks_above_individual_schemes_for_spaced_and_spaceless_queries() {
        let items = vec![
            mk(
                "Color Schemes & Custom Theme (theme.toml)",
                "Setting",
                "color scheme schemes palette theme custom catppuccin gruvbox nord",
                false,
            ),
            mk("Cycle Color Scheme", "Action", "color scheme cycle", false),
            mk(
                "Color Scheme: LeCam Gold",
                "Theme",
                "lecam gold color scheme theme",
                true,
            ),
            mk(
                "Color Scheme: Catppuccin",
                "Theme",
                "catppuccin color scheme theme",
                false,
            ),
            mk(
                "Color Scheme: Gruvbox",
                "Theme",
                "gruvbox color scheme theme",
                false,
            ),
        ];

        let r_spaced = rank("color scheme", &items);
        let r_joined = rank("colorscheme", &items);
        let r_typo = rank("colrscheme", &items);

        assert_eq!(r_spaced[0], "Color Schemes & Custom Theme (theme.toml)");
        assert_eq!(r_joined[0], "Color Schemes & Custom Theme (theme.toml)");
        assert_eq!(r_typo[0], "Color Schemes & Custom Theme (theme.toml)");
        assert_eq!(r_spaced.len(), items.len());
        assert_eq!(r_joined.len(), items.len());

        // Naming a specific scheme directly still puts that scheme #1!
        assert_eq!(rank("catppuccin", &items)[0], "Color Scheme: Catppuccin");
        assert_eq!(rank("catpucin", &items)[0], "Color Scheme: Catppuccin");
    }

    #[::core::prelude::v1::test]
    fn main_settings_rank_above_quick_actions_for_font_size_sidebar_and_typos() {
        let items = vec![
            mk(
                "Interface Font Size & Text Scale",
                "Setting",
                "font size text scale",
                false,
            ),
            mk(
                "Increase Interface Font Size (+10%)",
                "Action",
                "font size bigger",
                false,
            ),
            mk(
                "Decrease Interface Font Size (-10%)",
                "Action",
                "font size smaller",
                false,
            ),
            mk(
                "Controls Sidebar Position & Width",
                "Setting",
                "sidebar panel left right dock",
                false,
            ),
            mk(
                "Move Controls Sidebar to Left",
                "Action",
                "sidebar panel left dock",
                false,
            ),
            mk("Brightness", "Control", "brightness image camera", false),
        ];

        assert_eq!(
            rank("font size", &items)[0],
            "Interface Font Size & Text Scale"
        );
        assert_eq!(
            rank("fontsize", &items)[0],
            "Interface Font Size & Text Scale"
        );
        assert_eq!(
            rank("sidebar", &items)[0],
            "Controls Sidebar Position & Width"
        );
        assert_eq!(rank("brigtness", &items)[0], "Brightness");
    }
}
