use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
        scroll::ScrollableElement as _,
        slider::{SliderEvent, SliderState},
        switch::Switch,
    },
    prelude::FluentBuilder as _,
    *,
};
use lecam_config::{ConfigStore, DevicePreset, Profile, ThemePreference};
use lecam_core::{
    AudioSourceInfo, ControlDesc, DeviceId, DeviceInfo, EffectChainSpec, EffectMeta, FormatCaps,
    FrameFormat, ParamValue, PipelineStats, RecordSpec, RecordingState, SnapshotSpec, VcamSpec,
    VcamState,
};
use lecam_engine::{Command, EngineHandle, EngineOptions, Event};

use crate::{preview_sink::AdaptivePreviewSink, theme::apply_studio_theme};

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
        QuitAction,
    ]
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectorTab {
    Format,
    Controls,
    Effects,
    Output,
    Info,
}

pub struct LeCamApp {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) engine: EngineHandle,
    pub(crate) store: ConfigStore,
    pub(crate) preview_sink: Rc<RefCell<AdaptivePreviewSink>>,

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
    pub(crate) stats: PipelineStats,

    pub(crate) active_tab: InspectorTab,
    pub(crate) compact_mode: bool,
    pub(crate) show_hud: bool,
    pub(crate) dark_mode: bool,
    pub(crate) snapshot_countdown: Option<u32>,
    pub(crate) last_measured_fps: Option<(f32, f32)>,
    pub(crate) toast_message: Option<(String, bool)>,

    pub(crate) preset_name_input: Entity<InputState>,
    pub(crate) lut_path_input: Entity<InputState>,
    control_sliders: HashMap<u32, (Entity<SliderState>, Subscription)>,
    effect_sliders: HashMap<(u64, String), (Entity<SliderState>, Subscription)>,
    split_slider: Option<(Entity<SliderState>, Subscription)>,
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

impl LeCamApp {
    pub fn new(
        include_synthetic: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Self> {
        let store = ConfigStore::open()?;
        let settings = store.load_settings().unwrap_or_default();

        let dark_mode = settings.theme != ThemePreference::Light;
        apply_studio_theme(dark_mode, Some(window), cx);

        let engine = EngineHandle::spawn(EngineOptions {
            include_synthetic_camera: include_synthetic,
            config_store: Some(store.clone()),
            initial_gpu: None,
            auto_open_first_device: true,
            persist_settings: true,
        })?;

        let mut sink = AdaptivePreviewSink::new();
        sink.sync_gpu_context(&engine);

        let preset_name_input = cx.new(|cx| InputState::new(window, cx));
        let lut_path_input = cx.new(|cx| InputState::new(window, cx));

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
                            app.apply_engine_event(ev);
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

        Ok(Self {
            focus_handle: cx.focus_handle(),
            engine,
            store,
            preview_sink: Rc::new(RefCell::new(sink)),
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
            record_spec: settings.record,
            recording_state: RecordingState::Idle,
            vcam_spec: settings.vcam,
            vcam_state: VcamState::default(),
            audio_sources: Vec::new(),
            stats: PipelineStats::default(),
            active_tab: InspectorTab::Controls,
            compact_mode: settings.compact_mode,
            show_hud: settings.show_hud,
            dark_mode,
            snapshot_countdown: None,
            last_measured_fps: None,
            toast_message: None,
            preset_name_input,
            lut_path_input,
            control_sliders: HashMap::new(),
            effect_sliders: HashMap::new(),
            split_slider: None,
        })
    }

    fn apply_engine_event(&mut self, ev: Event) {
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
                self.next_effect_instance_id = effects
                    .nodes
                    .iter()
                    .map(|n| n.instance_id)
                    .max()
                    .unwrap_or(100)
                    + 1;
                self.effects_chain = effects;
                self.control_sliders.clear();
                self.effect_sliders.clear();
                self.last_measured_fps = None;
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
                self.toast_message = Some((
                    format!("Measured sensor rate: {measured_fps:.2} fps"),
                    false,
                ));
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
            Event::EffectsChainChanged(chain) => {
                self.effects_chain = chain;
            }
            Event::SnapshotCountdown(sec) => {
                self.snapshot_countdown = Some(sec);
            }
            Event::SnapshotSaved(path) => {
                self.snapshot_countdown = None;
                self.toast_message = Some((format!("Saved snapshot to {}", path.display()), false));
            }
            Event::RecordingStateChanged(st) => {
                self.recording_state = st;
            }
            Event::RecordingFinished(path) => {
                self.recording_state = RecordingState::Idle;
                self.toast_message =
                    Some((format!("Saved recording to {}", path.display()), false));
            }
            Event::VcamStateChanged(st) => {
                self.vcam_state = st;
            }
            Event::AudioSourcesChanged(sources) => {
                self.audio_sources = sources;
            }
            Event::Stats(st) => {
                self.stats = st;
            }
            Event::InfoMessage(msg) => {
                self.toast_message = Some((msg, false));
            }
            Event::Error(err) => {
                self.snapshot_countdown = None;
                self.toast_message = Some((err, true));
            }
        }
    }

    pub(crate) fn push_effects_chain(&self, cx: &mut Context<Self>) {
        self.engine
            .send(Command::SetEffects(self.effects_chain.clone()));
        cx.notify();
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

    pub(crate) fn ensure_split_slider(
        &mut self,
        split_pos: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SliderState> {
        let clamped = split_pos.clamp(0.05, 0.95);
        if let Some((entity, _)) = &self.split_slider {
            if (entity.read(cx).value().start() - clamped).abs() > 0.005 {
                entity.update(cx, |s, cx| s.set_value(clamped, window, cx));
            }
            return entity.clone();
        }
        let entity = cx.new(|_| {
            SliderState::new()
                .min(0.05)
                .max(0.95)
                .step(0.01)
                .default_value(clamped)
        });
        let sub = cx.subscribe(&entity, |this, _, event: &SliderEvent, cx| {
            if let SliderEvent::Change(sv) = event {
                this.effects_chain.split_pos = sv.start();
                this.push_effects_chain(cx);
            }
        });
        self.split_slider = Some((entity.clone(), sub));
        entity
    }

    fn trigger_snapshot(&self) {
        self.engine
            .send(Command::TakeSnapshot(self.snapshot_spec.clone()));
    }

    fn toggle_recording(&self) {
        if matches!(self.recording_state, RecordingState::Active { .. }) {
            self.engine.send(Command::StopRecording);
        } else {
            self.engine
                .send(Command::StartRecording(self.record_spec.clone()));
        }
    }

    fn toggle_camera_connection(&mut self, cx: &mut Context<Self>) {
        if self.active_device.is_some() {
            self.engine.send(Command::CloseDevice);
            self.toast_message = Some((
                "Camera released — OBS or your browser can now open it directly.".to_owned(),
                false,
            ));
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
        self.engine
            .send(Command::SetVirtualCam(self.vcam_spec.clone()));
        cx.notify();
    }

    fn persist_ui_prefs(&self) {
        if let Ok(mut s) = self.store.load_settings() {
            s.theme = if self.dark_mode {
                ThemePreference::Dark
            } else {
                ThemePreference::Light
            };
            s.compact_mode = self.compact_mode;
            s.show_hud = self.show_hud;
            let _ = self.store.save_settings(&s);
        }
    }

    fn render_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let bg = cx.theme().sidebar;
        let card_bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;

        let active_dev_id = self.active_device.as_ref().map(|d| d.id.clone());

        let device_items: Vec<AnyElement> = self
            .devices
            .iter()
            .enumerate()
            .map(|(i, dev)| {
                let is_active = active_dev_id.as_ref() == Some(&dev.id);
                let id_clone = dev.id.clone();
                let clean_name = clean_device_display_name(&dev.name);
                let label = if dev.is_loopback {
                    format!("{clean_name} (loopback)")
                } else {
                    clean_name
                };
                let tooltip = if is_active {
                    format!(
                        "{} ({}) — click to release camera for OBS/browser",
                        dev.name, dev.path
                    )
                } else {
                    format!("{} ({})", dev.name, dev.path)
                };
                let icon = if dev.is_loopback {
                    IconName::Radio
                } else {
                    IconName::Camera
                };
                let b = Button::new(("dev-item", i))
                    .small()
                    .w_full()
                    .icon(icon)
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

        // Per-device Presets
        let presets_list: Vec<AnyElement> = self
            .presets
            .iter()
            .enumerate()
            .map(|(i, pr)| {
                let is_sel = self.active_preset.as_deref() == Some(pr.id.as_str());
                let pid_apply = pr.id.clone();
                let pid_del = pr.id.clone();
                let b = Button::new(("preset-item", i))
                    .small()
                    .flex_1()
                    .selected(is_sel)
                    .label(pr.name.clone());
                let b = if is_sel { b.primary() } else { b.outline() };
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .child(b.on_click(cx.listener(move |this, _, _, _| {
                        this.engine.send(Command::ApplyPreset {
                            preset_id: pid_apply.clone(),
                        });
                    })))
                    .child(
                        Button::new(("preset-del", i))
                            .small()
                            .ghost()
                            .icon(IconName::Trash)
                            .tooltip("Delete preset")
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.engine.send(Command::DeletePreset {
                                    preset_id: pid_del.clone(),
                                });
                            })),
                    )
                    .into_any_element()
            })
            .collect();

        // Global Profiles
        let active_prof = self.active_profile.clone();
        let active_profile_obj = active_prof
            .as_ref()
            .and_then(|id| self.profiles.iter().find(|p| &p.id == id))
            .cloned();

        let profile_items: Vec<AnyElement> = self
            .profiles
            .iter()
            .enumerate()
            .map(|(i, prof)| {
                let is_sel = active_prof.as_deref() == Some(prof.id.as_str());
                let pid = prof.id.clone();
                let mut b = Button::new(("prof-item", i))
                    .small()
                    .w_full()
                    .selected(is_sel)
                    .label(prof.name.clone());
                if is_sel {
                    b = b.icon(IconName::Check).primary();
                } else {
                    b = b.outline();
                }
                b.on_click(cx.listener(move |this, _, _, _| {
                    let next = if is_sel { None } else { Some(pid.clone()) };
                    this.engine.send(Command::ActivateProfile(next));
                }))
                .into_any_element()
            })
            .collect();

        let can_bind_profile = active_profile_obj.is_some()
            && self.active_device.is_some()
            && self.active_preset.is_some();

        let preset_input = self.preset_name_input.clone();
        let _ = window;

        div()
            .w(px(252.0))
            .h_full()
            .flex_shrink_0()
            .v_flex()
            .bg(bg)
            .text_color(fg)
            .border_r_1()
            .border_color(border)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .px_3p5()
                    .py_3()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .size(px(24.0))
                                    .rounded_md()
                                    .bg(primary)
                                    .h_flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(cx.theme().primary_foreground)
                                    .child(Icon::new(IconName::Aperture).xsmall()),
                            )
                            .child(div().text_sm().font_semibold().child("LeCam")),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                Button::new("refresh-devs-btn")
                                    .small()
                                    .ghost()
                                    .icon(IconName::RefreshCw)
                                    .tooltip("Rescan cameras")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.engine.send(Command::RefreshDevices);
                                    })),
                            )
                            .child(
                                Button::new("theme-toggle-btn")
                                    .small()
                                    .ghost()
                                    .icon(if self.dark_mode {
                                        IconName::Sun
                                    } else {
                                        IconName::Moon
                                    })
                                    .tooltip(if self.dark_mode {
                                        "Switch to warm off-white light theme"
                                    } else {
                                        "Switch to black dark theme"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.dark_mode = !this.dark_mode;
                                        apply_studio_theme(this.dark_mode, Some(window), cx);
                                        this.persist_ui_prefs();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .p_3()
                    .v_flex()
                    .gap_5()
                    .overflow_y_scrollbar()
                    // Cameras
                    .child(
                        div()
                            .v_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted)
                                    .child("Cameras"),
                            )
                            .when(device_items.is_empty(), |d| {
                                d.child(
                                    div()
                                        .p_2p5()
                                        .rounded_lg()
                                        .bg(card_bg)
                                        .border_1()
                                        .border_color(border)
                                        .text_xs()
                                        .text_color(muted)
                                        .child("No cameras detected. Connect a USB camera or rescan above."),
                                )
                            })
                            .children(device_items),
                    )
                    // Per-device Presets
                    .child(
                        div()
                            .v_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted)
                                    .child("Camera presets"),
                            )
                            .when(presets_list.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("Save your current controls & effects as a quick preset."),
                                )
                            })
                            .children(presets_list)
                            .child(
                                div()
                                    .pt_0p5()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(div().flex_1().child(Input::new(&preset_input).small()))
                                    .child(
                                        Button::new("save-preset-btn")
                                            .small()
                                            .outline()
                                            .icon(IconName::Plus)
                                            .tooltip("Save current camera preset")
                                            .disabled(self.active_device.is_none())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let raw = this
                                                    .preset_name_input
                                                    .read(cx)
                                                    .value()
                                                    .to_string();
                                                let name = if raw.trim().is_empty() {
                                                    format!("Preset {}", this.presets.len() + 1)
                                                } else {
                                                    raw.trim().to_owned()
                                                };
                                                this.engine.send(Command::SavePreset { name });
                                                this.preset_name_input
                                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                            })),
                                    ),
                            ),
                    )
                    // Global Scene Profiles
                    .child(
                        div()
                            .v_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted)
                                    .child("Scene profiles"),
                            )
                            .children(profile_items)
                            .when_some(active_profile_obj, |el, prof| {
                                let prof_auto = prof.clone();
                                let prof_bind = prof.clone();
                                el.child(
                                    div()
                                        .mt_1()
                                        .p_2p5()
                                        .rounded_lg()
                                        .bg(card_bg)
                                        .border_1()
                                        .border_color(border)
                                        .v_flex()
                                        .gap_2()
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(muted)
                                                        .child("Apply on camera connect"),
                                                )
                                                .child(
                                                    Switch::new("prof-auto-sw")
                                                        .checked(prof.auto_apply_on_connect)
                                                        .accessibility_label(
                                                            "Apply profile on camera connect",
                                                        )
                                                        .on_click(cx.listener(
                                                            move |this, checked: &bool, _, _| {
                                                                let mut updated = prof_auto.clone();
                                                                updated.auto_apply_on_connect =
                                                                    *checked;
                                                                this.engine.send(
                                                                    Command::SaveProfile(updated),
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )
                                        .child(
                                            Button::new("bind-preset-to-profile")
                                                .small()
                                                .w_full()
                                                .outline()
                                                .disabled(!can_bind_profile)
                                                .label("Link active preset")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let (Some(dev), Some(preset_id)) =
                                                        (&this.active_device, &this.active_preset)
                                                    {
                                                        let mut updated = prof_bind.clone();
                                                        updated.device_presets.insert(
                                                            dev.id.to_string(),
                                                            preset_id.clone(),
                                                        );
                                                        this.engine
                                                            .send(Command::SaveProfile(updated));
                                                        this.toast_message = Some((
                                                            format!(
                                                                "Linked preset '{preset_id}' to '{}'",
                                                                prof_bind.name
                                                            ),
                                                            false,
                                                        ));
                                                        cx.notify();
                                                    }
                                                })),
                                        ),
                                )
                            }),
                    ),
            )
    }

    fn render_viewport(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let sink_for_canvas = Rc::clone(&self.preview_sink);
        let has_frame = self.preview_sink.borrow().has_frame();
        let mode_lbl = self.preview_sink.borrow().mode_label();

        let is_rec = matches!(self.recording_state, RecordingState::Active { .. });
        let rec_paused = matches!(
            self.recording_state,
            RecordingState::Active { paused: true, .. }
        );
        let rec_timer_txt = match &self.recording_state {
            RecordingState::Active {
                elapsed_ms, paused, ..
            } => {
                let secs = elapsed_ms / 1000;
                Some((format!("{:02}:{:02}", secs / 60, secs % 60), *paused))
            }
            _ => None,
        };

        let vcam_any = self.vcam_state.pipewire_active || self.vcam_state.loopback_active.is_some();

        let hud_txt = format!(
            "{:.1} fps  |  {:.1} ms latency  |  {} dropped  |  decode {:.1} ms  |  GPU {:.1} ms  |  {}",
            self.stats.output_fps,
            self.stats.latency_ms,
            self.stats.dropped_frames,
            self.stats.decode_ms,
            self.stats.gpu_ms,
            mode_lbl
        );

        let video_canvas = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                sink_for_canvas.borrow().paint(window, bounds);
            },
        )
        .size_full();

        let dock_bg = cx.theme().background.opacity(0.94);
        let border = cx.theme().border;
        let danger = cx.theme().danger;
        let success = cx.theme().success;
        let warning = cx.theme().warning;
        let viewport_surround = if self.dark_mode {
            rgb(0x09090b)
        } else {
            rgb(0x1c1917)
        };
        let cam_connected = self.active_device.is_some();

        div()
            .flex_1()
            .h_full()
            .relative()
            .bg(viewport_surround)
            .overflow_hidden()
            .child(video_canvas)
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
            // Top telemetry & live status badges
            .child(
                div()
                    .absolute()
                    .top_3()
                    .left_3()
                    .right_3()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .when(self.show_hud, |d| {
                                d.child(
                                    div()
                                        .px_3()
                                        .py_1p5()
                                        .rounded_lg()
                                        .bg(rgba(0x111111e0))
                                        .border_1()
                                        .border_color(rgba(0x323232cc))
                                        .text_xs()
                                        .text_color(rgb(0xe5e5e5))
                                        .child(hud_txt),
                                )
                            })
                            .when(self.effects_chain.split_compare, |d| {
                                d.child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .px_2p5()
                                        .py_1()
                                        .rounded_lg()
                                        .bg(rgba(0x111111e0))
                                        .border_1()
                                        .border_color(rgba(0x323232cc))
                                        .text_xs()
                                        .text_color(rgb(0xfcd34d))
                                        .child(Icon::new(IconName::Columns2).xsmall())
                                        .child("Original / Effects"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .when(vcam_any, |d| {
                                d.child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .px_2p5()
                                        .py_1()
                                        .rounded_full()
                                        .bg(rgba(0x111111e0))
                                        .border_1()
                                        .border_color(success.opacity(0.6))
                                        .text_xs()
                                        .font_medium()
                                        .text_color(rgb(0xd1fae5))
                                        .child(div().size(px(7.0)).rounded_full().bg(success))
                                        .child(if self.vcam_state.paused {
                                            "Virtual Cam Paused"
                                        } else {
                                            "Virtual Cam Live"
                                        }),
                                )
                            })
                            .when_some(rec_timer_txt, |d, (timer, paused)| {
                                d.child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .px_3()
                                        .py_1()
                                        .rounded_full()
                                        .bg(if paused { warning } else { danger })
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(rgb(0xffffff))
                                        .child(div().size(px(7.0)).rounded_full().bg(rgb(0xffffff)))
                                        .child(if paused {
                                            format!("Paused {timer}")
                                        } else {
                                            format!("REC {timer}")
                                        }),
                                )
                            }),
                    ),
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
            // Toast notification banner
            .when_some(self.toast_message.clone(), |el, (msg, is_err)| {
                let toast_border = if is_err { danger } else { border };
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
                                    Icon::new(if is_err {
                                        IconName::TriangleAlert
                                    } else {
                                        IconName::Info
                                    })
                                    .small(),
                                )
                                .child(msg),
                        )
                        .child(
                            Button::new("dismiss-toast")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .tooltip("Dismiss")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toast_message = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            // Bottom floating shutter & view control dock (icon-driven)
            .child(
                div()
                    .absolute()
                    .bottom_3()
                    .left_0()
                    .right_0()
                    .h_flex()
                    .justify_center()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .px_3()
                            .py_1p5()
                            .rounded_2xl()
                            .bg(dock_bg)
                            .border_1()
                            .border_color(border)
                            // Primary shutter cluster: Camera icon (Snapshot) & Video icon (Record)
                            .child(
                                Button::new("tb-snap")
                                    .primary()
                                    .icon(IconName::Camera)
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
                                    .icon(if is_rec {
                                        IconName::CircleStop
                                    } else {
                                        IconName::Video
                                    })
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
                            // Subtle divider separating capture shutter from output & preview toggles
                            .child(div().w(px(1.0)).h(px(20.0)).mx_1().bg(border))
                            .child({
                                let b = Button::new("tb-cam-release")
                                    .icon(if cam_connected {
                                        IconName::CameraOff
                                    } else {
                                        IconName::Camera
                                    })
                                    .accessibility_label(if cam_connected {
                                        "Release camera for OBS or browser"
                                    } else {
                                        "Reconnect camera"
                                    })
                                    .tooltip(if cam_connected {
                                        "Release camera so OBS or browser can use it"
                                    } else {
                                        "Reconnect camera"
                                    });
                                let b = if !cam_connected {
                                    b.primary()
                                } else {
                                    b.ghost()
                                };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_camera_connection(cx);
                                }))
                            })
                            .child({
                                let b = Button::new("tb-vcam")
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
                                    .icon(IconName::Columns2)
                                    .selected(sp)
                                    .accessibility_label("Split A/B comparison")
                                    .tooltip_with_action(
                                        "Compare original vs effects",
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
                                    .ghost()
                                    .icon(if self.compact_mode {
                                        IconName::Minimize2
                                    } else {
                                        IconName::Maximize2
                                    })
                                    .accessibility_label("Toggle focus view")
                                    .tooltip_with_action(
                                        if self.compact_mode {
                                            "Show side panels"
                                        } else {
                                            "Focus preview (hide panels)"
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
            .map_or_else(|| "No active stream".to_owned(), |f| f.to_string());

        let mut vcam_parts = Vec::new();
        if self.vcam_state.pipewire_active {
            vcam_parts.push("PipeWire".to_owned());
        }
        if let Some(lb) = &self.vcam_state.loopback_active {
            vcam_parts.push(lb.clone());
        }
        let vcam_active = !vcam_parts.is_empty();
        let vcam_summary = if !vcam_active {
            "Virtual cam off".to_owned()
        } else if self.vcam_state.paused {
            format!("Virtual cam: {} (paused)", vcam_parts.join(" + "))
        } else {
            format!("Virtual cam: {}", vcam_parts.join(" + "))
        };

        let rec_summary = match &self.recording_state {
            RecordingState::Idle => "Recorder ready".to_owned(),
            RecordingState::Active {
                elapsed_ms,
                encoder_name,
                frames_dropped,
                paused,
                ..
            } => {
                let s = elapsed_ms / 1000;
                format!(
                    "Recording {:02}:{:02} ({}{})",
                    s / 60,
                    s % 60,
                    encoder_name,
                    if *paused {
                        ", paused"
                    } else if *frames_dropped > 0 {
                        ", drops detected"
                    } else {
                        ""
                    }
                )
            }
            RecordingState::Error(e) => format!("Recorder error: {e}"),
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

        div()
            .h(px(30.0))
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
                    .gap_3()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .text_color(fg)
                            .child(Icon::new(IconName::Camera).xsmall())
                            .child(fmt_summary),
                    )
                    .child(div().w(px(1.0)).h(px(12.0)).bg(border))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .when(vcam_active, |d| d.text_color(fg))
                            .child(div().size(px(6.0)).rounded_full().bg(if vcam_active {
                                success
                            } else {
                                muted.opacity(0.45)
                            }))
                            .child(vcam_summary),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_3()
                    .child(rec_summary)
                    .child(div().w(px(1.0)).h(px(12.0)).bg(border))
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
                            .child(
                                div()
                                    .w(px(52.0))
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
                                    ),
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
        // 1. Drain latest preview frame onto GPUI's WgpuContext / DynamicTexture
        {
            let mut sink = self.preview_sink.borrow_mut();
            sink.sync_gpu_context(&self.engine);
            if let Some(frame) = self.engine.preview_mailbox().take_latest() {
                sink.present(window, frame, &self.engine);
            }
        }

        let compact = self.compact_mode;

        div()
            .key_context("LeCamRoot")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &TakeSnapshotAction, _, _| {
                this.trigger_snapshot();
            }))
            .on_action(cx.listener(|this, _: &ToggleRecordAction, _, _| {
                this.toggle_recording();
            }))
            .on_action(cx.listener(|this, _: &ToggleVcamAction, _, cx| {
                this.toggle_quick_vcam(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleMirrorAction, _, cx| {
                this.effects_chain.mirror_horizontal = !this.effects_chain.mirror_horizontal;
                this.push_effects_chain(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSplitCompareAction, _, cx| {
                this.effects_chain.split_compare = !this.effects_chain.split_compare;
                this.push_effects_chain(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCompactAction, _, cx| {
                this.compact_mode = !this.compact_mode;
                this.persist_ui_prefs();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleHudAction, _, cx| {
                this.show_hud = !this.show_hud;
                this.persist_ui_prefs();
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &QuitAction, _, cx| {
                cx.quit();
            }))
            .size_full()
            .v_flex()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .h_flex()
                    .overflow_hidden()
                    .when(!compact, |el| el.child(self.render_sidebar(window, cx)))
                    .child(self.render_viewport(cx))
                    .when(!compact, |el| el.child(self.render_inspector(window, cx))),
            )
            .when(!compact, |el| el.child(self.render_status_bar(cx)))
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
