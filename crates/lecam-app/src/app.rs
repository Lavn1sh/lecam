use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        input::{InputEvent, InputState},
        slider::{SliderEvent, SliderState},
    },
    prelude::FluentBuilder as _,
    *,
};
use lecam_config::{
    ColorSchemeId, CompositionGuide, ConfigStore, CustomShortcut, CustomShortcutTarget,
    CustomThemeFile, DevicePreset, PanelSide, Profile, ThemePreference,
};
use lecam_core::{
    AiModelKind, AiModelsStatus, AudioSourceInfo, AutoFrameConfig, BackendKind, ContainerFormat,
    ControlDesc, ControlKind, DeviceId, DeviceInfo, EffectChainSpec, EffectMeta, EffectNodeSpec,
    FormatCaps, FrameFormat, ModelDownloadState, NetworkCameraSpec, ParamKind, ParamValue,
    PhoneLinkState, PipelineStats, RecordSpec, RecordingState, RtmpIngestState, SnapshotSpec,
    VcamSpec, VcamState, VideoCodecPref, VirtualSourceKind, VirtualSourceSpec,
};
use lecam_engine::{Command, EngineHandle, EngineOptions, Event};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::{
    gallery::{
        CapturedMedia, MediaKind, ThumbnailCache, open_path_externally, reveal_in_file_manager,
        scan_recent_captures,
    },
    keybinds::{format_keycap_display, keystroke_to_binding_string},
    phone_modal::PhoneModalTab,
    preview_sink::{AdaptivePreviewSink, aspect_fit_bounds},
    settings_modal::{CustomShortcutPickerTab, SettingsSection, SettingsTab},
    theme::{apply_studio_theme, apply_ui_font_scale, build_themed_logo_image},
};

gpui_kit::actions!(
    lecam,
    [
        TakeSnapshotAction,
        ToggleRecordAction,
        ToggleVcamAction,
        ToggleMirrorAction,
        ToggleSplitCompareAction,
        ToggleCompactAction,
        ToggleHudAction,
        ToggleGalleryAction,
        ToggleThemeAction,
        OpenColorSchemesAction,
        OpenSearchAction,
        OpenSettingsAction,
        CloseOverlayAction,
        GalleryPrevAction,
        GalleryNextAction,
        QuitAction,
    ]
);

/// Identifies which slider currently has its inline manual numeric text editor active.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NumericEditTarget {
    Control(u32),
    EffectParam(u64, String),
    NoiseThreshold,
    AutoFrameHeadroom,
}

#[derive(Clone, Debug)]
pub(crate) struct ToastBanner {
    pub message: String,
    pub is_error: bool,
    pub media: Option<(PathBuf, MediaKind)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorTab {
    Camera,
    Effects,
    Output,
    Presets,
}

/// Specific inspector target for `Ctrl+K` Quick Search auto-scroll & accent highlight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InspectorHighlight {
    CameraCapture,
    CameraDetails,
    Control(u32),
    EffectNode(u64),
    EffectsHwImage,
    OutputVcam,
    OutputVcamAdvanced,
    OutputRecording,
    OutputRecordingFormat,
    OutputAudioDsp,
    OutputSnapshots,
    PresetsTop,
}

const LECAM_MARK_PNG: &[u8] = include_bytes!("../../../assets/lecam-mark.png");

pub struct LeCamApp {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) engine: EngineHandle,
    pub(crate) store: ConfigStore,
    pub(crate) preview_sink: Rc<RefCell<AdaptivePreviewSink>>,
    pub(crate) viewport_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) logo_image: Arc<Image>,

    pub(crate) devices: Vec<DeviceInfo>,
    pub(crate) active_device: Option<DeviceInfo>,
    pub(crate) last_device_id: Option<DeviceId>,
    pub(crate) active_format: Option<FrameFormat>,
    pub(crate) formats: Vec<FormatCaps>,
    pub(crate) controls: Vec<ControlDesc>,
    pub(crate) presets: Vec<DevicePreset>,
    pub(crate) active_preset: Option<String>,
    pub(crate) profiles: Vec<Profile>,
    pub(crate) active_profile: Option<String>,

    pub(crate) effects_catalog: Vec<EffectMeta>,
    pub(crate) effects_chain: EffectChainSpec,
    pub(crate) next_effect_instance_id: u64,

    pub(crate) snapshot_spec: SnapshotSpec,
    pub(crate) record_spec: RecordSpec,
    pub(crate) recording_state: RecordingState,
    pub(crate) vcam_spec: VcamSpec,
    pub(crate) vcam_state: VcamState,
    pub(crate) audio_sources: Vec<AudioSourceInfo>,
    pub(crate) network_cameras: Vec<NetworkCameraSpec>,
    pub(crate) virtual_sources: Vec<VirtualSourceSpec>,
    pub(crate) phone_link_state: PhoneLinkState,
    pub(crate) adb_installing: bool,
    pub(crate) rtmp_ingest_state: RtmpIngestState,
    pub(crate) phone_modal_open: bool,
    pub(crate) phone_modal_tab: PhoneModalTab,
    pub(crate) stats: PipelineStats,

    pub(crate) active_tab: InspectorTab,
    pub(crate) panel_open: bool,
    pub(crate) panel_side: PanelSide,
    pub(crate) panel_width: f32,
    pub(crate) resizing_panel: bool,
    pub(crate) dragging_panel_dock: bool,
    pub(crate) panel_dock_target: Option<PanelSide>,
    pub(crate) ui_font_scale: f32,
    pub(crate) compact_mode: bool,
    pub(crate) show_hud: bool,
    pub(crate) show_zebras: bool,
    pub(crate) show_histogram: bool,
    pub(crate) histogram_bins: Vec<u8>,
    pub(crate) preset_swatches: HashMap<String, Arc<Image>>,
    pub(crate) ai_models_status: AiModelsStatus,
    pub(crate) auto_frame: AutoFrameConfig,
    pub(crate) pending_enable_auto_frame: bool,
    pub(crate) composition_guide: CompositionGuide,
    pub(crate) dark_mode: bool,
    pub(crate) color_scheme: ColorSchemeId,
    pub(crate) custom_theme: Option<CustomThemeFile>,
    pub(crate) custom_theme_error: Option<String>,
    _theme_watcher: Option<RecommendedWatcher>,
    pub(crate) show_camera_details: bool,
    pub(crate) show_vcam_advanced: bool,
    pub(crate) show_rec_format: bool,
    pub(crate) show_audio_dsp: bool,
    pub(crate) show_snap_advanced: bool,
    pub(crate) show_fx_hw_image: bool,
    pub(crate) show_effect_library: bool,
    pub(crate) expanded_effects: HashSet<u64>,
    pub(crate) keybindings: BTreeMap<String, String>,
    pub(crate) custom_shortcuts: Vec<CustomShortcut>,
    pub(crate) custom_shortcut_picker_tab: CustomShortcutPickerTab,
    pub(crate) settings_modal_open: bool,
    pub(crate) settings_modal_tab: SettingsTab,
    pub(crate) highlighted_setting: Option<SettingsSection>,
    pub(crate) settings_scroll: ScrollHandle,
    pub(crate) settings_scroll_anchor: ScrollAnchor,
    pub(crate) pending_settings_scroll: bool,
    pub(crate) inspector_scroll: ScrollHandle,
    pub(crate) inspector_scroll_anchor: ScrollAnchor,
    pub(crate) highlighted_inspector: Option<InspectorHighlight>,
    pub(crate) pending_inspector_scroll: bool,
    pub(crate) capturing_shortcut: Option<String>,
    pub(crate) search_modal_open: bool,
    pub(crate) search_selected_index: usize,
    pub(crate) active_numeric_edit: Option<NumericEditTarget>,
    pub(crate) gallery_open: bool,
    pub(crate) gallery_index: usize,
    pub(crate) recent_captures: Vec<CapturedMedia>,
    pub(crate) thumb_cache: ThumbnailCache,
    pub(crate) dragging_split: bool,
    pub(crate) snapshot_countdown: Option<u32>,
    pub(crate) last_measured_fps: Option<(f32, f32)>,
    pub(crate) toast: Option<ToastBanner>,
    toast_seq: u64,
    pub(crate) log_path: PathBuf,
    pub(crate) keep_running_when_vcam_active: bool,
    pub(crate) close_prompt_open: bool,
    force_quit: bool,
    window_size: (f32, f32),
    _window_bounds_sub: Subscription,

    pub(crate) preset_name_input: Entity<InputState>,
    pub(crate) paused_slate_input: Entity<InputState>,
    pub(crate) net_cam_name_input: Entity<InputState>,
    pub(crate) net_cam_url_input: Entity<InputState>,
    pub(crate) search_query_input: Entity<InputState>,
    _search_input_sub: Subscription,
    pub(crate) effect_filter_input: Entity<InputState>,
    _effect_filter_sub: Subscription,
    pub(crate) numeric_edit_input: Entity<InputState>,
    _numeric_edit_sub: Subscription,
    pub(crate) effect_path_inputs: HashMap<(u64, String), Entity<InputState>>,
    control_sliders: HashMap<u32, (Entity<SliderState>, Subscription)>,
    effect_sliders: HashMap<(u64, String), (Entity<SliderState>, Subscription)>,
    noise_threshold_slider: Option<(Entity<SliderState>, Subscription)>,
    auto_frame_headroom_slider: Option<(Entity<SliderState>, Subscription)>,
}

/// Migrates legacy combined `"image_overlay"` nodes from older presets into the
/// separate `"watermark"` or `"frame_overlay"` effects based on their saved `mode`.
fn migrate_legacy_overlay_nodes(chain: &mut EffectChainSpec) {
    for node in &mut chain.nodes {
        if node.effect_id == "image_overlay" {
            let is_full = node
                .params
                .get("mode")
                .and_then(|v| v.as_choice())
                .unwrap_or(0)
                == 1;
            node.params.remove("mode");
            if is_full {
                node.effect_id = "frame_overlay".to_owned();
                node.params.remove("corner");
                node.params.remove("scale");
                node.params.remove("margin");
            } else {
                node.effect_id = "watermark".to_owned();
            }
        }
    }
}

/// Trims redundant UVC card suffixes such as `"HP TrueVision HD Camera: HP Tru"` -> `"HP TrueVision HD Camera"`.
pub(crate) fn clean_device_display_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((left, right)) = trimmed.split_once(": ") {
        let l = left.trim();
        let r = right.trim();
        if !l.is_empty()
            && !r.is_empty()
            && l.to_ascii_lowercase().starts_with(&r.to_ascii_lowercase())
        {
            return l.to_owned();
        }
    }
    trimmed.to_owned()
}

fn truncate_pill_label(raw: &str, max_chars: usize) -> String {
    let count = raw.chars().count();
    if count <= max_chars {
        raw.to_owned()
    } else {
        let mut s: String = raw.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

impl LeCamApp {
    pub fn new(
        include_synthetic: bool,
        log_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Self> {
        let store = ConfigStore::open()?;
        let settings = store.load_settings().unwrap_or_default();

        let dark_mode = settings.theme != ThemePreference::Light;
        let color_scheme = settings.color_scheme;
        let (custom_theme, custom_theme_error) = match store.load_custom_theme() {
            Ok(opt) => (opt, None),
            Err(err) => (None, Some(err.to_string())),
        };
        let ui_font_scale = settings.ui_font_scale.clamp(0.85, 1.45);
        let panel_width = settings.panel_width.clamp(320.0, 640.0);
        let panel_side = settings.panel_side;
        apply_studio_theme(
            dark_mode,
            color_scheme,
            custom_theme.as_ref(),
            Some(window),
            cx,
        );
        apply_ui_font_scale(ui_font_scale, window, cx);

        let engine = EngineHandle::spawn(EngineOptions {
            include_synthetic_camera: include_synthetic,
            config_store: Some(store.clone()),
            initial_gpu: None,
            auto_open_first_device: true,
            persist_settings: true,
            enable_ipc: true,
            ipc_socket_path: None,
        })?;

        let mut sink = AdaptivePreviewSink::new();
        sink.sync_gpu_context(&engine);

        let logo_image = build_themed_logo_image(
            LECAM_MARK_PNG,
            color_scheme,
            dark_mode,
            custom_theme.as_ref(),
        );
        let preset_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Preset name"));
        let net_cam_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. Pixel 8 Pro / IP Cam"));
        let net_cam_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("http://192.168.1.50:8080/video or rtsp://...")
        });
        let initial_slate = settings
            .vcam
            .paused_image_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let paused_slate_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("Optional PNG/JPEG/WebP path");
            if !initial_slate.is_empty() {
                st.set_value(initial_slate, window, cx);
            }
            st
        });
        let search_query_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search effects, settings, controls, presets, shortcuts…")
        });
        let _search_input_sub =
            cx.subscribe(&search_query_input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.search_selected_index = 0;
                    cx.notify();
                }
            });
        let effect_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter effects…"));
        let _effect_filter_sub = cx.subscribe(&effect_filter_input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        let numeric_edit_input = cx.new(|cx| InputState::new(window, cx).placeholder("0"));
        let _numeric_edit_sub = cx.subscribe_in(
            &numeric_edit_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } | InputEvent::Blur
                    if this.active_numeric_edit.is_some() =>
                {
                    this.commit_numeric_edit(window, cx);
                }
                _ => {}
            },
        );

        let evt_rx = engine.events().clone();
        let wake_rx = engine.preview_mailbox().wake_receiver();

        // Spawn reactive event-bus pump
        cx.spawn(async move |this, cx| {
            loop {
                let batch = smol::unblock({
                    let rx = evt_rx.clone();
                    move || {
                        let Ok(first) = rx.recv() else {
                            return Vec::new();
                        };
                        let mut items = vec![first];
                        while let Ok(more) = rx.try_recv() {
                            items.push(more);
                        }
                        items
                    }
                })
                .await;

                if batch.is_empty() {
                    break;
                }
                let alive = this
                    .update(cx, |app, cx| {
                        for ev in batch {
                            app.apply_engine_event(ev, cx);
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();

        // Live file watcher for `~/.config/lecam/theme.toml` (Matugen / Noctalia / Pywal sync)
        let (theme_tx, theme_rx) = smol::channel::bounded::<()>(4);
        let theme_path = store.custom_theme_path();
        let theme_watcher = theme_path.parent().and_then(|parent| {
            let mut w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let Ok(ev) = res
                    && matches!(
                        ev.kind,
                        EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
                    )
                    && ev
                        .paths
                        .iter()
                        .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("theme.toml"))
                {
                    let _ = theme_tx.try_send(());
                }
            })
            .ok()?;
            w.watch(parent, RecursiveMode::NonRecursive).ok()?;
            Some(w)
        });
        cx.spawn_in(window, async move |this, cx| {
            while theme_rx.recv().await.is_ok() {
                // Brief debounce so atomic rewrites by Matugen / Noctalia / editors settle cleanly
                smol::Timer::after(Duration::from_millis(120)).await;
                while theme_rx.try_recv().is_ok() {}
                let alive = this
                    .update_in(cx, |app, window, cx| {
                        app.reload_custom_theme(Some(window), false, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();

        // Spawn latest-wins preview wake pump
        cx.spawn(async move |this, cx| {
            loop {
                let ok = smol::unblock({
                    let rx = wake_rx.clone();
                    move || rx.recv().is_ok()
                })
                .await;
                if !ok {
                    break;
                }
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();

        let pic_dir = settings
            .snapshot
            .output_dir
            .clone()
            .unwrap_or_else(ConfigStore::default_pictures_dir);
        let vid_dir = settings
            .record
            .output_dir
            .clone()
            .unwrap_or_else(ConfigStore::default_videos_dir);
        let recent_captures = scan_recent_captures(&pic_dir, &vid_dir, 40);
        let init_vp = window.viewport_size();
        let initial_window_size = (
            f32::from(init_vp.width).clamp(760.0, 3840.0),
            f32::from(init_vp.height).clamp(480.0, 2160.0),
        );
        let window_bounds_sub = cx.observe_window_bounds(window, |this, window, _cx| {
            let vp = window.viewport_size();
            let w = f32::from(vp.width);
            let h = f32::from(vp.height);
            if w >= 700.0 && h >= 440.0 {
                this.window_size = (w, h);
            }
        });

        // Ensure saved recording container & codec are supported natively on the current OS
        // (e.g., migrating legacy MKV configs to MP4 on Windows/macOS so no warning banner fires).
        let mut record_spec = settings.record;
        if !record_spec.container.supported_on_host() {
            record_spec.container = ContainerFormat::default_for_host();
        }
        if !record_spec.codec.supported_on_host() {
            record_spec.codec = VideoCodecPref::Auto;
        }

        let inspector_scroll = ScrollHandle::new();
        let inspector_scroll_anchor = ScrollAnchor::for_handle(inspector_scroll.clone());
        let settings_scroll = ScrollHandle::new();
        let settings_scroll_anchor = ScrollAnchor::for_handle(settings_scroll.clone());

        Ok(Self {
            focus_handle: cx.focus_handle(),
            engine,
            store,
            preview_sink: Rc::new(RefCell::new(sink)),
            viewport_bounds: Rc::new(RefCell::new(None)),
            logo_image,
            devices: Vec::new(),
            active_device: None,
            last_device_id: settings.last_device_id,
            active_format: None,
            formats: Vec::new(),
            controls: Vec::new(),
            presets: Vec::new(),
            active_preset: None,
            profiles: Vec::new(),
            active_profile: settings.active_profile,
            effects_catalog: Vec::new(),
            effects_chain: EffectChainSpec::default(),
            next_effect_instance_id: 100,
            snapshot_spec: settings.snapshot,
            record_spec,
            recording_state: RecordingState::Idle,
            vcam_spec: settings.vcam,
            vcam_state: VcamState::default(),
            audio_sources: Vec::new(),
            network_cameras: settings.network_cameras,
            virtual_sources: settings.virtual_sources,
            phone_link_state: PhoneLinkState::default(),
            adb_installing: false,
            rtmp_ingest_state: RtmpIngestState::default(),
            phone_modal_open: false,
            phone_modal_tab: PhoneModalTab::QrLink,
            stats: PipelineStats::default(),
            active_tab: InspectorTab::Camera,
            panel_open: settings.panel_open,
            panel_side,
            panel_width,
            resizing_panel: false,
            dragging_panel_dock: false,
            panel_dock_target: None,
            ui_font_scale,
            compact_mode: settings.compact_mode,
            show_hud: settings.show_hud,
            show_zebras: settings.show_zebras,
            show_histogram: settings.show_histogram,
            histogram_bins: Vec::new(),
            preset_swatches: HashMap::new(),
            ai_models_status: AiModelsStatus {
                models_dir: ConfigStore::models_dir(),
                ..Default::default()
            },
            auto_frame: settings.auto_frame,
            pending_enable_auto_frame: false,
            composition_guide: settings.composition_guide,
            dark_mode,
            color_scheme,
            custom_theme,
            custom_theme_error,
            _theme_watcher: theme_watcher,
            show_camera_details: false,
            show_vcam_advanced: false,
            show_rec_format: false,
            show_audio_dsp: false,
            show_snap_advanced: false,
            show_fx_hw_image: false,
            show_effect_library: true,
            expanded_effects: HashSet::new(),
            keybindings: settings.keybindings,
            custom_shortcuts: settings.custom_shortcuts,
            custom_shortcut_picker_tab: CustomShortcutPickerTab::Effects,
            settings_modal_open: false,
            settings_modal_tab: SettingsTab::General,
            highlighted_setting: None,
            settings_scroll,
            settings_scroll_anchor,
            pending_settings_scroll: false,
            inspector_scroll,
            inspector_scroll_anchor,
            highlighted_inspector: None,
            pending_inspector_scroll: false,
            capturing_shortcut: None,
            search_modal_open: false,
            search_selected_index: 0,
            active_numeric_edit: None,
            gallery_open: false,
            gallery_index: 0,
            recent_captures,
            thumb_cache: ThumbnailCache::new(ConfigStore::thumbs_cache_dir()),
            dragging_split: false,
            snapshot_countdown: None,
            last_measured_fps: None,
            toast: None,
            toast_seq: 0,
            log_path,
            keep_running_when_vcam_active: settings.keep_running_when_vcam_active,
            close_prompt_open: false,
            force_quit: false,
            window_size: initial_window_size,
            _window_bounds_sub: window_bounds_sub,
            preset_name_input,
            paused_slate_input,
            net_cam_name_input,
            net_cam_url_input,
            search_query_input,
            _search_input_sub,
            effect_filter_input,
            _effect_filter_sub,
            numeric_edit_input,
            _numeric_edit_sub,
            effect_path_inputs: HashMap::new(),
            control_sliders: HashMap::new(),
            effect_sliders: HashMap::new(),
            noise_threshold_slider: None,
            auto_frame_headroom_slider: None,
        })
    }

    pub(crate) fn show_toast(&mut self, msg: String, is_err: bool, cx: &mut Context<Self>) {
        self.show_toast_inner(
            ToastBanner {
                message: msg,
                is_error: is_err,
                media: None,
            },
            if is_err { 6 } else { 4 },
            cx,
        );
    }

    pub(crate) fn show_capture_toast(
        &mut self,
        msg: String,
        path: PathBuf,
        kind: MediaKind,
        cx: &mut Context<Self>,
    ) {
        self.show_toast_inner(
            ToastBanner {
                message: msg,
                is_error: false,
                media: Some((path, kind)),
            },
            5,
            cx,
        );
    }

    fn show_toast_inner(&mut self, banner: ToastBanner, secs: u64, cx: &mut Context<Self>) {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        self.toast = Some(banner);
        cx.spawn(async move |this, cx| {
            smol::Timer::after(Duration::from_secs(secs)).await;
            let _ = this.update(cx, |app, cx| {
                if app.toast_seq == seq {
                    app.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn refresh_recent_captures(&mut self) {
        let pic_dir = self
            .snapshot_spec
            .output_dir
            .clone()
            .unwrap_or_else(ConfigStore::default_pictures_dir);
        let vid_dir = self
            .record_spec
            .output_dir
            .clone()
            .unwrap_or_else(ConfigStore::default_videos_dir);
        self.recent_captures = scan_recent_captures(&pic_dir, &vid_dir, 40);
        if self.gallery_index >= self.recent_captures.len() {
            self.gallery_index = 0;
        }
    }

    pub(crate) fn open_capture_in_gallery(&mut self, path: &PathBuf, cx: &mut Context<Self>) {
        if let Some(pos) = self.recent_captures.iter().position(|c| &c.path == path) {
            self.gallery_index = pos;
        } else {
            self.refresh_recent_captures();
            if let Some(pos) = self.recent_captures.iter().position(|c| &c.path == path) {
                self.gallery_index = pos;
            }
        }
        self.gallery_open = true;
        self.toast = None;
        self.ensure_thumbnails_queued(cx);
        cx.notify();
    }

    pub(crate) fn gallery_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.gallery_open || self.recent_captures.is_empty() {
            return;
        }
        let max_idx = self.recent_captures.len().saturating_sub(1) as isize;
        let next = (self.gallery_index as isize + delta).clamp(0, max_idx) as usize;
        if next != self.gallery_index {
            self.gallery_index = next;
            cx.notify();
        }
    }

    fn apply_engine_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        match ev {
            Event::DevicesChanged(list) => self.devices = list,
            Event::Opened(opened) => {
                let lecam_engine::OpenedEvent {
                    device,
                    active_format,
                    formats,
                    controls,
                    presets,
                    active_preset,
                    effects,
                } = *opened;
                self.last_device_id = Some(device.id.clone());
                self.active_device = Some(device);
                self.active_format = Some(active_format);
                self.formats = formats;
                self.controls = controls;
                self.presets = presets;
                self.active_preset = active_preset;
                let mut effects = effects;
                migrate_legacy_overlay_nodes(&mut effects);
                self.next_effect_instance_id = effects
                    .nodes
                    .iter()
                    .map(|n| n.instance_id)
                    .max()
                    .unwrap_or(100)
                    + 1;
                self.show_effect_library = effects.nodes.is_empty();
                self.effects_chain = effects;
                self.control_sliders.clear();
                self.effect_sliders.clear();
                self.effect_path_inputs.clear();
                self.preset_swatches.clear();
                self.last_measured_fps = None;
                if self.active_tab == InspectorTab::Presets {
                    self.engine.send(Command::GeneratePresetSwatches);
                }
            }
            Event::Closed => {
                self.active_device = None;
                self.active_format = None;
                self.controls.clear();
                self.control_sliders.clear();
                self.preview_sink.borrow_mut().clear_frame();
            }
            Event::FormatChanged(fmt) => {
                self.active_format = Some(fmt);
                self.last_measured_fps = None;
            }
            Event::MeasuredFpsResult {
                measured_fps,
                duration_secs,
                ..
            } => {
                self.last_measured_fps = Some((measured_fps, duration_secs));
                self.show_toast(
                    format!("Measured sensor rate: {measured_fps:.2} fps"),
                    false,
                    cx,
                );
            }
            Event::ControlChanged { id, value, flags } => {
                if let Some(c) = self.controls.iter_mut().find(|c| c.id == id) {
                    c.value = value;
                    c.flags = flags;
                }
            }
            Event::PresetsChanged {
                presets,
                active_preset,
            } => {
                self.presets = presets;
                self.active_preset = active_preset;
                if self.active_tab == InspectorTab::Presets {
                    self.engine.send(Command::GeneratePresetSwatches);
                }
            }
            Event::ProfilesChanged {
                profiles,
                active_profile,
            } => {
                self.profiles = profiles;
                self.active_profile = active_profile;
            }
            Event::EffectsCatalogChanged(cat) => {
                self.effects_catalog = cat;
            }
            Event::EffectsChainChanged(mut chain) => {
                migrate_legacy_overlay_nodes(&mut chain);
                self.effects_chain = chain;
                self.effect_path_inputs.retain(|(id, _), _| {
                    self.effects_chain
                        .nodes
                        .iter()
                        .any(|n| n.instance_id == *id)
                });
            }
            Event::SnapshotCountdown(sec) => {
                self.snapshot_countdown = Some(sec);
            }
            Event::SnapshotSaved(path) => {
                self.snapshot_countdown = None;
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("snapshot")
                    .to_owned();
                if let Some(item) = CapturedMedia::from_path(path.clone(), MediaKind::Photo) {
                    self.recent_captures.retain(|c| c.path != item.path);
                    self.recent_captures.insert(0, item);
                    self.recent_captures.truncate(40);
                    if self.gallery_open {
                        self.ensure_thumbnails_queued(cx);
                    }
                }
                self.show_capture_toast(
                    format!("Saved snapshot: {file_name}"),
                    path,
                    MediaKind::Photo,
                    cx,
                );
            }
            Event::RecordingStateChanged(st) => {
                self.recording_state = st;
            }
            Event::RecordingFinished(path) => {
                self.recording_state = RecordingState::Idle;
                let file_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("recording")
                    .to_owned();
                if let Some(item) = CapturedMedia::from_path(path.clone(), MediaKind::Video) {
                    self.recent_captures.retain(|c| c.path != item.path);
                    self.recent_captures.insert(0, item);
                    self.recent_captures.truncate(40);
                }
                self.show_capture_toast(
                    format!("Saved recording: {file_name}"),
                    path,
                    MediaKind::Video,
                    cx,
                );
            }
            Event::VcamStateChanged(st) => {
                self.vcam_state = st;
            }
            Event::VcamSpecSynced(spec) => {
                self.vcam_spec = spec;
            }
            Event::AudioSourcesChanged(sources) => {
                self.audio_sources = sources;
            }
            Event::NetworkCamerasChanged(cams) => {
                self.network_cameras = cams;
            }
            Event::VirtualSourcesChanged(sources) => {
                self.virtual_sources = sources;
            }
            Event::PhoneLinkStateChanged(st) => {
                if st.adb_available || st.last_error.is_some() {
                    self.adb_installing = false;
                }
                self.phone_link_state = st;
            }
            Event::RtmpIngestStateChanged(st) => {
                self.rtmp_ingest_state = st;
            }
            Event::HistogramUpdated(bins) => {
                self.histogram_bins = bins;
            }
            Event::PresetSwatchesReady(items) => {
                for (id, png_bytes) in items {
                    self.preset_swatches
                        .insert(id, Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes)));
                }
            }
            Event::AiModelsStatusChanged(st) => {
                let ultra_ready = st.ultraface == ModelDownloadState::Ready;
                self.ai_models_status = st;
                if self.pending_enable_auto_frame && ultra_ready {
                    self.pending_enable_auto_frame = false;
                    self.auto_frame.enabled = true;
                    self.engine.send(Command::SetAutoFrame(self.auto_frame));
                } else if matches!(
                    self.ai_models_status.ultraface,
                    ModelDownloadState::Error(_)
                ) {
                    self.pending_enable_auto_frame = false;
                }
            }
            Event::AutoFrameConfigSynced(cfg) => {
                self.auto_frame = cfg;
            }
            Event::Stats(st) => {
                self.stats = st;
            }
            Event::InfoMessage(msg) => {
                self.show_toast(msg, false, cx);
            }
            Event::Error(err) => {
                self.snapshot_countdown = None;
                self.adb_installing = false;
                self.show_toast(err, true, cx);
            }
        }
    }

    pub(crate) fn push_effects_chain(&self, cx: &mut Context<Self>) {
        self.engine
            .send(Command::SetEffects(self.effects_chain.clone()));
        cx.notify();
    }

    pub(crate) fn push_record_spec(&self, cx: &mut Context<Self>) {
        self.engine
            .send(Command::UpdateRecordSpec(self.record_spec.clone()));
        self.sync_mic_monitor();
        cx.notify();
    }

    /// Opens the inspector sidebar to `tab`, highlights `target`, and schedules an exact
    /// scroll-to-anchor on the freshly laid-out element.
    pub(crate) fn jump_inspector(
        &mut self,
        tab: InspectorTab,
        target: InspectorHighlight,
        cx: &mut Context<Self>,
    ) {
        self.panel_open = true;
        self.compact_mode = false;
        self.active_tab = tab;
        self.highlighted_inspector = Some(target);
        self.pending_inspector_scroll = true;
        self.sync_mic_monitor();
        cx.notify();
    }

    pub(crate) fn sync_mic_monitor(&self) {
        let should_monitor = self.active_tab == InspectorTab::Output
            && self.panel_open
            && !self.compact_mode
            && self.record_spec.include_audio;
        self.engine
            .send(Command::SetMicMonitorActive(should_monitor));
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_control_slider(
        &mut self,
        id: u32,
        min: i64,
        max: i64,
        step: i64,
        value: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SliderState> {
        let min_f = min as f32;
        let max_f = (max.max(min + 1)) as f32;
        let step_f = (step.max(1)) as f32;
        let val_f = (value as f32).clamp(min_f, max_f);

        if let Some((entity, _)) = self.control_sliders.get(&id) {
            let cur = entity.read(cx).value().start();
            if (cur - val_f).abs() > 0.45 {
                entity.update(cx, |s, cx| s.set_value(val_f, window, cx));
            }
            return entity.clone();
        }

        let entity = cx.new(|_| {
            SliderState::new()
                .min(min_f)
                .max(max_f)
                .step(step_f)
                .default_value(val_f)
        });
        let sub = cx.subscribe(&entity, move |this, _, event: &SliderEvent, _| {
            let SliderEvent::Change(sv) = event else {
                return;
            };
            let v = sv.start().round() as i64;
            this.engine.send(Command::SetControl { id, value: v });
        });
        self.control_sliders.insert(id, (entity.clone(), sub));
        entity
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_effect_param_slider(
        &mut self,
        instance_id: u64,
        key: &str,
        min: f32,
        max: f32,
        step: f32,
        value: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SliderState> {
        let map_key = (instance_id, key.to_owned());
        let clamped = value.clamp(min, max);
        if let Some((entity, _)) = self.effect_sliders.get(&map_key) {
            let cur = entity.read(cx).value().start();
            if (cur - clamped).abs() > (step * 0.5).max(0.0005) {
                entity.update(cx, |s, cx| s.set_value(clamped, window, cx));
            }
            return entity.clone();
        }

        let entity = cx.new(|_| {
            SliderState::new()
                .min(min)
                .max(max)
                .step(step.max(0.001))
                .default_value(clamped)
        });
        let key_owned = key.to_owned();
        let sub = cx.subscribe(&entity, move |this, _, event: &SliderEvent, cx| {
            let SliderEvent::Change(sv) = event else {
                return;
            };
            if let Some(node) = this
                .effects_chain
                .nodes
                .iter_mut()
                .find(|n| n.instance_id == instance_id)
            {
                node.params
                    .insert(key_owned.clone(), ParamValue::Float(sv.start()));
                this.push_effects_chain(cx);
            }
        });
        self.effect_sliders.insert(map_key, (entity.clone(), sub));
        entity
    }

    pub(crate) fn ensure_noise_threshold_slider(
        &mut self,
        threshold_db: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SliderState> {
        let val_f = (threshold_db as f32).clamp(-60.0, -10.0);
        if let Some((entity, _)) = &self.noise_threshold_slider {
            if (entity.read(cx).value().start() - val_f).abs() > 0.45 {
                entity.update(cx, |s, cx| s.set_value(val_f, window, cx));
            }
            return entity.clone();
        }
        let entity = cx.new(|_| {
            SliderState::new()
                .min(-60.0)
                .max(-10.0)
                .step(1.0)
                .default_value(val_f)
        });
        let sub = cx.subscribe(&entity, |this, _, event: &SliderEvent, cx| {
            let SliderEvent::Change(sv) = event else {
                return;
            };
            let db = sv.start().round() as i32;
            if this.record_spec.noise_threshold_db != db {
                this.record_spec.noise_threshold_db = db;
                this.push_record_spec(cx);
            }
        });
        self.noise_threshold_slider = Some((entity.clone(), sub));
        entity
    }

    pub(crate) fn ensure_auto_frame_headroom_slider(
        &mut self,
        headroom: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SliderState> {
        let clamped = headroom.clamp(0.0, 0.35);
        if let Some((entity, _)) = &self.auto_frame_headroom_slider {
            if (entity.read(cx).value().start() - clamped).abs() > 0.005 {
                entity.update(cx, |s, cx| s.set_value(clamped, window, cx));
            }
            return entity.clone();
        }
        let entity = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(0.35)
                .step(0.02)
                .default_value(clamped)
        });
        let sub = cx.subscribe(&entity, |this, _, event: &SliderEvent, cx| {
            let SliderEvent::Change(sv) = event else {
                return;
            };
            let v = sv.start().clamp(0.0, 0.35);
            if (this.auto_frame.headroom - v).abs() > 0.001 {
                this.auto_frame.headroom = v;
                this.engine.send(Command::SetAutoFrame(this.auto_frame));
                cx.notify();
            }
        });
        self.auto_frame_headroom_slider = Some((entity.clone(), sub));
        entity
    }

    pub(crate) fn request_enable_auto_frame(&mut self, enable: bool, cx: &mut Context<Self>) {
        if !enable {
            self.pending_enable_auto_frame = false;
            self.auto_frame.enabled = false;
            self.engine.send(Command::SetAutoFrame(self.auto_frame));
            cx.notify();
            return;
        }
        if self.ai_models_status.ultraface == ModelDownloadState::Ready {
            self.auto_frame.enabled = true;
            self.engine.send(Command::SetAutoFrame(self.auto_frame));
        } else {
            self.pending_enable_auto_frame = true;
            self.engine
                .send(Command::DownloadAiModel(AiModelKind::UltraFace320));
            self.show_toast(
                "Downloading UltraFace Face Tracker (1.3 MB, SHA-256 verified)…".to_owned(),
                false,
                cx,
            );
        }
        cx.notify();
    }

    pub(crate) fn ensure_effect_path_input(
        &mut self,
        instance_id: u64,
        key: &str,
        current_path: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let map_key = (instance_id, key.to_owned());
        if let Some(entity) = self.effect_path_inputs.get(&map_key) {
            return entity.clone();
        }
        let init_val = current_path.to_owned();
        let ph = placeholder.to_owned();
        let entity = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder(ph);
            if !init_val.is_empty() {
                st.set_value(init_val, window, cx);
            }
            st
        });
        self.effect_path_inputs.insert(map_key, entity.clone());
        entity
    }

    pub(crate) fn is_text_input_focused(&self, window: &Window, cx: &App) -> bool {
        if self
            .preset_name_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            || self
                .paused_slate_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .net_cam_name_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .net_cam_url_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .search_query_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .effect_filter_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .numeric_edit_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            return true;
        }
        self.effect_path_inputs
            .values()
            .any(|inp| inp.read(cx).focus_handle(cx).is_focused(window))
    }

    pub(crate) fn begin_numeric_edit(
        &mut self,
        target: NumericEditTarget,
        initial_text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_numeric_edit = Some(target);
        self.numeric_edit_input.update(cx, |st, cx| {
            st.set_value(initial_text, window, cx);
            st.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn cancel_numeric_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_numeric_edit = None;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn commit_numeric_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.active_numeric_edit.take() else {
            return;
        };
        let raw = self.numeric_edit_input.read(cx).value().trim().to_owned();
        // Allow optional units like "dB", "×", "x", "px", "%"
        let cleaned = raw
            .trim_end_matches("dB")
            .trim_end_matches("db")
            .trim_end_matches("px")
            .trim_end_matches('×')
            .trim_end_matches('x')
            .trim_end_matches('%')
            .trim();

        match target {
            NumericEditTarget::Control(id) => {
                if let Ok(parsed) = cleaned.parse::<f64>()
                    && let Some(ctrl) = self.controls.iter().find(|c| c.id == id)
                    && let ControlKind::Integer { min, max, step } = ctrl.kind
                {
                    let step = step.max(1);
                    let raw_v = (parsed.round() as i64).clamp(min, max);
                    let snapped = min + ((raw_v - min) / step) * step;
                    let final_v = snapped.clamp(min, max);
                    self.engine.send(Command::SetControl { id, value: final_v });
                }
            }
            NumericEditTarget::EffectParam(inst_id, key) => {
                if let Ok(parsed) = cleaned.parse::<f32>()
                    && parsed.is_finite()
                {
                    let bounds = self
                        .effects_chain
                        .nodes
                        .iter()
                        .find(|n| n.instance_id == inst_id)
                        .and_then(|n| {
                            self.effects_catalog
                                .iter()
                                .find(|m| m.id == n.effect_id)
                                .and_then(|m| m.params.iter().find(|p| p.key == key))
                        })
                        .and_then(|p| match p.kind {
                            ParamKind::Float { min, max, .. } => Some((min, max)),
                            _ => None,
                        });
                    if let Some((min, max)) = bounds
                        && let Some(node) = self
                            .effects_chain
                            .nodes
                            .iter_mut()
                            .find(|n| n.instance_id == inst_id)
                    {
                        node.params
                            .insert(key, ParamValue::Float(parsed.clamp(min, max)));
                        self.push_effects_chain(cx);
                    }
                }
            }
            NumericEditTarget::NoiseThreshold => {
                if let Ok(parsed) = cleaned.parse::<f32>()
                    && parsed.is_finite()
                {
                    let db = (parsed.round() as i32).clamp(-60, -10);
                    if self.record_spec.noise_threshold_db != db {
                        self.record_spec.noise_threshold_db = db;
                        self.push_record_spec(cx);
                    }
                }
            }
            NumericEditTarget::AutoFrameHeadroom => {
                if let Ok(parsed) = cleaned.parse::<f32>()
                    && parsed.is_finite()
                {
                    let v = parsed.clamp(0.0, 0.35);
                    self.auto_frame.headroom = v;
                    self.engine.send(Command::SetAutoFrame(self.auto_frame));
                }
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn browse_privacy_slate_image(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Privacy Slate Image".into()),
        });
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        let path_str = path.display().to_string();
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("image")
                            .to_owned();
                        app.vcam_spec.paused_image_path = Some(path);
                        app.paused_slate_input.update(cx, |st, cx| {
                            st.set_value(path_str, window, cx);
                        });
                        app.engine
                            .send(Command::SetVirtualCam(app.vcam_spec.clone()));
                        app.show_toast(format!("Privacy slate image set: {name}"), false, cx);
                    });
                }
            }
            Ok(Err(err)) => {
                let _ = this.update_in(cx, |app, _, cx| {
                    app.show_toast(format!("Could not open file picker: {err}"), true, cx);
                });
            }
            _ => {}
        })
        .detach();
    }

    pub(crate) fn browse_effect_path(
        &mut self,
        instance_id: u64,
        key: String,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |app, window, cx| {
                        let path_str = path.display().to_string();
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("file")
                            .to_owned();
                        if key != "cube_path" {
                            let probe = image::ImageReader::open(&path)
                                .and_then(|r| r.with_guessed_format())
                                .map_err(|e| e.to_string())
                                .and_then(|mut r| {
                                    r.no_limits();
                                    r.into_dimensions().map_err(|e| e.to_string())
                                });
                            if let Err(err) = probe {
                                app.show_toast(
                                    format!("Unsupported or unreadable image '{name}': {err}"),
                                    true,
                                    cx,
                                );
                                return;
                            }
                        }
                        if let Some(inp) = app.effect_path_inputs.get(&(instance_id, key.clone())) {
                            inp.update(cx, |st, cx| {
                                st.set_value(path_str.clone(), window, cx);
                            });
                        }
                        if let Some(node) = app
                            .effects_chain
                            .nodes
                            .iter_mut()
                            .find(|n| n.instance_id == instance_id)
                        {
                            node.params.insert(key, ParamValue::Path(path_str));
                            app.push_effects_chain(cx);
                            app.show_toast(format!("Loaded: {name}"), false, cx);
                        }
                    });
                }
            }
            Ok(Err(err)) => {
                let _ = this.update_in(cx, |app, _, cx| {
                    app.show_toast(format!("Could not open file picker: {err}"), true, cx);
                });
            }
            _ => {}
        })
        .detach();
    }

    pub(crate) fn browse_virtual_image_source(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Image for Virtual Camera Source".into()),
        });
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |app, _, cx| {
                        let name = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("Image Source")
                            .to_owned();
                        app.engine.send(Command::AddVirtualSource {
                            name,
                            kind: VirtualSourceKind::ImageFile { path },
                        });
                        app.phone_modal_open = false;
                        cx.notify();
                    });
                }
            }
            Ok(Err(err)) => {
                let _ = this.update_in(cx, |app, _, cx| {
                    app.show_toast(format!("Could not open file picker: {err}"), true, cx);
                });
            }
            _ => {}
        })
        .detach();
    }

    pub(crate) fn browse_virtual_video_source(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Video File for Looping Virtual Source".into()),
        });
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |app, _, cx| {
                        let name = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("Video Source")
                            .to_owned();
                        app.engine.send(Command::AddVirtualSource {
                            name,
                            kind: VirtualSourceKind::VideoFile {
                                path,
                                loop_playback: true,
                            },
                        });
                        app.phone_modal_open = false;
                        cx.notify();
                    });
                }
            }
            Ok(Err(err)) => {
                let _ = this.update_in(cx, |app, _, cx| {
                    app.show_toast(format!("Could not open file picker: {err}"), true, cx);
                });
            }
            _ => {}
        })
        .detach();
    }

    fn trigger_snapshot(&self) {
        self.engine
            .send(Command::TakeSnapshot(self.snapshot_spec.clone()));
    }

    fn toggle_recording(&self) {
        self.toggle_recording_public();
    }

    pub(crate) fn toggle_recording_public(&self) {
        if matches!(self.recording_state, RecordingState::Active { .. }) {
            self.engine.send(Command::StopRecording);
        } else {
            self.engine
                .send(Command::StartRecording(self.record_spec.clone()));
        }
    }

    pub(crate) fn toggle_camera_connection(&mut self, cx: &mut Context<Self>) {
        if self.active_device.is_some() {
            self.engine.send(Command::CloseDevice);
            self.show_toast(
                "Camera released — OBS or your browser can now open it directly.".to_owned(),
                false,
                cx,
            );
        } else if let Some(target_id) = self.last_device_id.clone().or_else(|| {
            self.devices
                .iter()
                .find(|d| !d.is_loopback)
                .or_else(|| self.devices.first())
                .map(|d| d.id.clone())
        }) {
            self.engine.send(Command::OpenDevice(target_id));
        }
        cx.notify();
    }

    fn toggle_quick_vcam(&mut self, cx: &mut Context<Self>) {
        self.toggle_quick_vcam_public(cx);
    }

    pub(crate) fn toggle_quick_vcam_public(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        {
            let any_on = self.vcam_spec.enable_pipewire || self.vcam_spec.enable_v4l2loopback;
            if any_on {
                self.vcam_spec.enable_pipewire = false;
                self.vcam_spec.enable_v4l2loopback = false;
            } else {
                self.vcam_spec.enable_pipewire = true;
                if !self.vcam_state.available_loopbacks.is_empty() {
                    self.vcam_spec.enable_v4l2loopback = true;
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.vcam_spec.enable_native_vcam = !self.vcam_spec.enable_native_vcam;
        }
        self.engine
            .send(Command::SetVirtualCam(self.vcam_spec.clone()));
        cx.notify();
    }

    pub(crate) fn persist_ui_prefs(&self) {
        if let Ok(mut s) = self.store.load_settings() {
            s.theme = if self.dark_mode {
                ThemePreference::Dark
            } else {
                ThemePreference::Light
            };
            s.color_scheme = self.color_scheme;
            s.compact_mode = self.compact_mode;
            s.show_hud = self.show_hud;
            s.show_zebras = self.show_zebras;
            s.show_histogram = self.show_histogram;
            s.composition_guide = self.composition_guide;
            s.panel_open = self.panel_open;
            s.panel_side = self.panel_side;
            s.panel_width = self.panel_width.clamp(320.0, 640.0);
            s.ui_font_scale = self.ui_font_scale.clamp(0.85, 1.45);
            s.keep_running_when_vcam_active = self.keep_running_when_vcam_active;
            s.snapshot = self.snapshot_spec.clone();
            s.keybindings = self.keybindings.clone();
            s.custom_shortcuts = self.custom_shortcuts.clone();
            s.window_width = Some(self.window_size.0.clamp(760.0, 3840.0));
            s.window_height = Some(self.window_size.1.clamp(480.0, 2160.0));
            let _ = self.store.save_settings(&s);
        }
    }

    pub(crate) fn apply_active_theme(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        apply_studio_theme(
            self.dark_mode,
            self.color_scheme,
            self.custom_theme.as_ref(),
            window,
            cx,
        );
        self.logo_image = build_themed_logo_image(
            LECAM_MARK_PNG,
            self.color_scheme,
            self.dark_mode,
            self.custom_theme.as_ref(),
        );
    }

    pub(crate) fn reload_custom_theme(
        &mut self,
        window: Option<&mut Window>,
        notify_toast: bool,
        cx: &mut Context<Self>,
    ) {
        match self.store.load_custom_theme() {
            Ok(Some(file)) => {
                let name = file
                    .name
                    .clone()
                    .unwrap_or_else(|| "Custom theme.toml".to_owned());
                self.custom_theme = Some(file);
                self.custom_theme_error = None;
                if self.color_scheme == ColorSchemeId::Custom {
                    self.apply_active_theme(window, cx);
                }
                if notify_toast {
                    self.show_toast(format!("Loaded custom theme: {name}"), false, cx);
                }
            }
            Ok(None) => {
                self.custom_theme = None;
                self.custom_theme_error = None;
                if self.color_scheme == ColorSchemeId::Custom {
                    self.apply_active_theme(window, cx);
                }
                if notify_toast {
                    self.show_toast(
                        "No theme.toml found yet — click Open/Create to generate one.".to_owned(),
                        false,
                        cx,
                    );
                }
            }
            Err(err) => {
                let msg = err.to_string();
                self.custom_theme_error = Some(msg.clone());
                if notify_toast {
                    self.show_toast(format!("theme.toml error: {msg}"), true, cx);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn set_color_scheme(
        &mut self,
        scheme: ColorSchemeId,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.color_scheme = scheme;
        if scheme == ColorSchemeId::Custom && self.custom_theme.is_none() {
            let _ = self.store.ensure_custom_theme_file();
            match self.store.load_custom_theme() {
                Ok(opt) => {
                    self.custom_theme = opt;
                    self.custom_theme_error = None;
                }
                Err(err) => {
                    self.custom_theme_error = Some(err.to_string());
                }
            }
        }
        self.apply_active_theme(window, cx);
        self.persist_ui_prefs();
        cx.notify();
    }

    pub(crate) fn toggle_dark_light_theme(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.dark_mode = !self.dark_mode;
        self.apply_active_theme(window, cx);
        self.persist_ui_prefs();
        let mode_lbl = if self.dark_mode { "Dark" } else { "Light" };
        self.show_toast(
            format!("{} ({mode_lbl})", self.color_scheme.label()),
            false,
            cx,
        );
        cx.notify();
    }

    pub(crate) fn cycle_color_scheme(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let next = self.color_scheme.next();
        self.set_color_scheme(next, window, cx);
        let name = if next == ColorSchemeId::Custom {
            self.custom_theme
                .as_ref()
                .and_then(|t| t.name.clone())
                .unwrap_or_else(|| "Custom (theme.toml)".to_owned())
        } else {
            next.label().to_owned()
        };
        self.show_toast(format!("Color scheme: {name}"), false, cx);
    }

    pub(crate) fn cycle_snapshot_timer(&mut self, cx: &mut Context<Self>) {
        let next = match self.snapshot_spec.delay_secs {
            0 => 3,
            3 => 5,
            5 => 10,
            _ => 0,
        };
        self.snapshot_spec.delay_secs = next;
        self.persist_ui_prefs();
        self.show_toast(
            if next == 0 {
                "Self-timer: Off".to_owned()
            } else {
                format!("Self-timer: {next}s")
            },
            false,
            cx,
        );
        cx.notify();
    }

    pub(crate) fn cycle_snapshot_burst(&mut self, cx: &mut Context<Self>) {
        let next = match self.snapshot_spec.burst_count {
            1 => 3,
            3 => 5,
            5 => 10,
            _ => 1,
        };
        self.snapshot_spec.burst_count = next;
        self.persist_ui_prefs();
        self.show_toast(format!("Burst capture: {next}×"), false, cx);
        cx.notify();
    }

    pub(crate) fn cycle_framing_guide(&mut self, cx: &mut Context<Self>) {
        let (next, label) = match self.composition_guide {
            CompositionGuide::Off => (CompositionGuide::RuleOfThirds, "Rule of Thirds (3×3)"),
            CompositionGuide::RuleOfThirds => (CompositionGuide::Crosshair, "Center Crosshair"),
            CompositionGuide::Crosshair => {
                (CompositionGuide::Portrait9x16, "Vertical 9:16 Safe Zone")
            }
            CompositionGuide::Portrait9x16 => (CompositionGuide::Off, "Off"),
        };
        self.composition_guide = next;
        self.persist_ui_prefs();
        self.show_toast(format!("Framing guide: {label}"), false, cx);
        cx.notify();
    }

    pub(crate) fn toggle_record_pause(&mut self, cx: &mut Context<Self>) {
        match self.recording_state {
            RecordingState::Active { paused, .. } => {
                self.engine.send(Command::PauseRecording(!paused));
                self.show_toast(
                    if paused {
                        "Recording resumed".to_owned()
                    } else {
                        "Recording paused".to_owned()
                    },
                    false,
                    cx,
                );
            }
            _ => {
                self.show_toast("No active recording to pause".to_owned(), true, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn cycle_camera_source(&mut self, cx: &mut Context<Self>) {
        let selectable: Vec<DeviceInfo> = self
            .devices
            .iter()
            .filter(|d| !d.is_loopback)
            .cloned()
            .collect();
        if selectable.is_empty() {
            self.show_toast("No camera sources available".to_owned(), true, cx);
            return;
        }
        let next_idx = self
            .active_device
            .as_ref()
            .and_then(|cur| selectable.iter().position(|d| d.id == cur.id))
            .map_or(0, |i| (i + 1) % selectable.len());
        let dev = &selectable[next_idx];
        let name = clean_device_display_name(&dev.name);
        self.engine.send(Command::OpenDevice(dev.id.clone()));
        self.show_toast(format!("Switched source: {name}"), false, cx);
        cx.notify();
    }

    /// Returns true whenever a modal overlay, gallery lightbox, or shortcut recorder is open
    /// so live camera shortcuts (`space`, `r`, `v`, `m`, custom shortcuts, etc.) never fire
    /// when the user isn't looking at the live camera screen.
    pub(crate) fn is_overlay_or_gallery_open(&self) -> bool {
        self.settings_modal_open
            || self.phone_modal_open
            || self.search_modal_open
            || self.close_prompt_open
            || self.gallery_open
            || self.capturing_shortcut.is_some()
    }

    /// Toggles an effect by ID: flips `enabled` if already in the chain, or appends & enables it.
    pub(crate) fn toggle_effect_by_id(&mut self, effect_id: &str, cx: &mut Context<Self>) {
        if let Some(existing) = self
            .effects_chain
            .nodes
            .iter_mut()
            .find(|n| n.effect_id == effect_id)
        {
            existing.enabled = !existing.enabled;
            let now_on = existing.enabled;
            let name = self
                .effects_catalog
                .iter()
                .find(|m| m.id == effect_id)
                .map_or_else(|| effect_id.to_owned(), |m| m.name.clone());
            self.push_effects_chain(cx);
            self.show_toast(
                format!("{name} {}", if now_on { "enabled" } else { "disabled" }),
                false,
                cx,
            );
            return;
        }
        if let Some(meta) = self
            .effects_catalog
            .iter()
            .find(|m| m.id == effect_id)
            .cloned()
        {
            let id = self.next_effect_instance_id;
            self.next_effect_instance_id += 1;
            let name = meta.name.clone();
            self.effects_chain
                .nodes
                .push(EffectNodeSpec::new(id, &meta));
            self.expanded_effects.insert(id);
            self.show_effect_library = false;
            self.push_effects_chain(cx);
            self.show_toast(format!("{name} enabled"), false, cx);
        }
    }

    /// Executes a user-defined custom shortcut if one matches the keystroke on the live camera view.
    fn handle_custom_shortcut_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_overlay_or_gallery_open() || self.is_text_input_focused(window, cx) {
            return false;
        }
        let Some(binding) = keystroke_to_binding_string(&ev.keystroke) else {
            return false;
        };
        let Some(target) = self
            .custom_shortcuts
            .iter()
            .find(|cs| !cs.key.trim().is_empty() && cs.key.eq_ignore_ascii_case(&binding))
            .map(|cs| cs.target.clone())
        else {
            return false;
        };

        match target {
            CustomShortcutTarget::ToggleEffect { effect_id } => {
                self.toggle_effect_by_id(&effect_id, cx);
            }
            CustomShortcutTarget::ApplyPreset { preset_id } => {
                let name = self
                    .presets
                    .iter()
                    .find(|p| p.id == preset_id)
                    .map_or_else(|| preset_id.clone(), |p| p.name.clone());
                self.engine.send(Command::ApplyPreset { preset_id });
                self.show_toast(format!("Applied preset: {name}"), false, cx);
            }
            CustomShortcutTarget::ToggleAutoFrame => {
                let next = !self.auto_frame.enabled;
                self.request_enable_auto_frame(next, cx);
            }
            CustomShortcutTarget::ToggleVcamPause => {
                let any_vcam = self.vcam_spec.enable_pipewire
                    || self.vcam_spec.enable_v4l2loopback
                    || self.vcam_spec.enable_native_vcam;
                if !any_vcam {
                    self.show_toast(
                        "Start Virtual Camera first to pause feed".to_owned(),
                        true,
                        cx,
                    );
                } else {
                    self.vcam_spec.paused = !self.vcam_spec.paused;
                    let paused = self.vcam_spec.paused;
                    self.engine
                        .send(Command::SetVirtualCam(self.vcam_spec.clone()));
                    self.show_toast(
                        if paused {
                            "Virtual Camera paused (privacy slate)".to_owned()
                        } else {
                            "Virtual Camera resumed".to_owned()
                        },
                        false,
                        cx,
                    );
                }
            }
            CustomShortcutTarget::AutoWhiteBalance => {
                self.engine.send(Command::AutoWhiteBalance);
            }
            CustomShortcutTarget::ToggleMicDenoise => {
                self.record_spec.noise_filter_enabled = !self.record_spec.noise_filter_enabled;
                let on = self.record_spec.noise_filter_enabled;
                self.push_record_spec(cx);
                self.show_toast(
                    format!("Mic noise filter {}", if on { "on" } else { "off" }),
                    false,
                    cx,
                );
            }
            CustomShortcutTarget::ToggleZebras => {
                self.show_zebras = !self.show_zebras;
                self.engine.send(Command::SetZebraEnabled(self.show_zebras));
                self.persist_ui_prefs();
                self.show_toast(
                    format!(
                        "Overexposure zebras {}",
                        if self.show_zebras { "on" } else { "off" }
                    ),
                    false,
                    cx,
                );
            }
            CustomShortcutTarget::ToggleHistogram => {
                self.show_histogram = !self.show_histogram;
                self.engine
                    .send(Command::SetHistogramEnabled(self.show_histogram));
                self.persist_ui_prefs();
                self.show_toast(
                    format!(
                        "Luminance histogram {}",
                        if self.show_histogram { "on" } else { "off" }
                    ),
                    false,
                    cx,
                );
            }
            CustomShortcutTarget::ToggleTheme => {
                self.toggle_dark_light_theme(Some(window), cx);
            }
            CustomShortcutTarget::CycleColorScheme => {
                self.cycle_color_scheme(Some(window), cx);
            }
            CustomShortcutTarget::OpenColorSchemes => {
                self.open_settings_section(SettingsTab::General, SettingsSection::ColorSchemes, cx);
            }
            CustomShortcutTarget::ToggleRecordPause => {
                self.toggle_record_pause(cx);
            }
            CustomShortcutTarget::CycleTimer => {
                self.cycle_snapshot_timer(cx);
            }
            CustomShortcutTarget::CycleBurst => {
                self.cycle_snapshot_burst(cx);
            }
            CustomShortcutTarget::CycleFramingGuide => {
                self.cycle_framing_guide(cx);
            }
            CustomShortcutTarget::CycleCamera => {
                self.cycle_camera_source(cx);
            }
            CustomShortcutTarget::ToggleCameraConnection => {
                self.toggle_camera_connection(cx);
            }
            CustomShortcutTarget::ToggleSidebar => {
                self.panel_open = !self.panel_open;
                self.persist_ui_prefs();
                self.sync_mic_monitor();
            }
            CustomShortcutTarget::ToggleSidebarSide => {
                self.panel_side = match self.panel_side {
                    PanelSide::Right => PanelSide::Left,
                    PanelSide::Left => PanelSide::Right,
                };
                self.panel_open = true;
                self.persist_ui_prefs();
            }
            CustomShortcutTarget::OpenPhoneModal => {
                self.open_phone_modal(PhoneModalTab::QrLink, cx);
            }
            CustomShortcutTarget::OpenScreenCast => {
                self.engine.send(Command::OpenScreenCast);
            }
        }
        cx.notify();
        true
    }

    pub(crate) fn handle_window_close_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let vp = window.viewport_size();
        let w = f32::from(vp.width);
        let h = f32::from(vp.height);
        if w >= 700.0 && h >= 440.0 {
            self.window_size = (w, h);
        }
        self.persist_ui_prefs();

        if self.force_quit {
            return true;
        }

        let recording_active = matches!(self.recording_state, RecordingState::Active { .. });
        let vcam_active = self.vcam_state.any_active();

        if recording_active {
            self.close_prompt_open = true;
            cx.notify();
            return false;
        }

        if vcam_active && self.keep_running_when_vcam_active {
            window.minimize_window();
            self.show_toast(
                "Virtual camera kept live in background — press Ctrl+Q to quit".to_owned(),
                false,
                cx,
            );
            return false;
        }

        true
    }

    fn render_close_guard_overlay(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let card_bg = cx.theme().popover;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let vcam_active = self.vcam_state.any_active();
        let title = if vcam_active {
            "Recording & virtual camera are active"
        } else {
            "Recording is still in progress"
        };
        let subtitle = if vcam_active {
            "Closing now will finalize your video file and stop the virtual camera feed."
        } else {
            "Closing now will finalize and save your current video recording before exiting."
        };

        div()
            .id("close-guard-overlay")
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.72))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .w(px(420.0))
                    .p_5()
                    .rounded_xl()
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .text_color(fg)
                    .shadow_lg()
                    .v_flex()
                    .gap_3()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .font_semibold()
                            .child(Icon::new(IconName::TriangleAlert).small())
                            .child(title),
                    )
                    .child(div().text_xs().text_color(muted).child(subtitle))
                    .child(
                        div()
                            .pt_1()
                            .h_flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("close-guard-cancel")
                                    .small()
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_prompt_open = false;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("close-guard-minimize")
                                    .small()
                                    .outline()
                                    .label("Keep in background")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_prompt_open = false;
                                        window.minimize_window();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("close-guard-quit")
                                    .small()
                                    .danger()
                                    .label("Stop & quit")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_prompt_open = false;
                                        this.force_quit = true;
                                        this.persist_ui_prefs();
                                        this.engine.send(Command::StopRecording);
                                        cx.quit();
                                    })),
                            ),
                    ),
            )
    }

    /// Computes the exact rendered video rectangle in window coordinates (matching `aspect_fit_bounds`).
    fn current_video_rect(&self) -> Option<(Bounds<Pixels>, Bounds<Pixels>)> {
        let vp = (*self.viewport_bounds.borrow())?;
        let dims = self
            .preview_sink
            .borrow()
            .dimensions()
            .or_else(|| self.active_format.map(|f| (f.width, f.height)))?;
        let video = aspect_fit_bounds(vp, dims.0, dims.1);
        Some((vp, video))
    }

    fn update_split_from_window_x(&mut self, mouse_x: Pixels, cx: &mut Context<Self>) {
        if let Some((_, video)) = self.current_video_rect() {
            let vw = f32::from(video.size.width).max(1.0);
            let frac = ((f32::from(mouse_x) - f32::from(video.origin.x)) / vw).clamp(0.05, 0.95);
            if (self.effects_chain.split_pos - frac).abs() > 0.0015 {
                self.effects_chain.split_pos = frac;
                self.push_effects_chain(cx);
            }
        }
    }

    fn render_top_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().title_bar;
        let border = cx.theme().title_bar_border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;

        let active_dev_id = self.active_device.as_ref().map(|d| d.id.clone());
        let cam_connected = self.active_device.is_some();
        let vcam_any = self.vcam_state.any_active();

        let rec_badge = match &self.recording_state {
            RecordingState::Active {
                elapsed_ms, paused, ..
            } => {
                let secs = elapsed_ms / 1000;
                Some((format!("{:02}:{:02}", secs / 60, secs % 60), *paused))
            }
            _ => None,
        };

        // Include transient active sources (such as Screen / Window Share) in the top bar
        // so the user can see them active and click to toggle them off directly.
        let mut top_bar_devices = self.devices.clone();
        if let Some(active) = &self.active_device
            && !top_bar_devices.iter().any(|d| d.id == active.id)
        {
            top_bar_devices.push(active.clone());
        }

        let camera_pills: Vec<AnyElement> = top_bar_devices
            .iter()
            .enumerate()
            .map(|(i, dev)| {
                let is_active = active_dev_id.as_ref() == Some(&dev.id);
                let id_clone = dev.id.clone();
                let full_name = clean_device_display_name(&dev.name);
                let label = truncate_pill_label(&full_name, 24);
                let tooltip = if is_active {
                    if dev.backend == BackendKind::VirtualSource {
                        format!("{full_name} ({}) — click to stop", dev.path)
                    } else {
                        format!(
                            "{full_name} ({}) — click to release for OBS/browser",
                            dev.path
                        )
                    }
                } else {
                    format!("Switch to {full_name} ({})", dev.path)
                };
                let b = Button::new(("hdr-dev", i))
                    .small()
                    .icon(if dev.backend == BackendKind::PhoneLink {
                        IconName::Smartphone
                    } else if dev.backend == BackendKind::Network {
                        IconName::Globe
                    } else if dev.backend == BackendKind::VirtualSource {
                        if dev.driver.contains("image") {
                            IconName::Image
                        } else if dev.driver.contains("video") {
                            IconName::Film
                        } else {
                            IconName::Monitor
                        }
                    } else if dev.is_loopback {
                        IconName::Radio
                    } else {
                        IconName::Camera
                    })
                    .selected(is_active)
                    .label(label)
                    .tooltip(tooltip);
                let b = if is_active { b.primary() } else { b.outline() };
                b.on_click(cx.listener(move |this, _, _, cx| {
                    if is_active {
                        this.toggle_camera_connection(cx);
                    } else {
                        this.engine.send(Command::OpenDevice(id_clone.clone()));
                    }
                }))
                .into_any_element()
            })
            .collect();

        div()
            .h(px(48.0))
            .w_full()
            .flex_shrink_0()
            .h_flex()
            .items_center()
            .justify_between()
            .px_3p5()
            .bg(bg)
            .text_color(fg)
            .border_b_1()
            .border_color(border)
            // Left: Logo mark only (no redundant text) + Camera selector
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .h_flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .size(px(30.0))
                            .rounded_md()
                            .overflow_hidden()
                            .border_1()
                            .border_color(border.opacity(0.65))
                            .child(
                                img(ImageSource::Image(self.logo_image.clone()))
                                    .size_full()
                                    .rounded_md(),
                            ),
                    )
                    .child(div().w(px(1.0)).h(px(18.0)).bg(border))
                    .when(camera_pills.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("No camera detected"),
                        )
                    })
                    .children(camera_pills)
                    .child({
                        let active = self.phone_modal_open
                            || self.phone_link_state.running
                            || self.rtmp_ingest_state.running;
                        let b = Button::new("hdr-phone-link")
                            .small()
                            .icon(IconName::Smartphone)
                            .selected(active)
                            .tooltip(
                                "Connect phone (QR), Larix RTMP ingest, or network stream (HTTP / RTSP / SRT)",
                            );
                        let b = if active { b.primary() } else { b.outline() };
                        b.on_click(cx.listener(|this, _, _, cx| {
                            if this.phone_modal_open {
                                this.close_phone_modal(cx);
                            } else {
                                this.open_phone_modal(PhoneModalTab::QrLink, cx);
                            }
                        }))
                    })
                    .when(!self.devices.is_empty(), |d| {
                        d.child(
                            Button::new("hdr-cam-release")
                                .small()
                                .ghost()
                                .icon(if cam_connected {
                                    IconName::CameraOff
                                } else {
                                    IconName::Camera
                                })
                                .tooltip(if cam_connected {
                                    "Release camera for OBS or browser"
                                } else {
                                    "Reconnect camera"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_camera_connection(cx);
                                })),
                        )
                    }),
            )
            // Right: Live status pills + compact utility buttons
            .child(
                div()
                    .flex_shrink_0()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .when(vcam_any, |d| {
                        d.child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
                                .py_1()
                                .rounded_full()
                                .bg(success.opacity(0.14))
                                .text_xs()
                                .font_medium()
                                .text_color(success)
                                .child(div().size(px(6.0)).rounded_full().bg(success))
                                .child(if self.vcam_state.paused {
                                    "VCam Paused"
                                } else {
                                    "VCam Live"
                                }),
                        )
                    })
                    .when_some(rec_badge, |d, (timer, paused)| {
                        d.child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
                                .py_1()
                                .rounded_full()
                                .bg(if paused { warning } else { danger })
                                .text_xs()
                                .font_semibold()
                                .text_color(rgb(0xffffff))
                                .child(div().size(px(6.0)).rounded_full().bg(rgb(0xffffff)))
                                .child(if paused {
                                    format!("Paused {timer}")
                                } else {
                                    format!("REC {timer}")
                                }),
                        )
                    })
                    .child({
                        let search_key = self
                            .resolved_keybindings()
                            .get("search")
                            .cloned()
                            .unwrap_or_else(|| "ctrl-k".to_owned());
                        let hint = format_keycap_display(&search_key);
                        Button::new("hdr-quick-search")
                            .small()
                            .outline()
                            .icon(IconName::Search)
                            .label(format!("Search  {hint}"))
                            .tooltip("Search effects, settings, controls, presets, and shortcuts")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.search_modal_open {
                                    this.close_search_modal(window, cx);
                                } else {
                                    this.open_search_modal(window, cx);
                                }
                            }))
                    })
                    .child({
                        let open = self.gallery_open;
                        let b = Button::new("hdr-gallery-toggle")
                            .small()
                            .icon(IconName::Images)
                            .selected(open)
                            .tooltip_with_action(
                                if open {
                                    "Close captures gallery"
                                } else {
                                    "Recent snapshots & recordings"
                                },
                                &ToggleGalleryAction,
                                Some("LeCamRoot"),
                            );
                        let b = if open { b.primary() } else { b.ghost() };
                        b.on_click(cx.listener(|this, _, _, cx| {
                            this.gallery_open = !this.gallery_open;
                            if this.gallery_open {
                                this.refresh_recent_captures();
                                this.ensure_thumbnails_queued(cx);
                            }
                            cx.notify();
                        }))
                    })
                    .child({
                        let open = self.settings_modal_open;
                        let b = Button::new("hdr-settings-toggle")
                            .small()
                            .icon(IconName::Settings)
                            .selected(open)
                            .tooltip_with_action(
                                "Studio settings, shortcuts & IPC remote control",
                                &OpenSettingsAction,
                                Some("LeCamRoot"),
                            );
                        let b = if open { b.primary() } else { b.ghost() };
                        b.on_click(cx.listener(|this, _, _, cx| {
                            if this.settings_modal_open {
                                this.close_settings_modal(cx);
                            } else {
                                this.open_settings_modal(SettingsTab::General, cx);
                            }
                        }))
                    })
                    .child(
                        Button::new("hdr-theme-toggle")
                            .small()
                            .ghost()
                            .icon(if self.dark_mode {
                                IconName::Sun
                            } else {
                                IconName::Moon
                            })
                            .tooltip_with_action(
                                if self.dark_mode {
                                    "Switch to light mode"
                                } else {
                                    "Switch to dark mode"
                                },
                                &ToggleThemeAction,
                                Some("LeCamRoot"),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_dark_light_theme(Some(window), cx);
                            })),
                    )
                    .child(
                        Button::new("hdr-panel-toggle")
                            .small()
                            .ghost()
                            .icon(match (self.panel_side, self.panel_open) {
                                (PanelSide::Right, true) => IconName::PanelRightClose,
                                (PanelSide::Right, false) => IconName::PanelRightOpen,
                                (PanelSide::Left, true) => IconName::PanelLeftClose,
                                (PanelSide::Left, false) => IconName::PanelLeftOpen,
                            })
                            .tooltip(if self.panel_open {
                                "Hide controls sidebar"
                            } else {
                                "Show controls sidebar"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.panel_open = !this.panel_open;
                                this.persist_ui_prefs();
                                this.sync_mic_monitor();
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_viewport(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let sink_for_canvas = Rc::clone(&self.preview_sink);
        let bounds_for_canvas = Rc::clone(&self.viewport_bounds);
        let has_frame = self.preview_sink.borrow().has_frame();
        let mode_lbl = self.preview_sink.borrow().mode_label();

        let is_rec = matches!(self.recording_state, RecordingState::Active { .. });
        let rec_paused = matches!(
            self.recording_state,
            RecordingState::Active { paused: true, .. }
        );
        let vcam_any = self.vcam_state.any_active();
        let cam_connected = self.active_device.is_some();

        let hud_txt = format!(
            "{:.1} fps  |  {:.1} ms  |  {} drop  |  GPU {:.1} ms  |  {}",
            self.stats.output_fps,
            self.stats.latency_ms,
            self.stats.dropped_frames,
            self.stats.gpu_ms,
            mode_lbl
        );

        let video_canvas = canvas(
            move |bounds, _, _| {
                *bounds_for_canvas.borrow_mut() = Some(bounds);
            },
            move |bounds, (), window, _| {
                sink_for_canvas.borrow().paint(window, bounds);
            },
        )
        .size_full();

        let dock_bg = cx.theme().background.opacity(0.95);
        let border = cx.theme().border;
        let danger = cx.theme().danger;
        let accent = cx.theme().primary;
        let on_accent = cx.theme().primary_foreground;
        let viewport_surround = if self.dark_mode {
            rgb(0x09090b)
        } else {
            rgb(0x1c1917)
        };

        // Compute non-recorded composition guide geometry aligned strictly to the video frame
        let guide_rect =
            if self.composition_guide != CompositionGuide::Off && cam_connected && has_frame {
                self.current_video_rect().map(|(vp, video)| {
                    let rel_x = f32::from(video.origin.x) - f32::from(vp.origin.x);
                    let rel_y = f32::from(video.origin.y) - f32::from(vp.origin.y);
                    let rel_w = f32::from(video.size.width).max(1.0);
                    let rel_h = f32::from(video.size.height).max(1.0);
                    (rel_x, rel_y, rel_w, rel_h, self.composition_guide)
                })
            } else {
                None
            };

        // Compute exact pixel placement for the directly draggable A/B split comparison line
        let split_overlay = if self.effects_chain.split_compare && cam_connected && has_frame {
            self.current_video_rect().map(|(vp, video)| {
                let rel_x = f32::from(video.origin.x) - f32::from(vp.origin.x);
                let rel_y = f32::from(video.origin.y) - f32::from(vp.origin.y);
                let rel_w = f32::from(video.size.width).max(1.0);
                let rel_h = f32::from(video.size.height).max(1.0);
                let line_x = rel_x + rel_w * self.effects_chain.split_pos.clamp(0.05, 0.95);
                let dragging = self.dragging_split;
                let line_color = if dragging {
                    accent
                } else {
                    Hsla::from(rgb(0xf6f3ec))
                };
                (rel_x, rel_y, rel_w, rel_h, line_x, dragging, line_color)
            })
        } else {
            None
        };

        // Outer studio framing adds clean margin around the camera stage (never touches left edge)
        let stage_outer_bg = cx.theme().background;
        let stage_border = cx.theme().border;
        let inner_stage = div()
            .id("lecam-viewport")
            .size_full()
            .relative()
            .rounded_xl()
            .border_1()
            .border_color(stage_border.opacity(0.65))
            .bg(viewport_surround)
            .overflow_hidden()
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.dragging_split {
                    this.update_split_from_window_x(ev.position.x, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.dragging_split {
                        this.dragging_split = false;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.dragging_split {
                        this.dragging_split = false;
                        cx.notify();
                    }
                }),
            )
            .child(video_canvas)
            // Non-recorded composition guides overlay (never baked into virtual cam or recordings)
            .when_some(guide_rect, |el, (rx, ry, rw, rh, mode)| {
                let guide_line = rgba(0xf6f3ec55);
                let gold_line = accent.opacity(0.85);
                let dim_mask = rgba(0x00000066);
                let overlay: AnyElement = match mode {
                    CompositionGuide::Off => div().into_any_element(),
                    CompositionGuide::RuleOfThirds => div()
                        .absolute()
                        .left(px(rx))
                        .top(px(ry))
                        .w(px(rw))
                        .h(px(rh))
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(px(rw / 3.0))
                                .w(px(1.0))
                                .bg(guide_line),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(px(rw * 2.0 / 3.0))
                                .w(px(1.0))
                                .bg(guide_line),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(px(rh / 3.0))
                                .h(px(1.0))
                                .bg(guide_line),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(px(rh * 2.0 / 3.0))
                                .h(px(1.0))
                                .bg(guide_line),
                        )
                        .into_any_element(),
                    CompositionGuide::Crosshair => div()
                        .absolute()
                        .left(px(rx))
                        .top(px(ry))
                        .w(px(rw))
                        .h(px(rh))
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left(px(rw * 0.5))
                                .w(px(1.0))
                                .bg(guide_line),
                        )
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .top(px(rh * 0.5))
                                .h(px(1.0))
                                .bg(guide_line),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(px(rw * 0.5 - 12.0))
                                .top(px(rh * 0.5 - 12.0))
                                .size(px(24.0))
                                .rounded_full()
                                .border_1()
                                .border_color(gold_line),
                        )
                        .into_any_element(),
                    CompositionGuide::Portrait9x16 => {
                        let crop_w = (rh * 9.0 / 16.0).min(rw);
                        let side_w = ((rw - crop_w) * 0.5).max(0.0);
                        div()
                            .absolute()
                            .left(px(rx))
                            .top(px(ry))
                            .w(px(rw))
                            .h(px(rh))
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .bottom_0()
                                    .w(px(side_w))
                                    .bg(dim_mask),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .right_0()
                                    .top_0()
                                    .bottom_0()
                                    .w(px(side_w))
                                    .bg(dim_mask),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left(px(side_w))
                                    .top_0()
                                    .bottom_0()
                                    .w(px(crop_w))
                                    .border_x_1()
                                    .border_color(gold_line),
                            )
                            .into_any_element()
                    }
                };
                el.child(overlay)
            })
            // Directly draggable A/B comparison line & grab handle
            .when_some(
                split_overlay,
                |el, (rel_x, rel_y, rel_w, rel_h, line_x, dragging, line_color)| {
                    el.child(
                        // Subtle left/right Original vs Effects micro-tags
                        div()
                            .absolute()
                            .top(px(rel_y + 12.0))
                            .left(px(rel_x + 12.0))
                            .w(px((rel_w - 24.0).max(80.0)))
                            .h_flex()
                            .justify_between()
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(rgba(0x111111cc))
                                    .text_xs()
                                    .text_color(rgb(0xf5f2eb))
                                    .child("Original"),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(rgba(0x111111cc))
                                    .text_xs()
                                    .text_color(accent)
                                    .child("Effects"),
                            ),
                    )
                    .child(
                        // 30px-wide interactive drag hit-strip centered directly on the comparison line
                        div()
                            .id("split-drag-strip")
                            .absolute()
                            .top(px(rel_y))
                            .left(px(line_x - 15.0))
                            .w(px(30.0))
                            .h(px(rel_h))
                            .cursor_col_resize()
                            .h_flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    this.dragging_split = true;
                                    this.update_split_from_window_x(ev.position.x, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            // Crisp 2px seam line
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(14.0))
                                    .w(px(2.0))
                                    .bg(line_color),
                            )
                            // Tactile pill grab handle centered on the line
                            .child(
                                div()
                                    .w(px(26.0))
                                    .h(px(38.0))
                                    .rounded_full()
                                    .bg(if dragging {
                                        accent
                                    } else {
                                        Hsla::from(rgb(0x161616))
                                    })
                                    .border_1()
                                    .border_color(if dragging { on_accent } else { accent })
                                    .h_flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(if dragging { on_accent } else { accent })
                                    .child(Icon::new(IconName::MoveHorizontal).xsmall()),
                            ),
                    )
                },
            )
            .when(!has_frame || !cam_connected, |el| {
                el.child(
                    div()
                        .size_full()
                        .v_flex()
                        .items_center()
                        .justify_center()
                        .gap_2p5()
                        .text_color(rgb(0xa8a29e))
                        .child(
                            Icon::new(if cam_connected {
                                IconName::Camera
                            } else {
                                IconName::CameraOff
                            })
                            .large(),
                        )
                        .child(div().text_sm().font_medium().child(if cam_connected {
                            "Starting camera stream…"
                        } else {
                            "Camera released — available to OBS and other apps"
                        }))
                        .when(!cam_connected && !self.devices.is_empty(), |d| {
                            d.child(
                                Button::new("reconnect-cam-center")
                                    .small()
                                    .primary()
                                    .icon(IconName::Camera)
                                    .label("Reconnect camera")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_camera_connection(cx);
                                    })),
                            )
                        }),
                )
            })
            // Optional performance HUD (off by default, toggle with H or gauge icon)
            .when(self.show_hud, |el| {
                el.child(
                    div()
                        .absolute()
                        .top_3()
                        .left_3()
                        .px_2p5()
                        .py_1()
                        .rounded_lg()
                        .bg(rgba(0x111111dd))
                        .border_1()
                        .border_color(rgba(0x323232cc))
                        .text_xs()
                        .text_color(rgb(0xe5e5e5))
                        .child(hud_txt),
                )
            })
            // Optional compact Luminance Histogram (10 Hz, preview only)
            .when(
                self.show_histogram
                    && cam_connected
                    && has_frame
                    && !self.histogram_bins.is_empty(),
                |el| {
                    let bins = self.histogram_bins.clone();
                    let top_px = if self.show_hud { 44.0 } else { 12.0 };
                    el.child(
                        div()
                            .absolute()
                            .top(px(top_px))
                            .left_3()
                            .w(px(176.0))
                            .p_2()
                            .rounded_lg()
                            .bg(rgba(0x111111dd))
                            .border_1()
                            .border_color(rgba(0x323232cc))
                            .v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(rgb(0xa8a29e))
                                    .child("Luma")
                                    .child("0–255"),
                            )
                            .child(
                                canvas(
                                    |_, _, _| {},
                                    move |bounds, (), window, _| {
                                        let n = bins.len().max(1) as f32;
                                        let bw = f32::from(bounds.size.width) / n;
                                        let bh = f32::from(bounds.size.height);
                                        let ox = f32::from(bounds.origin.x);
                                        let oy = f32::from(bounds.origin.y);
                                        for (i, &val) in bins.iter().enumerate() {
                                            let frac = (f32::from(val) / 255.0).clamp(0.0, 1.0);
                                            let bar_h = (frac * bh).max(1.0);
                                            let color = if i >= 30 && val > 32 {
                                                danger
                                            } else {
                                                accent
                                            };
                                            let rect = Bounds {
                                                origin: point(
                                                    px(ox + (i as f32) * bw),
                                                    px(oy + (bh - bar_h)),
                                                ),
                                                size: size(px((bw - 1.0).max(1.0)), px(bar_h)),
                                            };
                                            window.paint_quad(fill(rect, color));
                                        }
                                    },
                                )
                                .w_full()
                                .h(px(40.0)),
                            ),
                    )
                },
            )
            // Countdown overlay
            .when_some(self.snapshot_countdown, |el, sec| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .v_flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .px_7()
                                .py_4()
                                .rounded_2xl()
                                .bg(rgba(0x111111d8))
                                .border_1()
                                .border_color(rgba(0x3a3a3acc))
                                .text_3xl()
                                .font_bold()
                                .text_color(rgb(0xffffff))
                                .child(format!("{sec}")),
                        ),
                )
            })
            // Actionable toast notification banner (View / Play / Folder + auto-dismiss)
            .when_some(self.toast.clone(), |el, banner| {
                let toast_border = if banner.is_error { danger } else { border };
                el.child(
                    div()
                        .absolute()
                        .bottom(px(68.0))
                        .left_4()
                        .right_4()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3p5()
                        .py_2()
                        .rounded_xl()
                        .bg(dock_bg)
                        .border_1()
                        .border_color(toast_border)
                        .text_xs()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(if banner.is_error {
                                        IconName::TriangleAlert
                                    } else {
                                        IconName::Info
                                    })
                                    .small(),
                                )
                                .child(banner.message),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .when_some(banner.media, |d, (path, kind)| {
                                    let p_primary = path.clone();
                                    let p_folder = path;
                                    d.child(
                                        Button::new("toast-open-media")
                                            .xsmall()
                                            .primary()
                                            .icon(match kind {
                                                MediaKind::Photo => IconName::Eye,
                                                MediaKind::Video => IconName::Play,
                                            })
                                            .label(match kind {
                                                MediaKind::Photo => "View",
                                                MediaKind::Video => "Play",
                                            })
                                            .on_click(cx.listener(
                                                move |this, _, _, cx| match kind {
                                                    MediaKind::Photo => {
                                                        this.open_capture_in_gallery(
                                                            &p_primary, cx,
                                                        );
                                                    }
                                                    MediaKind::Video => {
                                                        this.toast = None;
                                                        if let Err(err) =
                                                            open_path_externally(&p_primary)
                                                        {
                                                            this.show_toast(
                                                                format!(
                                                                    "Failed opening video: {err}"
                                                                ),
                                                                true,
                                                                cx,
                                                            );
                                                        } else {
                                                            cx.notify();
                                                        }
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        Button::new("toast-open-folder")
                                            .xsmall()
                                            .outline()
                                            .icon(IconName::FolderOpen)
                                            .label("Folder")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Err(err) = reveal_in_file_manager(&p_folder)
                                                {
                                                    this.show_toast(
                                                        format!("Failed opening folder: {err}"),
                                                        true,
                                                        cx,
                                                    );
                                                }
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("dismiss-toast")
                                        .xsmall()
                                        .ghost()
                                        .icon(IconName::Close)
                                        .tooltip("Dismiss")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toast = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
            // Tactile floating shutter dock with generous buttons
            .child(
                div()
                    .absolute()
                    .bottom_4()
                    .left_0()
                    .right_0()
                    .h_flex()
                    .justify_center()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .px_4()
                            .py_2()
                            .rounded_2xl()
                            .bg(dock_bg)
                            .border_1()
                            .border_color(border)
                            .shadow_md()
                            // Snapshot (Camera icon) & Record (Video / Stop icon)
                            .child(
                                Button::new("tb-snap")
                                    .large()
                                    .primary()
                                    .icon(IconName::Camera)
                                    .disabled(!cam_connected)
                                    .accessibility_label("Take snapshot")
                                    .tooltip_with_action(
                                        "Take snapshot",
                                        &TakeSnapshotAction,
                                        Some("LeCamRoot"),
                                    )
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.trigger_snapshot();
                                    })),
                            )
                            .child({
                                let b = Button::new("tb-rec")
                                    .large()
                                    .icon(if is_rec {
                                        IconName::CircleStop
                                    } else {
                                        IconName::Video
                                    })
                                    .disabled(!cam_connected && !is_rec)
                                    .accessibility_label(if is_rec {
                                        "Stop recording"
                                    } else {
                                        "Start video recording"
                                    })
                                    .tooltip_with_action(
                                        if is_rec {
                                            "Stop recording"
                                        } else {
                                            "Start video recording"
                                        },
                                        &ToggleRecordAction,
                                        Some("LeCamRoot"),
                                    );
                                let b = if is_rec { b.danger() } else { b.outline() };
                                b.on_click(cx.listener(|this, _, _, _| {
                                    this.toggle_recording();
                                }))
                            })
                            .when(is_rec, |d| {
                                d.child(
                                    Button::new("tb-rec-pause")
                                        .large()
                                        .outline()
                                        .icon(if rec_paused {
                                            IconName::Play
                                        } else {
                                            IconName::Pause
                                        })
                                        .tooltip(if rec_paused {
                                            "Resume recording"
                                        } else {
                                            "Pause recording"
                                        })
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            this.engine.send(Command::PauseRecording(!rec_paused));
                                        })),
                                )
                            })
                            .child(div().w(px(1.0)).h(px(26.0)).mx_0p5().bg(border))
                            // Self-Timer, Burst Count, and Framing Guide quick toggles
                            .child({
                                let secs = self.snapshot_spec.delay_secs;
                                let active = secs > 0;
                                let mut b = Button::new("tb-timer")
                                    .large()
                                    .icon(IconName::Timer)
                                    .selected(active)
                                    .accessibility_label("Cycle snapshot self-timer")
                                    .tooltip(if active {
                                        format!("Self-timer: {secs}s (click to cycle 0s / 3s / 5s / 10s)")
                                    } else {
                                        "Self-timer: Off (click to cycle 3s / 5s / 10s)".to_owned()
                                    });
                                if active {
                                    b = b.label(format!("{secs}s")).primary();
                                } else {
                                    b = b.ghost();
                                }
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.cycle_snapshot_timer(cx);
                                }))
                            })
                            .child({
                                let count = self.snapshot_spec.burst_count.max(1);
                                let active = count > 1;
                                let mut b = Button::new("tb-burst")
                                    .large()
                                    .icon(IconName::Layers)
                                    .selected(active)
                                    .accessibility_label("Cycle snapshot burst count")
                                    .tooltip(if active {
                                        format!("Burst capture: {count}× shots (click to cycle 1× / 3× / 5× / 10×)")
                                    } else {
                                        "Burst capture: 1× single shot (click to cycle 3× / 5× / 10×)".to_owned()
                                    });
                                if active {
                                    b = b.label(format!("{count}×")).primary();
                                } else {
                                    b = b.ghost();
                                }
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.cycle_snapshot_burst(cx);
                                }))
                            })
                            .child({
                                let guide = self.composition_guide;
                                let active = guide != CompositionGuide::Off;
                                let (badge, tip) = match guide {
                                    CompositionGuide::Off => (
                                        "",
                                        "Framing guide: Off (click to cycle 3×3 / Center / 9:16)",
                                    ),
                                    CompositionGuide::RuleOfThirds => (
                                        "3×3",
                                        "Framing guide: Rule of Thirds (click to cycle)",
                                    ),
                                    CompositionGuide::Crosshair => (
                                        "+",
                                        "Framing guide: Center Crosshair (click to cycle)",
                                    ),
                                    CompositionGuide::Portrait9x16 => (
                                        "9:16",
                                        "Framing guide: Vertical 9:16 Safe Zone (click to cycle)",
                                    ),
                                };
                                let mut b = Button::new("tb-guide")
                                    .large()
                                    .icon(IconName::Grid3x3)
                                    .selected(active)
                                    .accessibility_label("Cycle framing guide")
                                    .tooltip(tip);
                                if active {
                                    b = b.label(badge).primary();
                                } else {
                                    b = b.ghost();
                                }
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.cycle_framing_guide(cx);
                                }))
                            })
                            .child(div().w(px(1.0)).h(px(26.0)).mx_0p5().bg(border))
                            .child({
                                let b = Button::new("tb-vcam")
                                    .large()
                                    .icon(IconName::Radio)
                                    .selected(vcam_any)
                                    .accessibility_label("Toggle virtual camera")
                                    .tooltip_with_action(
                                        if vcam_any {
                                            "Stop virtual camera"
                                        } else {
                                            "Start virtual camera (PipeWire / OBS)"
                                        },
                                        &ToggleVcamAction,
                                        Some("LeCamRoot"),
                                    );
                                let b = if vcam_any { b.primary() } else { b.ghost() };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_quick_vcam(cx);
                                }))
                            })
                            .child({
                                let mir = self.effects_chain.mirror_horizontal;
                                let b = Button::new("tb-mirror")
                                    .large()
                                    .icon(IconName::FlipHorizontal2)
                                    .selected(mir)
                                    .accessibility_label("Mirror horizontal")
                                    .tooltip_with_action(
                                        "Mirror horizontal",
                                        &ToggleMirrorAction,
                                        Some("LeCamRoot"),
                                    );
                                let b = if mir { b.primary() } else { b.ghost() };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.effects_chain.mirror_horizontal =
                                        !this.effects_chain.mirror_horizontal;
                                    this.push_effects_chain(cx);
                                }))
                            })
                            .child({
                                let sp = self.effects_chain.split_compare;
                                let b = Button::new("tb-split")
                                    .large()
                                    .icon(IconName::Columns2)
                                    .selected(sp)
                                    .accessibility_label("Split A/B comparison")
                                    .tooltip_with_action(
                                        "Compare original vs effects (drag divider on video)",
                                        &ToggleSplitCompareAction,
                                        Some("LeCamRoot"),
                                    );
                                let b = if sp { b.primary() } else { b.ghost() };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.effects_chain.split_compare =
                                        !this.effects_chain.split_compare;
                                    this.push_effects_chain(cx);
                                }))
                            })
                            .child({
                                let hud = self.show_hud;
                                let b = Button::new("tb-hud")
                                    .large()
                                    .icon(IconName::CircleGauge)
                                    .selected(hud)
                                    .accessibility_label("Toggle performance stats")
                                    .tooltip_with_action(
                                        "Toggle performance overlay",
                                        &ToggleHudAction,
                                        Some("LeCamRoot"),
                                    );
                                let b = if hud { b.primary() } else { b.ghost() };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.show_hud = !this.show_hud;
                                    this.persist_ui_prefs();
                                    cx.notify();
                                }))
                            })
                            .child(
                                Button::new("tb-compact")
                                    .large()
                                    .ghost()
                                    .icon(if self.compact_mode {
                                        IconName::Minimize2
                                    } else {
                                        IconName::Maximize2
                                    })
                                    .accessibility_label("Toggle focus view")
                                    .tooltip_with_action(
                                        if self.compact_mode {
                                            "Exit focus mode"
                                        } else {
                                            "Focus mode (hide chrome)"
                                        },
                                        &ToggleCompactAction,
                                        Some("LeCamRoot"),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.compact_mode = !this.compact_mode;
                                        this.persist_ui_prefs();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // Hybrid in-app Photo Lightbox & Recent Captures overlay
            .when(self.gallery_open, |el| {
                el.child(self.render_gallery_overlay(cx))
            });

        if self.compact_mode {
            div().flex_1().h_full().child(inner_stage)
        } else {
            div()
                .flex_1()
                .h_full()
                .p_3()
                .bg(stage_outer_bg)
                .child(inner_stage)
        }
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let bg = cx.theme().status_bar;
        let border = cx.theme().status_bar_border;
        let muted = cx.theme().muted_foreground;
        let fg = cx.theme().foreground;
        let success = cx.theme().success;
        let warning = cx.theme().warning;
        let danger = cx.theme().danger;

        let fmt_summary = self
            .active_format
            .map_or_else(|| "Camera disconnected".to_owned(), |f| f.to_string());

        let vcam_active = self.vcam_state.any_active();

        let rec_summary = match &self.recording_state {
            RecordingState::Idle => "Ready".to_owned(),
            RecordingState::Active {
                elapsed_ms,
                encoder_name,
                paused,
                ..
            } => {
                let s = elapsed_ms / 1000;
                format!(
                    "REC {:02}:{:02} · {}{}",
                    s / 60,
                    s % 60,
                    encoder_name,
                    if *paused { " (paused)" } else { "" }
                )
            }
            RecordingState::Error(e) => format!("Error: {e}"),
        };

        let db = self.stats.audio_level_db.clamp(-60.0, 0.0);
        let meter_pct = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let meter_color = if db > -6.0 {
            danger
        } else if db > -18.0 {
            warning
        } else {
            success
        };
        let gate_on = self.record_spec.include_audio && self.record_spec.noise_filter_enabled;
        let gate_pct = ((self.record_spec.noise_threshold_db as f32 + 60.0) / 60.0).clamp(0.0, 1.0);

        div()
            .h(px(26.0))
            .w_full()
            .flex_shrink_0()
            .h_flex()
            .items_center()
            .justify_between()
            .px_3p5()
            .bg(bg)
            .border_t_1()
            .border_color(border)
            .text_xs()
            .text_color(muted)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2p5()
                    .child(div().text_color(fg).child(fmt_summary))
                    .when(vcam_active, |d| {
                        d.child(div().w(px(1.0)).h(px(11.0)).bg(border)).child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .text_color(fg)
                                .child(div().size(px(6.0)).rounded_full().bg(success))
                                .child("Virtual Cam"),
                        )
                    }),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2p5()
                    .child(rec_summary)
                    .child(div().w(px(1.0)).h(px(11.0)).bg(border))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(if self.record_spec.include_audio {
                                    IconName::Mic
                                } else {
                                    IconName::MicOff
                                })
                                .xsmall(),
                            )
                            .when(gate_on, |d| d.child("Denoise"))
                            .child(
                                div()
                                    .relative()
                                    .w(px(56.0))
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(cx.theme().muted)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(if self.record_spec.include_audio {
                                                meter_pct
                                            } else {
                                                0.0
                                            }))
                                            .rounded_full()
                                            .bg(meter_color),
                                    )
                                    .when(gate_on, |bar| {
                                        bar.child(
                                            div()
                                                .absolute()
                                                .top_0()
                                                .bottom_0()
                                                .left(relative(gate_pct))
                                                .w(px(2.0))
                                                .bg(cx.theme().primary),
                                        )
                                    }),
                            ),
                    ),
            )
    }
}

impl Focusable for LeCamApp {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LeCamApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drain latest preview frame onto GPUI's WgpuContext / DynamicTexture
        {
            let mut sink = self.preview_sink.borrow_mut();
            sink.sync_gpu_context(&self.engine);
            if let Some(frame) = self.engine.preview_mailbox().take_latest() {
                sink.present(window, frame, &self.engine);
            }
        }

        let compact = self.compact_mode;
        let show_panel = !compact && self.panel_open;
        let mut root_key_ctx = KeyContext::default();
        root_key_ctx.add("LeCamRoot");
        if self.capturing_shortcut.is_some() {
            root_key_ctx.add("LeCamShortcutCapture");
        } else if self.settings_modal_open
            || self.phone_modal_open
            || self.search_modal_open
            || self.close_prompt_open
        {
            root_key_ctx.add("LeCamModal");
        } else if self.gallery_open {
            root_key_ctx.add("LeCamGallery");
        } else {
            root_key_ctx.add("LeCamCameraView");
        }

        div()
            .key_context(root_key_ctx)
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.capturing_shortcut.is_some() && this.handle_shortcut_capture_key(ev, cx) {
                    cx.stop_propagation();
                    return;
                }
                if this.search_modal_open && this.handle_search_key_nav(ev, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if this.active_numeric_edit.is_some()
                    && ev.keystroke.key.eq_ignore_ascii_case("escape")
                {
                    this.cancel_numeric_edit(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.handle_custom_shortcut_key(ev, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSearchAction, window, cx| {
                if this.capturing_shortcut.is_some() {
                    return;
                }
                if this.search_modal_open {
                    this.close_search_modal(window, cx);
                } else {
                    this.open_search_modal(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettingsAction, _, cx| {
                if this.capturing_shortcut.is_some() {
                    return;
                }
                if this.settings_modal_open {
                    this.close_settings_modal(cx);
                } else {
                    this.open_settings_modal(SettingsTab::General, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleThemeAction, window, cx| {
                if this.capturing_shortcut.is_some() || this.is_text_input_focused(window, cx) {
                    return;
                }
                this.toggle_dark_light_theme(Some(window), cx);
            }))
            .on_action(cx.listener(|this, _: &OpenColorSchemesAction, window, cx| {
                if this.capturing_shortcut.is_some() || this.is_text_input_focused(window, cx) {
                    return;
                }
                if this.settings_modal_open
                    && this.settings_modal_tab == SettingsTab::General
                    && this.highlighted_setting == Some(SettingsSection::ColorSchemes)
                {
                    this.close_settings_modal(cx);
                } else {
                    this.open_settings_section(
                        SettingsTab::General,
                        SettingsSection::ColorSchemes,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &TakeSnapshotAction, window, cx| {
                if this.is_overlay_or_gallery_open() || this.is_text_input_focused(window, cx) {
                    return;
                }
                this.trigger_snapshot();
            }))
            .on_action(cx.listener(|this, _: &ToggleRecordAction, window, cx| {
                if this.is_overlay_or_gallery_open() || this.is_text_input_focused(window, cx) {
                    return;
                }
                this.toggle_recording();
            }))
            .on_action(cx.listener(|this, _: &ToggleVcamAction, window, cx| {
                if this.is_overlay_or_gallery_open() || this.is_text_input_focused(window, cx) {
                    return;
                }
                this.toggle_quick_vcam(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleMirrorAction, window, cx| {
                if this.is_overlay_or_gallery_open() || this.is_text_input_focused(window, cx) {
                    return;
                }
                this.effects_chain.mirror_horizontal = !this.effects_chain.mirror_horizontal;
                this.push_effects_chain(cx);
            }))
            .on_action(
                cx.listener(|this, _: &ToggleSplitCompareAction, window, cx| {
                    if this.is_overlay_or_gallery_open() || this.is_text_input_focused(window, cx) {
                        return;
                    }
                    this.effects_chain.split_compare = !this.effects_chain.split_compare;
                    this.push_effects_chain(cx);
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleCompactAction, window, cx| {
                if this.is_overlay_or_gallery_open() || this.is_text_input_focused(window, cx) {
                    return;
                }
                this.compact_mode = !this.compact_mode;
                this.persist_ui_prefs();
                this.sync_mic_monitor();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleHudAction, window, cx| {
                if this.is_overlay_or_gallery_open() || this.is_text_input_focused(window, cx) {
                    return;
                }
                this.show_hud = !this.show_hud;
                this.persist_ui_prefs();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleGalleryAction, window, cx| {
                if this.settings_modal_open
                    || this.phone_modal_open
                    || this.search_modal_open
                    || this.close_prompt_open
                    || this.capturing_shortcut.is_some()
                    || this.is_text_input_focused(window, cx)
                {
                    return;
                }
                this.gallery_open = !this.gallery_open;
                if this.gallery_open {
                    this.refresh_recent_captures();
                    this.ensure_thumbnails_queued(cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseOverlayAction, window, cx| {
                if this.capturing_shortcut.is_some() {
                    this.capturing_shortcut = None;
                    cx.notify();
                    return;
                }
                if this.active_numeric_edit.is_some() {
                    this.cancel_numeric_edit(window, cx);
                    return;
                }
                if this.search_modal_open {
                    this.close_search_modal(window, cx);
                    return;
                }
                if this.is_text_input_focused(window, cx) {
                    window.focus(&this.focus_handle, cx);
                    return;
                }
                if this.close_prompt_open {
                    this.close_prompt_open = false;
                    cx.notify();
                } else if this.settings_modal_open {
                    this.close_settings_modal(cx);
                } else if this.phone_modal_open {
                    this.close_phone_modal(cx);
                } else if this.gallery_open {
                    this.gallery_open = false;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &GalleryPrevAction, window, cx| {
                if !this.gallery_open
                    || this.settings_modal_open
                    || this.phone_modal_open
                    || this.search_modal_open
                    || this.close_prompt_open
                    || this.is_text_input_focused(window, cx)
                {
                    return;
                }
                this.gallery_step(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &GalleryNextAction, window, cx| {
                if !this.gallery_open
                    || this.settings_modal_open
                    || this.phone_modal_open
                    || this.search_modal_open
                    || this.close_prompt_open
                    || this.is_text_input_focused(window, cx)
                {
                    return;
                }
                this.gallery_step(1, cx);
            }))
            .on_action(cx.listener(|this, _: &QuitAction, _, cx| {
                this.force_quit = true;
                this.persist_ui_prefs();
                cx.quit();
            }))
            .relative()
            .size_full()
            .v_flex()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                let vp_w = f32::from(window.viewport_size().width).max(760.0);
                let mx = f32::from(ev.position.x);
                if this.resizing_panel {
                    let max_w = (vp_w * 0.55).clamp(320.0, 640.0);
                    let desired = match this.panel_side {
                        PanelSide::Right => vp_w - mx,
                        PanelSide::Left => mx,
                    };
                    let clamped = desired.clamp(320.0, max_w);
                    if (this.panel_width - clamped).abs() >= 1.0 {
                        this.panel_width = clamped;
                        cx.notify();
                    }
                } else if this.dragging_panel_dock {
                    let target = if mx < vp_w * 0.5 {
                        PanelSide::Left
                    } else {
                        PanelSide::Right
                    };
                    if this.panel_dock_target != Some(target) {
                        this.panel_dock_target = Some(target);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.resizing_panel {
                        this.resizing_panel = false;
                        this.persist_ui_prefs();
                        cx.notify();
                    }
                    if this.dragging_panel_dock {
                        this.dragging_panel_dock = false;
                        if let Some(target) = this.panel_dock_target.take()
                            && target != this.panel_side
                        {
                            this.panel_side = target;
                            this.persist_ui_prefs();
                            let side_lbl = match target {
                                PanelSide::Left => "Left",
                                PanelSide::Right => "Right",
                            };
                            this.show_toast(
                                format!("Docked controls sidebar on {side_lbl}"),
                                false,
                                cx,
                            );
                        }
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.resizing_panel {
                        this.resizing_panel = false;
                        this.persist_ui_prefs();
                        cx.notify();
                    }
                    if this.dragging_panel_dock {
                        this.dragging_panel_dock = false;
                        this.panel_dock_target = None;
                        cx.notify();
                    }
                }),
            )
            .when(!compact, |el| el.child(self.render_top_bar(cx)))
            .child({
                let resize_border = cx.theme().border;
                let accent = cx.theme().primary;
                let resize_active = self.resizing_panel;
                let panel_on_left = self.panel_side == PanelSide::Left;
                let resize_handle = div()
                    .id("panel-resize-sash")
                    .w(px(6.0))
                    .h_full()
                    .flex_shrink_0()
                    .cursor_col_resize()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(if resize_active {
                        accent.opacity(0.28)
                    } else {
                        transparent_black()
                    })
                    .hover(move |s| s.bg(accent.opacity(0.18)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.resizing_panel = true;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(1.5))
                            .h(px(40.0))
                            .rounded_full()
                            .bg(if resize_active { accent } else { resize_border }),
                    );

                let main_row = div().flex_1().w_full().h_flex().overflow_hidden();
                match (show_panel, panel_on_left) {
                    (true, true) => main_row
                        .child(self.render_inspector(window, cx))
                        .child(resize_handle)
                        .child(self.render_viewport(cx)),
                    (true, false) => main_row
                        .child(self.render_viewport(cx))
                        .child(resize_handle)
                        .child(self.render_inspector(window, cx)),
                    (false, _) => main_row.child(self.render_viewport(cx)),
                }
            })
            .when(!compact, |el| el.child(self.render_status_bar(cx)))
            .when(self.dragging_panel_dock, |el| {
                let target = self.panel_dock_target.unwrap_or(self.panel_side);
                let is_left = target == PanelSide::Left;
                let zone_w = self.panel_width.clamp(280.0, 380.0);
                let accent = cx.theme().primary;
                let label = if is_left {
                    "Drop to dock controls on Left"
                } else {
                    "Drop to dock controls on Right"
                };
                el.child(
                    div()
                        .absolute()
                        .top(px(54.0))
                        .bottom(px(34.0))
                        .when(is_left, |d| d.left_2())
                        .when(!is_left, |d| d.right_2())
                        .w(px(zone_w))
                        .rounded_xl()
                        .bg(accent.opacity(0.14))
                        .border_2()
                        .border_color(accent.opacity(0.85))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .px_3p5()
                                .py_2()
                                .rounded_lg()
                                .bg(cx.theme().popover)
                                .border_1()
                                .border_color(accent)
                                .shadow_md()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .font_semibold()
                                .text_color(cx.theme().foreground)
                                .child(
                                    Icon::new(if is_left {
                                        IconName::PanelLeft
                                    } else {
                                        IconName::PanelRight
                                    })
                                    .small(),
                                )
                                .child(label),
                        ),
                )
            })
            .when(self.phone_modal_open, |el| {
                el.child(self.render_phone_modal(cx))
            })
            .when(self.settings_modal_open, |el| {
                el.child(self.render_settings_modal(window, cx))
            })
            .when(self.search_modal_open, |el| {
                el.child(self.render_search_modal(cx))
            })
            .when(self.close_prompt_open, |el| {
                el.child(self.render_close_guard_overlay(cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::clean_device_display_name;

    #[test]
    fn cleans_redundant_uvc_card_suffixes() {
        assert_eq!(
            clean_device_display_name("HP TrueVision HD Camera: HP Tru"),
            "HP TrueVision HD Camera"
        );
        assert_eq!(
            clean_device_display_name("HD Pro Webcam C920"),
            "HD Pro Webcam C920"
        );
        assert_eq!(
            clean_device_display_name("USB Capture: HDMI Input"),
            "USB Capture: HDMI Input"
        );
    }
}
