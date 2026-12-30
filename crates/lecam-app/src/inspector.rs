use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        scroll::Scrollbar,
        slider::Slider,
        switch::Switch,
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};
use lecam_config::{CompositionGuide, ConfigStore, PanelSide};
use lecam_core::{
    AiModelKind, ContainerFormat, ControlGroup, ControlKind, EffectCategory, EffectNodeSpec,
    Fraction, FrameFormat, FramingTightness, ModelDownloadState, ParamKind, ParamValue,
    RecordingState, SnapshotFormat, TrackingSpeed, VideoCodecPref,
};
use lecam_engine::Command;
use lecam_output::rnnoise_available;
#[cfg(target_os = "windows")]
use lecam_output::{is_windows_vcam_registered, register_windows_vcam_dll};
#[cfg(target_os = "linux")]
use lecam_output::{
    load_v4l2loopback_via_pkexec, v4l2loopback_modprobe_command,
    v4l2loopback_persistent_config_snippet,
};

use crate::{
    app::{InspectorHighlight, InspectorTab, LeCamApp, NumericEditTarget},
    help_copy::{control_description, effect_description, effect_param_description},
    settings_modal::SettingsTab,
};

impl LeCamApp {
    pub(crate) fn render_inspector(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let border = cx.theme().border;
        let bg = cx.theme().sidebar;
        let fg = cx.theme().foreground;
        let track_bg = cx.theme().tab_bar;

        let tabs = [
            (InspectorTab::Camera, "Camera"),
            (InspectorTab::Effects, "Effects"),
            (InspectorTab::Output, "Output"),
            (InspectorTab::Presets, "Presets"),
        ];

        let active_tab = self.active_tab;
        let dock_dragging = self.dragging_panel_dock;
        let accent = cx.theme().primary;
        let dock_grip = div()
            .id("panel-dock-grip")
            .flex_shrink_0()
            .h_full()
            .px_1()
            .py_1()
            .rounded_md()
            .cursor_grab()
            .flex()
            .items_center()
            .justify_center()
            .bg(if dock_dragging {
                accent.opacity(0.24)
            } else {
                transparent_black()
            })
            .hover(|s| s.bg(cx.theme().muted))
            .tooltip(|window, cx| {
                Tooltip::new("Drag to dock sidebar Left or Right").build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.dragging_panel_dock = true;
                    this.panel_dock_target = Some(this.panel_side);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                Icon::new(IconName::GripVertical)
                    .xsmall()
                    .text_color(if dock_dragging {
                        accent
                    } else {
                        cx.theme().muted_foreground
                    }),
            );

        let tab_bar = div()
            .px_2p5()
            .py_2p5()
            .border_b_1()
            .border_color(border)
            .h_flex()
            .items_center()
            .gap_1()
            .child(dock_grip)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_flex()
                    .gap_1()
                    .p_1()
                    .rounded_lg()
                    .bg(track_bg)
                    .children(tabs.into_iter().enumerate().map(|(idx, (tab, label))| {
                        let selected = tab == active_tab;
                        let btn = Button::new(("insp-tab", idx))
                            .small()
                            .flex_1()
                            .label(label)
                            .selected(selected);
                        let btn = if selected { btn.primary() } else { btn.ghost() };
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            this.active_tab = tab;
                            this.highlighted_inspector = None;
                            this.pending_inspector_scroll = false;
                            this.inspector_scroll.set_offset(point(px(0.0), px(0.0)));
                            this.sync_mic_monitor();
                            if tab == InspectorTab::Presets && this.preset_swatches.is_empty() {
                                this.engine.send(Command::GeneratePresetSwatches);
                            }
                            cx.notify();
                        }))
                    })),
            );

        let body: AnyElement = match self.active_tab {
            InspectorTab::Camera => self.render_camera_tab(window, cx).into_any_element(),
            InspectorTab::Effects => self.render_effects_tab(window, cx).into_any_element(),
            InspectorTab::Output => self.render_output_tab(window, cx).into_any_element(),
            InspectorTab::Presets => self.render_presets_tab(cx).into_any_element(),
        };

        if self.pending_inspector_scroll {
            self.pending_inspector_scroll = false;
            self.inspector_scroll_anchor.scroll_to(window, cx);
        }

        let panel_w = self.panel_width.clamp(320.0, 640.0);
        let panel_on_left = self.panel_side == PanelSide::Left;

        div()
            .w(px(panel_w))
            .h_full()
            .flex_shrink_0()
            .v_flex()
            .bg(bg)
            .text_color(fg)
            .when(panel_on_left, |d| d.border_r_1())
            .when(!panel_on_left, |d| d.border_l_1())
            .border_color(border)
            .child(tab_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("inspector-scroll")
                            .size_full()
                            .p_3()
                            .v_flex()
                            .gap_3()
                            .overflow_y_scroll()
                            .track_scroll(&self.inspector_scroll)
                            .child(body),
                    )
                    .child(Scrollbar::vertical(&self.inspector_scroll)),
            )
    }

    /// Clean, sophisticated **Camera** tab:
    /// - Capture Mode & Framing Assist upfront (Resolution, FPS, Guides, Zebras, Histogram)
    /// - Genuine **Hardware V4L2 Controls** with calibrated precision sliders + manual entry + info tips
    /// - Niche Pixel Format & Diagnostics tucked cleanly in a collapsible footer
    fn render_camera_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let card_bg = cx.theme().background;
        let border = cx.theme().border;

        let Some(active_fmt) = self.active_format else {
            return div()
                .p_3()
                .rounded_xl()
                .bg(card_bg)
                .border_1()
                .border_color(border)
                .v_flex()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("No active camera. Select or reconnect a source in the top bar."),
                )
                .child(
                    div().h_flex().gap_1p5().child(
                        Button::new("cam-empty-rescan")
                            .xsmall()
                            .outline()
                            .icon(IconName::RefreshCw)
                            .label("Rescan cameras")
                            .on_click(cx.listener(|this, _, _, _| {
                                this.engine.send(Command::RefreshDevices);
                            })),
                    ),
                );
        };

        let formats = self.formats.clone();
        let cur_fourcc = active_fmt.fourcc;
        let cur_size = (active_fmt.width, active_fmt.height);
        let cur_fps = active_fmt.interval.fps_rounded();
        let active_fcap = formats.iter().find(|f| f.fourcc == cur_fourcc);

        let res_buttons: Vec<AnyElement> = active_fcap
            .map(|fcap| {
                fcap.sizes
                    .iter()
                    .enumerate()
                    .map(|(idx, sz)| {
                        let w = sz.width;
                        let h = sz.height;
                        let selected = (w, h) == cur_size;
                        let interval = sz
                            .intervals
                            .iter()
                            .copied()
                            .find(|i| i.fps_rounded() == cur_fps)
                            .or_else(|| sz.intervals.first().copied())
                            .unwrap_or_else(|| Fraction::from_fps(30));
                        let btn = Button::new(("fmt-res", idx))
                            .xsmall()
                            .label(format!("{w}×{h}"))
                            .selected(selected);
                        let btn = if selected {
                            btn.primary()
                        } else {
                            btn.outline()
                        };
                        btn.on_click(cx.listener(move |this, _, _, _| {
                            this.engine.send(Command::SetFormat(FrameFormat {
                                fourcc: cur_fourcc,
                                width: w,
                                height: h,
                                interval,
                                colorspace: Default::default(),
                            }));
                        }))
                        .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();

        let fps_buttons: Vec<AnyElement> = active_fcap
            .and_then(|fcap| fcap.sizes.iter().find(|s| (s.width, s.height) == cur_size))
            .map(|sz| {
                sz.intervals
                    .iter()
                    .enumerate()
                    .map(|(idx, &interval)| {
                        let selected =
                            interval == active_fmt.interval || interval.fps_rounded() == cur_fps;
                        let btn = Button::new(("fmt-fps", idx))
                            .xsmall()
                            .label(interval.fps_label())
                            .selected(selected);
                        let btn = if selected {
                            btn.primary()
                        } else {
                            btn.outline()
                        };
                        btn.on_click(cx.listener(move |this, _, _, _| {
                            this.engine.send(Command::SetFormat(FrameFormat {
                                fourcc: cur_fourcc,
                                width: cur_size.0,
                                height: cur_size.1,
                                interval,
                                colorspace: Default::default(),
                            }));
                        }))
                        .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();

        let guide_options = [
            (CompositionGuide::Off, "Off"),
            (CompositionGuide::RuleOfThirds, "Thirds"),
            (CompositionGuide::Crosshair, "Center"),
            (CompositionGuide::Portrait9x16, "9:16"),
        ];
        let guide_buttons: Vec<AnyElement> = guide_options
            .into_iter()
            .enumerate()
            .map(|(i, (mode, lbl))| {
                let sel = self.composition_guide == mode;
                let btn = Button::new(("guide-mode", i))
                    .xsmall()
                    .label(lbl)
                    .selected(sel);
                let btn = if sel { btn.primary() } else { btn.outline() };
                btn.on_click(cx.listener(move |this, _, _, cx| {
                    this.composition_guide = mode;
                    this.persist_ui_prefs();
                    cx.notify();
                }))
                .into_any_element()
            })
            .collect();

        let hl_capture = self.highlighted_inspector == Some(InspectorHighlight::CameraCapture);
        let mode_card = section_card(cx, "Capture & framing")
            .id("insp-anchor-capture")
            .anchor_scroll(hl_capture.then(|| self.inspector_scroll_anchor.clone()))
            .when(hl_capture, |d| d.border_color(cx.theme().primary.opacity(0.75)))
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(muted)
                            .child("Resolution")
                            .child(info_tip(
                                "info-cam-res",
                                "Sensor capture dimensions. Higher resolutions sharpen details; 720p uses less USB bandwidth and CPU.",
                            )),
                    )
                    .child(div().h_flex().flex_wrap().gap_1().children(res_buttons)),
            )
            .when(!fps_buttons.is_empty(), |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .text_color(muted)
                                .child("Frame rate")
                                .child(info_tip(
                                    "info-cam-fps",
                                    "Target frames per second requested from the camera sensor. Higher FPS looks smoother in good lighting.",
                                )),
                        )
                        .child(div().h_flex().flex_wrap().gap_1().children(fps_buttons)),
                )
            })
            .child(
                div()
                    .pt_1()
                    .border_t_1()
                    .border_color(border.opacity(0.5))
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(muted)
                            .child("Framing guide")
                            .child(info_tip(
                                "info-cam-guides",
                                "Non-recorded composition guides overlaid on your preview only — never baked into recordings or virtual camera.",
                            )),
                    )
                    .child(div().h_flex().flex_wrap().gap_1().children(guide_buttons)),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(muted)
                            .child("Exposure assist")
                            .child(info_tip(
                                "info-cam-assist",
                                "Preview-only visual tools: Zebras mark blown-out highlights (>94% brightness), and Histogram graphs live luminance.",
                            )),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .gap_1()
                            .child({
                                let on = self.show_zebras;
                                let b = Button::new("assist-zebras")
                                    .xsmall()
                                    .icon(IconName::Contrast)
                                    .label("Zebras")
                                    .tooltip(
                                        "Highlight overexposed areas (>94% luma) in preview only",
                                    )
                                    .selected(on);
                                let b = if on { b.primary() } else { b.outline() };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.show_zebras = !this.show_zebras;
                                    this.engine.send(Command::SetZebraEnabled(this.show_zebras));
                                    this.persist_ui_prefs();
                                    cx.notify();
                                }))
                            })
                            .child({
                                let on = self.show_histogram;
                                let b = Button::new("assist-histogram")
                                    .xsmall()
                                    .icon(IconName::ChartBar)
                                    .label("Histogram")
                                    .tooltip("Show live 10 Hz luminance histogram in preview")
                                    .selected(on);
                                let b = if on { b.primary() } else { b.outline() };
                                b.on_click(cx.listener(|this, _, _, cx| {
                                    this.show_histogram = !this.show_histogram;
                                    this.engine
                                        .send(Command::SetHistogramEnabled(this.show_histogram));
                                    this.persist_ui_prefs();
                                    cx.notify();
                                }))
                            }),
                    ),
            );

        // Lens, sensor & framing hardware controls live in Camera;
        // Image & White Balance tuning live in Effects alongside GPU color looks.
        let lens_groups = [
            ControlGroup::Exposure,
            ControlGroup::Focus,
            ControlGroup::Gain,
            ControlGroup::Zoom,
            ControlGroup::PanTilt,
            ControlGroup::Power,
            ControlGroup::Other,
        ];
        let (group_cards, lens_modified_count) =
            self.render_hardware_control_groups(&lens_groups, window, cx);
        let has_image_tuning_ctrls = self.controls.iter().any(|c| {
            !c.is_software && matches!(c.group, ControlGroup::Image | ControlGroup::WhiteBalance)
        });

        // Niche Pixel Format & Diagnostics link tucked cleanly into a collapsible card
        let details_open = self.show_camera_details;
        let details_body: Option<AnyElement> = if details_open {
            let fmt_buttons: Vec<AnyElement> = formats
                .iter()
                .enumerate()
                .map(|(idx, fcap)| {
                    let fourcc = fcap.fourcc;
                    let selected = fourcc == cur_fourcc;
                    let first_size = fcap
                        .sizes
                        .iter()
                        .find(|s| (s.width, s.height) == cur_size)
                        .or_else(|| fcap.sizes.last())
                        .cloned();
                    let btn = Button::new(("fmt-fourcc", idx))
                        .xsmall()
                        .label(fourcc.to_string())
                        .tooltip(fcap.description.clone())
                        .disabled(!fourcc.is_supported_by_pipeline())
                        .selected(selected);
                    let btn = if selected {
                        btn.primary()
                    } else {
                        btn.outline()
                    };
                    btn.on_click(cx.listener(move |this, _, _, _| {
                        if let Some(sz) = &first_size {
                            let interval = sz
                                .intervals
                                .first()
                                .copied()
                                .unwrap_or_else(|| Fraction::from_fps(30));
                            this.engine.send(Command::SetFormat(FrameFormat {
                                fourcc,
                                width: sz.width,
                                height: sz.height,
                                interval,
                                colorspace: Default::default(),
                            }));
                        }
                    }))
                    .into_any_element()
                })
                .collect();

            Some(
                div()
                    .pt_2()
                    .v_flex()
                    .gap_2p5()
                    .border_t_1()
                    .border_color(border.opacity(0.6))
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Pixel format (FourCC)")
                                    .child(info_tip(
                                        "info-cam-fourcc",
                                        "Raw sensor wire format. MJPG unlocks higher FPS over USB 2.0; YUYV/NV12 are uncompressed.",
                                    )),
                            )
                            .child(div().h_flex().flex_wrap().gap_1().children(fmt_buttons)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                Button::new("cam-open-diagnostics")
                                    .xsmall()
                                    .outline()
                                    .icon(IconName::Activity)
                                    .label("Hardware info, FPS test & logs")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_settings_modal(SettingsTab::Diagnostics, cx);
                                    })),
                            )
                            .child(
                                Button::new("cam-rescan-inline")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::RefreshCw)
                                    .tooltip("Rescan connected cameras")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.engine.send(Command::RefreshDevices);
                                        this.show_toast("Rescanned video devices".to_owned(), false, cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        let hl_details = self.highlighted_inspector == Some(InspectorHighlight::CameraDetails);
        let details_card = div()
            .id("insp-anchor-details")
            .anchor_scroll(hl_details.then(|| self.inspector_scroll_anchor.clone()))
            .when(hl_details, |d| {
                d.border_color(cx.theme().primary.opacity(0.75))
            })
            .v_flex()
            .p_3()
            .rounded_xl()
            .bg(card_bg)
            .border_1()
            .border_color(border)
            .child(collapsible_header(
                "toggle-cam-details",
                "Pixel format & diagnostics",
                &format!("{cur_fourcc}"),
                details_open,
                cx,
                cx.listener(|this, _, _, cx| {
                    this.show_camera_details = !this.show_camera_details;
                    cx.notify();
                }),
            ))
            .when_some(details_body, |el, b| el.child(b));

        let any_hw_modified = lens_modified_count > 0;

        // Smart Auto-Framing (Center Stage) card — on-demand UltraFace-320 face-tracking PTZ
        let af_enabled = self.auto_frame.enabled;
        let af_state = self.ai_models_status.ultraface.clone();
        let af_ready = af_state == ModelDownloadState::Ready;
        let af_downloading = af_state == ModelDownloadState::Downloading;
        let af_headroom = self.auto_frame.headroom;
        let af_headroom_mod = (af_headroom - 0.12).abs() > 0.005;
        let af_headroom_slider = self.ensure_auto_frame_headroom_slider(af_headroom, window, cx);
        let is_editing_headroom =
            self.active_numeric_edit.as_ref() == Some(&NumericEditTarget::AutoFrameHeadroom);
        let well_bg = cx.theme().muted;
        let primary = cx.theme().primary;

        let auto_frame_card = div()
            .v_flex()
            .gap_2()
            .p_3()
            .rounded_xl()
            .bg(card_bg)
            .border_1()
            .border_color(if af_enabled {
                primary.opacity(0.6)
            } else {
                border
            })
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .font_semibold()
                            .child(Icon::new(IconName::Sparkles).xsmall())
                            .child("Smart Auto-Framing")
                            .child(info_tip(
                                "info-ai-autoframe",
                                "Center Stage face-tracking Digital PTZ powered by UltraFace-320 (pure Rust, ~1.3 MB downloaded on demand). Automatically frames solo or group faces with smooth spring motion.",
                            )),
                    )
                    .child(
                        Switch::new("ai-autoframe-sw")
                            .checked(af_enabled)
                            .disabled(af_downloading)
                            .accessibility_label("Enable Smart Auto-Framing")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.request_enable_auto_frame(*checked, cx);
                            })),
                    ),
            )
            .when(!af_ready, |el| {
                el.child(
                    div()
                        .p_2()
                        .rounded_lg()
                        .bg(well_bg)
                        .border_1()
                        .border_color(border)
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted)
                                .child(if af_downloading {
                                    "Downloading UltraFace model & verifying SHA-256…"
                                } else {
                                    "Optional on-demand model (1.3 MB, SHA-256 verified)"
                                }),
                        )
                        .child(
                            Button::new("ai-dl-ultraface-inline")
                                .xsmall()
                                .primary()
                                .disabled(af_downloading)
                                .label(if af_downloading {
                                    "Downloading…"
                                } else {
                                    "Download & enable"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_enable_auto_frame(true, cx);
                                })),
                        ),
                )
            })
            .when(af_ready && af_enabled, |el| {
                let dec_hr = (af_headroom - 0.02).clamp(0.0, 0.35);
                let inc_hr = (af_headroom + 0.02).clamp(0.0, 0.35);
                el.child(
                    div()
                        .pt_1p5()
                        .border_t_1()
                        .border_color(border.opacity(0.55))
                        .v_flex()
                        .gap_2()
                        .child(
                            div()
                                .v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("Framing tightness")
                                        .child(info_tip(
                                            "info-af-tight",
                                            "Controls how tightly the camera crops around your face (Wide, Medium, or Close).",
                                        )),
                                )
                                .child(div().h_flex().gap_1().children(
                                    [
                                        FramingTightness::Wide,
                                        FramingTightness::Medium,
                                        FramingTightness::Close,
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, t)| {
                                        let sel = self.auto_frame.tightness == t;
                                        let b = Button::new(("af-tight", i))
                                            .xsmall()
                                            .selected(sel)
                                            .label(t.label());
                                        let b = if sel { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.auto_frame.tightness = t;
                                            this.engine
                                                .send(Command::SetAutoFrame(this.auto_frame));
                                            cx.notify();
                                        }))
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("Tracking speed")
                                        .child(info_tip(
                                            "info-af-speed",
                                            "Controls spring responsiveness: Calm for slow cinematic glides, Balanced for calls, Snappy for standing presentations.",
                                        )),
                                )
                                .child(div().h_flex().gap_1().children(
                                    [
                                        TrackingSpeed::Calm,
                                        TrackingSpeed::Balanced,
                                        TrackingSpeed::Snappy,
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, sp)| {
                                        let sel = self.auto_frame.speed == sp;
                                        let b = Button::new(("af-speed", i))
                                            .xsmall()
                                            .selected(sel)
                                            .label(sp.label());
                                        let b = if sel { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.auto_frame.speed = sp;
                                            this.engine
                                                .send(Command::SetAutoFrame(this.auto_frame));
                                            cx.notify();
                                        }))
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .text_xs()
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1()
                                                .text_color(muted)
                                                .when(af_headroom_mod, |d| d.child(modified_dot()))
                                                .child("Headroom")
                                                .child(info_tip(
                                                    "info-af-headroom",
                                                    "Vertical eye-line offset above center. Higher values leave more room below your shoulders.",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_0p5()
                                                .child(
                                                    Button::new("af-hr-dec")
                                                        .xsmall()
                                                        .ghost()
                                                        .disabled(af_headroom <= 0.001)
                                                        .icon(IconName::Minus)
                                                        .tooltip("Decrease headroom (-0.02)")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.auto_frame.headroom = dec_hr;
                                                                this.engine.send(
                                                                    Command::SetAutoFrame(
                                                                        this.auto_frame,
                                                                    ),
                                                                );
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                                .child(if is_editing_headroom {
                                                    div()
                                                        .w(px(58.0))
                                                        .key_context("LeCamTextInput")
                                                        .child(
                                                            Input::new(&self.numeric_edit_input)
                                                                .xsmall(),
                                                        )
                                                        .into_any_element()
                                                } else {
                                                    let val_str = format!("{af_headroom:.2}");
                                                    let init_str = val_str.clone();
                                                    Button::new("af-hr-val")
                                                        .xsmall()
                                                        .outline()
                                                        .label(val_str)
                                                        .tooltip("Click to type exact headroom")
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.begin_numeric_edit(
                                                                    NumericEditTarget::AutoFrameHeadroom,
                                                                    init_str.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .into_any_element()
                                                })
                                                .child(
                                                    Button::new("af-hr-inc")
                                                        .xsmall()
                                                        .ghost()
                                                        .disabled(af_headroom >= 0.349)
                                                        .icon(IconName::Plus)
                                                        .tooltip("Increase headroom (+0.02)")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.auto_frame.headroom = inc_hr;
                                                                this.engine.send(
                                                                    Command::SetAutoFrame(
                                                                        this.auto_frame,
                                                                    ),
                                                                );
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new("af-hr-reset")
                                                        .xsmall()
                                                        .ghost()
                                                        .disabled(!af_headroom_mod)
                                                        .icon(IconName::RotateCcw)
                                                        .tooltip("Reset headroom to 0.12")
                                                        .on_click(cx.listener(
                                                            |this, _, _, cx| {
                                                                this.auto_frame.headroom = 0.12;
                                                                this.engine.send(
                                                                    Command::SetAutoFrame(
                                                                        this.auto_frame,
                                                                    ),
                                                                );
                                                                cx.notify();
                                                            },
                                                        )),
                                                ),
                                        ),
                                )
                                .child(Slider::new(&af_headroom_slider))
                                .child(render_calibrated_scale(0.0, 0.35, 0.02, 0.12, "", cx)),
                        ),
                )
            });

        div()
            .v_flex()
            .gap_3()
            .child(mode_card)
            .child(auto_frame_card)
            .when(!group_cards.is_empty(), |el| {
                el.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .font_semibold()
                                .text_color(muted)
                                .child("Lens & sensor controls")
                                .child(info_tip(
                                    "info-hw-ctrls",
                                    "Direct camera lens, exposure, focus, and sensor controls exposed by your device driver. Brightness, Contrast, Sharpness & White Balance live in Effects.",
                                )),
                        )
                        .child(
                            Button::new("reset-all-ctrls")
                                .xsmall()
                                .ghost()
                                .disabled(!any_hw_modified)
                                .icon(IconName::RotateCcw)
                                .label("Reset all")
                                .on_click(cx.listener(|this, _, _, _| {
                                    this.engine.send(Command::ResetAllControls);
                                })),
                        ),
                )
            })
            .children(group_cards)
            .when(has_image_tuning_ctrls, |el| {
                el.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .p_2p5()
                        .rounded_xl()
                        .bg(card_bg)
                        .border_1()
                        .border_color(border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .child("Brightness, Contrast, Sharpness & WB"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("Moved to Effects alongside color looks"),
                                ),
                        )
                        .child(
                            Button::new("cam-jump-fx-image")
                                .xsmall()
                                .outline()
                                .label("Effects →")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_fx_hw_image = true;
                                    this.jump_inspector(
                                        InspectorTab::Effects,
                                        InspectorHighlight::EffectsHwImage,
                                        cx,
                                    );
                                })),
                        ),
                )
            })
            .child(details_card)
    }

    /// Renders hardware V4L2 control groups as section cards, returning `(cards, modified_count)`.
    fn render_hardware_control_groups(
        &mut self,
        groups: &[ControlGroup],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, usize) {
        let muted = cx.theme().muted_foreground;
        let hw_controls: Vec<_> = self
            .controls
            .iter()
            .filter(|c| !c.is_software && groups.contains(&c.group))
            .cloned()
            .collect();

        let modified_count = hw_controls
            .iter()
            .filter(|c| c.flags.is_writable() && c.value != c.default)
            .count();

        let mut group_cards: Vec<AnyElement> = Vec::new();
        for &grp in groups {
            let items: Vec<_> = hw_controls
                .iter()
                .filter(|c| c.group == grp)
                .cloned()
                .collect();
            if items.is_empty() {
                continue;
            }

            let mut rows: Vec<AnyElement> = Vec::new();
            let primary = cx.theme().primary;
            for ctrl in items {
                let id = ctrl.id;
                let writable = ctrl.flags.is_writable();
                let is_default = ctrl.value == ctrl.default;
                let desc = control_description(&ctrl.slug, ctrl.group);
                let is_hl = self.highlighted_inspector == Some(InspectorHighlight::Control(id));
                let anchor = is_hl.then(|| self.inspector_scroll_anchor.clone());
                let prev_len = rows.len();

                match &ctrl.kind {
                    ControlKind::Integer { min, max, step } => {
                        let min_v = *min;
                        let max_v = *max;
                        let step_v = (*step).max(1);
                        let cur_v = ctrl.value;
                        let def_v = ctrl.default;
                        let slider_entity =
                            self.ensure_control_slider(id, min_v, max_v, step_v, cur_v, window, cx);
                        let edit_target = NumericEditTarget::Control(id);
                        let is_editing = self.active_numeric_edit.as_ref() == Some(&edit_target);
                        let dec_val = (cur_v - step_v).clamp(min_v, max_v);
                        let inc_val = (cur_v + step_v).clamp(min_v, max_v);

                        let label_side = div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .when(!is_default && writable, |d| d.child(modified_dot()))
                            .when(!writable, |d| {
                                d.child(Icon::new(IconName::Lock).xsmall().text_color(muted))
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .when(!writable, |d| d.text_color(muted))
                                    .child(ctrl.name.clone()),
                            )
                            .child(info_tip(("info-ctrl", id as usize), desc))
                            .when(!writable, |d| d.child(disabled_reason_pill(cx, "auto")));

                        let value_side = div()
                            .h_flex()
                            .items_center()
                            .gap_0p5()
                            .flex_shrink_0()
                            .child(
                                Button::new(("ctrl-dec", id as usize))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!writable || cur_v <= min_v)
                                    .icon(IconName::Minus)
                                    .tooltip(format!("Decrease by 1 level (-{step_v})"))
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        this.engine
                                            .send(Command::SetControl { id, value: dec_val });
                                    })),
                            )
                            .child(if is_editing {
                                div()
                                    .w(px(58.0))
                                    .key_context("LeCamTextInput")
                                    .child(Input::new(&self.numeric_edit_input).xsmall())
                                    .into_any_element()
                            } else {
                                let target_click = edit_target.clone();
                                let init_str = cur_v.to_string();
                                Button::new(("ctrl-val", id as usize))
                                    .xsmall()
                                    .outline()
                                    .disabled(!writable)
                                    .label(format!("{cur_v}"))
                                    .tooltip("Click to type an exact value")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.begin_numeric_edit(
                                            target_click.clone(),
                                            init_str.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .into_any_element()
                            })
                            .child(
                                Button::new(("ctrl-inc", id as usize))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!writable || cur_v >= max_v)
                                    .icon(IconName::Plus)
                                    .tooltip(format!("Increase by 1 level (+{step_v})"))
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        this.engine
                                            .send(Command::SetControl { id, value: inc_val });
                                    })),
                            )
                            .child(
                                Button::new(("reset-ctrl", id as usize))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!writable || is_default)
                                    .when(!writable || is_default, |b| b.opacity(0.32))
                                    .icon(IconName::RotateCcw)
                                    .tooltip(format!("Reset to default ({def_v})"))
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        this.engine.send(Command::ResetControl { id });
                                    })),
                            );

                        rows.push(
                            div()
                                .v_flex()
                                .gap_1()
                                .py_1()
                                .when(!writable, |d| d.opacity(0.45))
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_1()
                                        .child(label_side)
                                        .child(value_side),
                                )
                                .child(Slider::new(&slider_entity).disabled(!writable))
                                .child(render_calibrated_scale(
                                    min_v as f32,
                                    max_v as f32,
                                    step_v as f32,
                                    def_v as f32,
                                    "",
                                    cx,
                                ))
                                .into_any_element(),
                        );
                    }
                    ControlKind::Boolean => {
                        let checked = ctrl.value != 0;
                        rows.push(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .py_0p5()
                                .when(!writable, |d| d.opacity(0.45))
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .when(!is_default && writable, |d| d.child(modified_dot()))
                                        .when(!writable, |d| {
                                            d.child(
                                                Icon::new(IconName::Lock)
                                                    .xsmall()
                                                    .text_color(muted),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_medium()
                                                .when(!writable, |d| d.text_color(muted))
                                                .child(ctrl.name.clone()),
                                        )
                                        .child(info_tip(("info-ctrl", id as usize), desc))
                                        .when(!writable, |d| {
                                            d.child(disabled_reason_pill(cx, "auto"))
                                        }),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .child(
                                            Button::new(("reset-ctrl", id as usize))
                                                .xsmall()
                                                .ghost()
                                                .disabled(!writable || is_default)
                                                .when(!writable || is_default, |b| b.opacity(0.32))
                                                .icon(IconName::RotateCcw)
                                                .tooltip("Reset to default")
                                                .on_click(cx.listener(move |this, _, _, _| {
                                                    this.engine.send(Command::ResetControl { id });
                                                })),
                                        )
                                        .child(
                                            Switch::new(("ctrl-sw", id as usize))
                                                .checked(checked)
                                                .disabled(!writable)
                                                .accessibility_label(ctrl.name.clone())
                                                .on_click(cx.listener(
                                                    move |this, checked: &bool, _, _| {
                                                        this.engine.send(Command::SetControl {
                                                            id,
                                                            value: i64::from(*checked),
                                                        });
                                                    },
                                                )),
                                        ),
                                )
                                .into_any_element(),
                        );
                    }
                    ControlKind::Menu(menu_items) => {
                        let cur = ctrl.value;
                        rows.push(
                            div()
                                .v_flex()
                                .gap_1()
                                .py_1()
                                .when(!writable, |d| d.opacity(0.45))
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1()
                                                .when(!is_default && writable, |d| {
                                                    d.child(modified_dot())
                                                })
                                                .when(!writable, |d| {
                                                    d.child(
                                                        Icon::new(IconName::Lock)
                                                            .xsmall()
                                                            .text_color(muted),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_medium()
                                                        .when(!writable, |d| d.text_color(muted))
                                                        .child(ctrl.name.clone()),
                                                )
                                                .child(info_tip(("info-ctrl", id as usize), desc))
                                                .when(!writable, |d| {
                                                    d.child(disabled_reason_pill(cx, "auto"))
                                                }),
                                        )
                                        .child(
                                            Button::new(("reset-ctrl", id as usize))
                                                .xsmall()
                                                .ghost()
                                                .disabled(!writable || is_default)
                                                .when(!writable || is_default, |b| b.opacity(0.32))
                                                .icon(IconName::RotateCcw)
                                                .tooltip("Reset to default")
                                                .on_click(cx.listener(move |this, _, _, _| {
                                                    this.engine.send(Command::ResetControl { id });
                                                })),
                                        ),
                                )
                                .child(div().h_flex().flex_wrap().gap_1().children(
                                    menu_items.iter().map(|mi| {
                                        let idx_val = i64::from(mi.index);
                                        let sel = cur == idx_val;
                                        let b = Button::new((
                                            "ctrl-menu",
                                            (id as usize).wrapping_mul(31) + mi.index as usize,
                                        ))
                                        .xsmall()
                                        .disabled(!writable)
                                        .selected(sel)
                                        .label(mi.label.clone());
                                        let b = if sel { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, _| {
                                            this.engine
                                                .send(Command::SetControl { id, value: idx_val });
                                        }))
                                    }),
                                ))
                                .into_any_element(),
                        );
                    }
                    ControlKind::IntegerMenu(int_items) => {
                        let cur = ctrl.value;
                        rows.push(
                            div()
                                .v_flex()
                                .gap_1()
                                .py_1()
                                .when(!writable, |d| d.opacity(0.45))
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1()
                                                .when(!is_default && writable, |d| {
                                                    d.child(modified_dot())
                                                })
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_medium()
                                                        .child(ctrl.name.clone()),
                                                )
                                                .child(info_tip(("info-ctrl", id as usize), desc)),
                                        )
                                        .child(
                                            Button::new(("reset-ctrl", id as usize))
                                                .xsmall()
                                                .ghost()
                                                .disabled(!writable || is_default)
                                                .when(!writable || is_default, |b| b.opacity(0.32))
                                                .icon(IconName::RotateCcw)
                                                .tooltip("Reset to default")
                                                .on_click(cx.listener(move |this, _, _, _| {
                                                    this.engine.send(Command::ResetControl { id });
                                                })),
                                        ),
                                )
                                .child(div().h_flex().flex_wrap().gap_1().children(
                                    int_items.iter().map(|(mi_idx, mi_val)| {
                                        let idx_val = i64::from(*mi_idx);
                                        let sel = cur == idx_val;
                                        let b = Button::new((
                                            "ctrl-imenu",
                                            (id as usize).wrapping_mul(31) + *mi_idx as usize,
                                        ))
                                        .xsmall()
                                        .disabled(!writable)
                                        .selected(sel)
                                        .label(format!("{mi_val}"));
                                        let b = if sel { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, _| {
                                            this.engine
                                                .send(Command::SetControl { id, value: idx_val });
                                        }))
                                    }),
                                ))
                                .into_any_element(),
                        );
                    }
                    ControlKind::Button => {
                        rows.push(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .py_1()
                                .when(!writable, |d| d.opacity(0.45))
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .font_medium()
                                        .child(ctrl.name.clone())
                                        .child(info_tip(("info-ctrl", id as usize), desc)),
                                )
                                .child(
                                    Button::new(("ctrl-btn", id as usize))
                                        .xsmall()
                                        .outline()
                                        .disabled(!writable)
                                        .label("Trigger")
                                        .on_click(cx.listener(move |this, _, _, _| {
                                            this.engine.send(Command::SetControl { id, value: 1 });
                                        })),
                                )
                                .into_any_element(),
                        );
                    }
                    ControlKind::Bitmask { .. } => {
                        rows.push(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .py_1()
                                .text_xs()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(ctrl.name.clone())
                                        .child(info_tip(("info-ctrl", id as usize), desc)),
                                )
                                .child(
                                    div()
                                        .text_color(muted)
                                        .child(format!("0x{:08x}", ctrl.value)),
                                )
                                .into_any_element(),
                        );
                    }
                }

                if is_hl
                    && rows.len() > prev_len
                    && let Some(el) = rows.pop()
                {
                    rows.push(
                        div()
                            .id(("insp-anchor-ctrl", id as usize))
                            .p_1p5()
                            .rounded_lg()
                            .bg(primary.opacity(0.10))
                            .border_1()
                            .border_color(primary.opacity(0.70))
                            .anchor_scroll(anchor)
                            .child(el)
                            .into_any_element(),
                    );
                }
            }

            group_cards.push(
                section_card(cx, grp.label())
                    .children(rows)
                    .into_any_element(),
            );
        }

        (group_cards, modified_count)
    }

    /// Streamlined **Effects** tab:
    /// - Active GPU shader stack on top with calibrated precision sliders + manual entry + hover info tips
    /// - Collapsible, searchable effect catalog below
    fn render_effects_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().background;
        let danger = cx.theme().danger;

        let chain_len = self.effects_chain.nodes.len();
        let nodes_snapshot = self.effects_chain.nodes.clone();
        let catalog_snapshot = self.effects_catalog.clone();

        let mut node_cards: Vec<AnyElement> = Vec::new();
        for (idx, node) in nodes_snapshot.iter().enumerate() {
            let inst_id = node.instance_id;
            let meta_opt = catalog_snapshot
                .iter()
                .find(|m| m.id == node.effect_id)
                .cloned();
            let title = meta_opt
                .as_ref()
                .map_or_else(|| node.effect_id.clone(), |m| m.name.clone());
            let fx_help = effect_description(&node.effect_id);

            let is_expanded = self.expanded_effects.contains(&inst_id);
            let has_params = meta_opt
                .as_ref()
                .is_some_and(|m| !m.params.is_empty() || m.compile_error.is_some());
            let any_param_modified = meta_opt.as_ref().is_some_and(|m| {
                m.params.iter().any(|p| {
                    let cur = node
                        .params
                        .get(&p.key)
                        .cloned()
                        .unwrap_or_else(|| p.kind.default_value());
                    !param_is_default(&cur, &p.kind.default_value())
                })
            });

            let meta_for_reset = meta_opt.clone();
            let node_header = div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_1()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Switch::new(("fx-enable", inst_id as usize))
                                .checked(node.enabled)
                                .accessibility_label(title.clone())
                                .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                    if let Some(n) = this
                                        .effects_chain
                                        .nodes
                                        .iter_mut()
                                        .find(|n| n.instance_id == inst_id)
                                    {
                                        n.enabled = *checked;
                                        this.push_effects_chain(cx);
                                    }
                                })),
                        )
                        .when(has_params, |d| {
                            d.child(
                                Button::new(("fx-toggle", inst_id as usize))
                                    .xsmall()
                                    .ghost()
                                    .icon(if is_expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .label(title.clone())
                                    .tooltip(if is_expanded {
                                        "Collapse effect settings"
                                    } else {
                                        "Expand effect settings"
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.expanded_effects.remove(&inst_id) {
                                            this.expanded_effects.insert(inst_id);
                                        }
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(!has_params, |d| {
                            d.child(div().text_xs().font_semibold().child(title))
                        })
                        .child(info_tip(("info-fx-node", inst_id as usize), fx_help))
                        .when(!node.enabled, |d| d.child(disabled_reason_pill(cx, "off")))
                        .when(any_param_modified && node.enabled, |d| {
                            d.child(modified_dot())
                        }),
                )
                .child(
                    div()
                        .h_flex()
                        .flex_shrink_0()
                        .gap_0p5()
                        .when(any_param_modified, |d| {
                            d.child(
                                Button::new(("fx-reset-node", inst_id as usize))
                                    .xsmall()
                                    .ghost()
                                    .disabled(!node.enabled)
                                    .icon(IconName::RotateCcw)
                                    .tooltip("Reset effect parameters to defaults")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let (Some(n), Some(meta)) = (
                                            this.effects_chain
                                                .nodes
                                                .iter_mut()
                                                .find(|n| n.instance_id == inst_id),
                                            &meta_for_reset,
                                        ) {
                                            for p in &meta.params {
                                                let def = p.kind.default_value();
                                                if let ParamValue::Path(ref def_p) = def
                                                    && let Some(inp) = this
                                                        .effect_path_inputs
                                                        .get(&(inst_id, p.key.clone()))
                                                {
                                                    let s = def_p.clone();
                                                    inp.update(cx, |st, cx| {
                                                        st.set_value(s, window, cx);
                                                    });
                                                }
                                                n.params.insert(p.key.clone(), def);
                                            }
                                            this.push_effects_chain(cx);
                                        }
                                    })),
                            )
                        })
                        .child(
                            Button::new(("fx-up", inst_id as usize))
                                .xsmall()
                                .ghost()
                                .disabled(idx == 0)
                                .icon(IconName::ArrowUp)
                                .tooltip("Move up in shader pipeline")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if idx > 0 && idx < this.effects_chain.nodes.len() {
                                        this.effects_chain.nodes.swap(idx, idx - 1);
                                        this.push_effects_chain(cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(("fx-dn", inst_id as usize))
                                .xsmall()
                                .ghost()
                                .disabled(idx + 1 >= chain_len)
                                .icon(IconName::ArrowDown)
                                .tooltip("Move down in shader pipeline")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if idx + 1 < this.effects_chain.nodes.len() {
                                        this.effects_chain.nodes.swap(idx, idx + 1);
                                        this.push_effects_chain(cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(("fx-del", inst_id as usize))
                                .xsmall()
                                .ghost()
                                .icon(IconName::Trash)
                                .tooltip("Remove effect")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.expanded_effects.remove(&inst_id);
                                    this.effect_path_inputs.retain(|(id, _), _| *id != inst_id);
                                    this.effects_chain
                                        .nodes
                                        .retain(|n| n.instance_id != inst_id);
                                    this.push_effects_chain(cx);
                                })),
                        ),
                );

            let mut param_rows: Vec<AnyElement> = Vec::new();
            if is_expanded && let Some(meta) = &meta_opt {
                if node.effect_id == "background_matte"
                    && self.ai_models_status.selfie_seg != ModelDownloadState::Ready
                {
                    let is_dl = self.ai_models_status.selfie_seg == ModelDownloadState::Downloading;
                    param_rows.push(
                        div()
                            .p_2()
                            .rounded_lg()
                            .bg(cx.theme().muted)
                            .border_1()
                            .border_color(cx.theme().primary.opacity(0.45))
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(
                                if is_dl {
                                    "Downloading Selfie Segmentation (452 KB) & verifying SHA-256…"
                                } else {
                                    "Download Selfie Segmentation model (452 KB, SHA-256 verified)?"
                                },
                            ))
                            .child(
                                Button::new(("ai-dl-seg-inline", inst_id as usize))
                                    .xsmall()
                                    .primary()
                                    .disabled(is_dl)
                                    .label(if is_dl {
                                        "Downloading…"
                                    } else {
                                        "Download model"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.engine.send(Command::DownloadAiModel(
                                            AiModelKind::SelfieSegmentation,
                                        ));
                                        this.show_toast(
                                            "Downloading Selfie Segmentation model (452 KB)…"
                                                .to_owned(),
                                            false,
                                            cx,
                                        );
                                    })),
                            )
                            .into_any_element(),
                    );
                }
                if let Some(err) = &meta.compile_error {
                    param_rows.push(
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(danger.opacity(0.14))
                            .text_color(danger)
                            .text_xs()
                            .child(err.clone())
                            .into_any_element(),
                    );
                }
                for (p_idx, p) in meta.params.iter().enumerate() {
                    let key = p.key.clone();
                    let default_val = p.kind.default_value();
                    let cur_val = node
                        .params
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| default_val.clone());
                    let is_default = param_is_default(&cur_val, &default_val);
                    let (applicable, inactive_hint) = effect_param_applicable(node, &key);
                    let param_enabled = node.enabled && applicable;
                    let param_help = effect_param_description(&node.effect_id, &key);
                    let key_reset = key.clone();
                    let def_reset = default_val.clone();
                    let unique_p = (inst_id as usize).wrapping_mul(53) + p_idx;

                    let reset_btn = Button::new(("fx-p-reset", unique_p))
                        .xsmall()
                        .ghost()
                        .disabled(!param_enabled || is_default)
                        .when(!param_enabled || is_default, |b| b.opacity(0.32))
                        .icon(IconName::RotateCcw)
                        .tooltip("Reset setting to default")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let ParamValue::Path(ref def_p) = def_reset
                                && let Some(inp) =
                                    this.effect_path_inputs.get(&(inst_id, key_reset.clone()))
                            {
                                let s = def_p.clone();
                                inp.update(cx, |st, cx| {
                                    st.set_value(s, window, cx);
                                });
                            }
                            if let Some(n) = this
                                .effects_chain
                                .nodes
                                .iter_mut()
                                .find(|n| n.instance_id == inst_id)
                            {
                                n.params.insert(key_reset.clone(), def_reset.clone());
                                this.push_effects_chain(cx);
                            }
                        }));

                    match &p.kind {
                        ParamKind::Float {
                            min,
                            max,
                            step,
                            default,
                        } => {
                            let min_f = *min;
                            let max_f = *max;
                            let step_f = (*step).max(0.001);
                            let def_f = *default;
                            let fv = cur_val.as_f32().unwrap_or(def_f);
                            let sl = self.ensure_effect_param_slider(
                                inst_id, &key, min_f, max_f, step_f, fv, window, cx,
                            );
                            let edit_target = NumericEditTarget::EffectParam(inst_id, key.clone());
                            let is_editing =
                                self.active_numeric_edit.as_ref() == Some(&edit_target);
                            let dec_val = (fv - step_f).clamp(min_f, max_f);
                            let inc_val = (fv + step_f).clamp(min_f, max_f);
                            let key_dec = key.clone();
                            let key_inc = key.clone();

                            param_rows.push(
                                div()
                                    .v_flex()
                                    .gap_0p5()
                                    .when(!applicable, |d| d.opacity(0.45))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_1()
                                            .text_xs()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .when(!param_enabled, |d| d.text_color(muted))
                                                    .when(!applicable, |d| {
                                                        d.child(
                                                            Icon::new(IconName::Lock)
                                                                .xsmall()
                                                                .text_color(muted),
                                                        )
                                                    })
                                                    .when(!is_default && applicable, |d| {
                                                        d.child(modified_dot())
                                                    })
                                                    .child(p.label.clone())
                                                    .child(info_tip(
                                                        ("info-fx-p", unique_p),
                                                        param_help,
                                                    ))
                                                    .when_some(inactive_hint, |d, hint| {
                                                        d.child(disabled_reason_pill(cx, hint))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_0p5()
                                                    .flex_shrink_0()
                                                    .child(
                                                        Button::new(("fx-p-dec", unique_p))
                                                            .xsmall()
                                                            .ghost()
                                                            .disabled(
                                                                !param_enabled
                                                                    || fv <= min_f + 1e-5,
                                                            )
                                                            .icon(IconName::Minus)
                                                            .tooltip(format!(
                                                                "Decrease by 1 level (-{})",
                                                                format_step_compact(step_f)
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(n) = this
                                                                        .effects_chain
                                                                        .nodes
                                                                        .iter_mut()
                                                                        .find(|n| {
                                                                            n.instance_id == inst_id
                                                                        })
                                                                    {
                                                                        n.params.insert(
                                                                            key_dec.clone(),
                                                                            ParamValue::Float(
                                                                                dec_val,
                                                                            ),
                                                                        );
                                                                        this.push_effects_chain(cx);
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .child(if is_editing {
                                                        div()
                                                            .w(px(58.0))
                                                            .key_context("LeCamTextInput")
                                                            .child(
                                                                Input::new(
                                                                    &self.numeric_edit_input,
                                                                )
                                                                .xsmall(),
                                                            )
                                                            .into_any_element()
                                                    } else {
                                                        let val_str =
                                                            format_float_for_step(fv, step_f);
                                                        let target_click = edit_target.clone();
                                                        let init_str = val_str.clone();
                                                        Button::new(("fx-p-val", unique_p))
                                                            .xsmall()
                                                            .outline()
                                                            .disabled(!param_enabled)
                                                            .label(val_str)
                                                            .tooltip("Click to type an exact value")
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    this.begin_numeric_edit(
                                                                        target_click.clone(),
                                                                        init_str.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .into_any_element()
                                                    })
                                                    .child(
                                                        Button::new(("fx-p-inc", unique_p))
                                                            .xsmall()
                                                            .ghost()
                                                            .disabled(
                                                                !param_enabled
                                                                    || fv >= max_f - 1e-5,
                                                            )
                                                            .icon(IconName::Plus)
                                                            .tooltip(format!(
                                                                "Increase by 1 level (+{})",
                                                                format_step_compact(step_f)
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Some(n) = this
                                                                        .effects_chain
                                                                        .nodes
                                                                        .iter_mut()
                                                                        .find(|n| {
                                                                            n.instance_id == inst_id
                                                                        })
                                                                    {
                                                                        n.params.insert(
                                                                            key_inc.clone(),
                                                                            ParamValue::Float(
                                                                                inc_val,
                                                                            ),
                                                                        );
                                                                        this.push_effects_chain(cx);
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .child(reset_btn),
                                            ),
                                    )
                                    .child(Slider::new(&sl).disabled(!param_enabled))
                                    .child(render_calibrated_scale(
                                        min_f, max_f, step_f, def_f, "", cx,
                                    ))
                                    .into_any_element(),
                            );
                        }
                        ParamKind::Bool { default } => {
                            let bv = cur_val.as_bool().unwrap_or(*default);
                            let key_cb = key.clone();
                            param_rows.push(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .when(!applicable, |d| d.opacity(0.45))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .text_xs()
                                            .when(!param_enabled, |d| d.text_color(muted))
                                            .when(!applicable, |d| {
                                                d.child(
                                                    Icon::new(IconName::Lock)
                                                        .xsmall()
                                                        .text_color(muted),
                                                )
                                            })
                                            .when(!is_default && applicable, |d| {
                                                d.child(modified_dot())
                                            })
                                            .child(p.label.clone())
                                            .child(info_tip(("info-fx-p", unique_p), param_help))
                                            .when_some(inactive_hint, |d, hint| {
                                                d.child(disabled_reason_pill(cx, hint))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(reset_btn)
                                            .child(
                                                Switch::new((
                                                    "fx-bool",
                                                    (inst_id as usize).wrapping_mul(17) + key.len(),
                                                ))
                                                .checked(bv)
                                                .disabled(!param_enabled)
                                                .accessibility_label(p.label.clone())
                                                .on_click(cx.listener(
                                                    move |this, checked: &bool, _, cx| {
                                                        if let Some(n) = this
                                                            .effects_chain
                                                            .nodes
                                                            .iter_mut()
                                                            .find(|n| n.instance_id == inst_id)
                                                        {
                                                            n.params.insert(
                                                                key_cb.clone(),
                                                                ParamValue::Bool(*checked),
                                                            );
                                                            this.push_effects_chain(cx);
                                                        }
                                                    },
                                                )),
                                            ),
                                    )
                                    .into_any_element(),
                            );
                        }
                        ParamKind::Choice { options, default } => {
                            let choice = cur_val.as_choice().unwrap_or(*default);
                            let btns: Vec<AnyElement> = options
                                .iter()
                                .enumerate()
                                .map(|(oi, opt_label)| {
                                    let sel = oi == choice;
                                    let key_cb = key.clone();
                                    let b = Button::new((
                                        "fx-choice",
                                        (inst_id as usize).wrapping_mul(97)
                                            + p_idx.wrapping_mul(13)
                                            + oi,
                                    ))
                                    .xsmall()
                                    .disabled(!param_enabled)
                                    .selected(sel)
                                    .label(opt_label.clone());
                                    let b = if sel { b.primary() } else { b.outline() };
                                    b.on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(n) = this
                                            .effects_chain
                                            .nodes
                                            .iter_mut()
                                            .find(|n| n.instance_id == inst_id)
                                        {
                                            n.params.insert(key_cb.clone(), ParamValue::Choice(oi));
                                            this.push_effects_chain(cx);
                                        }
                                    }))
                                    .into_any_element()
                                })
                                .collect();
                            param_rows.push(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .when(!applicable, |d| d.opacity(0.45))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .text_xs()
                                                    .when(!param_enabled, |d| d.text_color(muted))
                                                    .when(!applicable, |d| {
                                                        d.child(
                                                            Icon::new(IconName::Lock)
                                                                .xsmall()
                                                                .text_color(muted),
                                                        )
                                                    })
                                                    .when(!is_default && applicable, |d| {
                                                        d.child(modified_dot())
                                                    })
                                                    .child(p.label.clone())
                                                    .child(info_tip(
                                                        ("info-fx-p", unique_p),
                                                        param_help,
                                                    ))
                                                    .when_some(inactive_hint, |d, hint| {
                                                        d.child(disabled_reason_pill(cx, hint))
                                                    }),
                                            )
                                            .child(reset_btn),
                                    )
                                    .child(div().h_flex().flex_wrap().gap_1().children(btns))
                                    .into_any_element(),
                            );
                        }
                        ParamKind::Path { extension } => {
                            let cur_path = cur_val.as_path().unwrap_or("");
                            let is_cube = extension.eq_ignore_ascii_case("cube");
                            let placeholder = if is_cube {
                                "Select a .cube LUT file"
                            } else if node.effect_id == "background_matte" {
                                "Select PNG, JPEG, or WebP background"
                            } else if node.effect_id == "frame_overlay" {
                                "Select PNG, WebP, or JPEG image"
                            } else {
                                "Select PNG, WebP, or JPEG logo"
                            };
                            let prompt_title = if is_cube {
                                "Select 3D LUT (.cube) File".to_owned()
                            } else if node.effect_id == "background_matte" {
                                "Select Virtual Background Image".to_owned()
                            } else if node.effect_id == "frame_overlay" {
                                "Select Frame / Overlay Image".to_owned()
                            } else {
                                "Select Watermark Image".to_owned()
                            };
                            let path_input = self.ensure_effect_path_input(
                                inst_id,
                                &key,
                                cur_path,
                                placeholder,
                                window,
                                cx,
                            );
                            let key_browse = key.clone();
                            let key_apply = key.clone();
                            let input_for_apply = path_input.clone();
                            let is_frame_overlay = node.effect_id == "frame_overlay";
                            param_rows.push(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .when(!applicable, |d| d.opacity(0.45))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .text_xs()
                                                    .when(!param_enabled, |d| d.text_color(muted))
                                                    .when(!applicable, |d| {
                                                        d.child(
                                                            Icon::new(IconName::Lock)
                                                                .xsmall()
                                                                .text_color(muted),
                                                        )
                                                    })
                                                    .when(!is_default && applicable, |d| {
                                                        d.child(modified_dot())
                                                    })
                                                    .child(p.label.clone())
                                                    .child(info_tip(
                                                        ("info-fx-p", unique_p),
                                                        param_help,
                                                    ))
                                                    .when_some(inactive_hint, |d, hint| {
                                                        d.child(disabled_reason_pill(cx, hint))
                                                    }),
                                            )
                                            .child(reset_btn),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(text_input_box(
                                                Input::new(&path_input)
                                                    .small()
                                                    .disabled(!param_enabled),
                                            ))
                                            .child(
                                                Button::new((
                                                    "browse-file-path",
                                                    (inst_id as usize).wrapping_mul(31) + p_idx,
                                                ))
                                                .small()
                                                .outline()
                                                .disabled(!param_enabled)
                                                .icon(IconName::FolderOpen)
                                                .tooltip("Browse files")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.browse_effect_path(
                                                            inst_id,
                                                            key_browse.clone(),
                                                            prompt_title.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                            )
                                            .child(
                                                Button::new((
                                                    "apply-file-path",
                                                    (inst_id as usize).wrapping_mul(31) + p_idx,
                                                ))
                                                .small()
                                                .outline()
                                                .disabled(!param_enabled)
                                                .label("Load")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    let p_str = input_for_apply
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .to_owned();
                                                    if !p_str.is_empty() {
                                                        if !std::path::Path::new(&p_str).is_file() {
                                                            this.show_toast(
                                                                format!("File not found: {p_str}"),
                                                                true,
                                                                cx,
                                                            );
                                                            return;
                                                        }
                                                        if !is_cube {
                                                            let probe = image::ImageReader::open(
                                                                &p_str,
                                                            )
                                                            .and_then(|r| r.with_guessed_format())
                                                            .map_err(|e| e.to_string())
                                                            .and_then(|r| {
                                                                r.into_dimensions()
                                                                    .map_err(|e| e.to_string())
                                                            });
                                                            if let Err(err) = probe {
                                                                this.show_toast(
                                                                    format!(
                                                                        "Unsupported or unreadable image: {err}"
                                                                    ),
                                                                    true,
                                                                    cx,
                                                                );
                                                                return;
                                                            }
                                                        }
                                                    }
                                                    if let Some(n) = this
                                                        .effects_chain
                                                        .nodes
                                                        .iter_mut()
                                                        .find(|n| n.instance_id == inst_id)
                                                    {
                                                        n.params.insert(
                                                            key_apply.clone(),
                                                            ParamValue::Path(p_str),
                                                        );
                                                        this.push_effects_chain(cx);
                                                    }
                                                })),
                                            ),
                                    )
                                    .when(is_frame_overlay, |d| {
                                        d.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child("PNG/WebP supports transparent cutouts; JPEG blends across the full frame."),
                                        )
                                    })
                                    .into_any_element(),
                            );
                        }
                    }
                }
            }

            let is_hl_node =
                self.highlighted_inspector == Some(InspectorHighlight::EffectNode(inst_id));
            node_cards.push(
                div()
                    .id(("insp-anchor-fx", inst_id as usize))
                    .v_flex()
                    .gap_2()
                    .p_2p5()
                    .rounded_xl()
                    .bg(if is_hl_node {
                        cx.theme().primary.opacity(0.08)
                    } else {
                        card_bg
                    })
                    .border_1()
                    .border_color(if is_hl_node {
                        cx.theme().primary.opacity(0.75)
                    } else {
                        border
                    })
                    .anchor_scroll(is_hl_node.then(|| self.inspector_scroll_anchor.clone()))
                    .child(node_header)
                    .when(!param_rows.is_empty(), |el| {
                        el.child(
                            div()
                                .pt_1p5()
                                .border_t_1()
                                .border_color(border.opacity(0.55))
                                .v_flex()
                                .gap_2p5()
                                .when(!node.enabled, |d| d.opacity(0.42))
                                .children(param_rows),
                        )
                    })
                    .into_any_element(),
            );
        }

        // Collapsible, filterable effect library
        let lib_open = self.show_effect_library || chain_len == 0;
        let filter_query = self
            .effect_filter_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let categories = [
            EffectCategory::Color,
            EffectCategory::Detail,
            EffectCategory::Geometry,
            EffectCategory::Fun,
            EffectCategory::Custom,
        ];
        let mut catalog_groups: Vec<AnyElement> = Vec::new();
        if lib_open {
            for cat in categories {
                let items: Vec<_> = catalog_snapshot
                    .iter()
                    .filter(|m| {
                        m.category == cat
                            && (filter_query.is_empty()
                                || m.name.to_ascii_lowercase().contains(&filter_query)
                                || m.id.to_ascii_lowercase().contains(&filter_query)
                                || effect_description(&m.id)
                                    .to_ascii_lowercase()
                                    .contains(&filter_query))
                    })
                    .cloned()
                    .collect();
                if items.is_empty() {
                    continue;
                }
                let pills: Vec<AnyElement> = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, meta)| {
                        let has_err = meta.compile_error.is_some();
                        let icon = if has_err {
                            IconName::TriangleAlert
                        } else {
                            IconName::Plus
                        };
                        let desc = effect_description(&meta.id);
                        Button::new(("add-fx", (cat as usize) * 50 + i))
                            .xsmall()
                            .outline()
                            .icon(icon)
                            .label(meta.name.clone())
                            .tooltip(desc)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let id = this.next_effect_instance_id;
                                this.next_effect_instance_id += 1;
                                this.effects_chain
                                    .nodes
                                    .push(EffectNodeSpec::new(id, &meta));
                                this.expanded_effects.insert(id);
                                this.show_effect_library = false;
                                this.push_effects_chain(cx);
                            }))
                            .into_any_element()
                    })
                    .collect();

                catalog_groups.push(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(muted)
                                .child(cat.label()),
                        )
                        .child(div().h_flex().flex_wrap().gap_1().children(pills))
                        .into_any_element(),
                );
            }
        }

        let fx_filter_input = self.effect_filter_input.clone();

        // Hardware image & color tuning controls (White Balance, Brightness, Contrast, Saturation,
        // Hue, Gamma, Sharpness) live in Effects right below the shader stack.
        let (hw_image_cards, hw_image_mod_count) = self.render_hardware_control_groups(
            &[ControlGroup::WhiteBalance, ControlGroup::Image],
            window,
            cx,
        );
        let hw_image_open = self.show_fx_hw_image;
        let hw_image_badge = if hw_image_mod_count > 0 {
            format!("{hw_image_mod_count} modified")
        } else {
            "Hardware".to_owned()
        };

        let lib_toggle_btn = {
            let b = Button::new("toggle-fx-lib")
                .small()
                .w_full()
                .icon(if lib_open {
                    IconName::ChevronDown
                } else {
                    IconName::Plus
                })
                .label(if lib_open {
                    "Hide effect library"
                } else {
                    "Add effect"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_effect_library = !this.show_effect_library;
                    cx.notify();
                }));
            if lib_open { b.ghost() } else { b.primary() }
        };

        let effect_library_card = div()
            .v_flex()
            .gap_2()
            .p_3()
            .rounded_xl()
            .bg(card_bg)
            .border_1()
            .border_color(border)
            .child(lib_toggle_btn)
            .when(lib_open, |el| {
                el.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(Icon::new(IconName::Search).xsmall().text_color(muted))
                        .child(text_input_box(Input::new(&fx_filter_input).xsmall())),
                )
                .when(catalog_groups.is_empty(), |d| {
                    d.child(
                        div()
                            .py_2()
                            .text_xs()
                            .text_color(muted)
                            .child("No effects match your filter."),
                    )
                })
                .children(catalog_groups)
                .child(
                    div()
                        .pt_1p5()
                        .border_t_1()
                        .border_color(border.opacity(0.6))
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            Button::new("reload-user-wgsl")
                                .xsmall()
                                .ghost()
                                .icon(IconName::RefreshCw)
                                .label("Reload custom WGSL")
                                .tooltip(
                                    "Recompile custom .wgsl shaders in ~/.config/lecam/shaders",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.engine.send(Command::ReloadShaders);
                                    this.show_toast(
                                        "Reloaded custom WGSL shaders".to_owned(),
                                        false,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("fx-open-settings-shaders")
                                .xsmall()
                                .ghost()
                                .label("Folder →")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_settings_modal(SettingsTab::Diagnostics, cx);
                                })),
                        ),
                )
            });

        div()
            .v_flex()
            .gap_3()
            .child(effect_library_card)
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted)
                                    .child(Icon::new(IconName::Sparkles).xsmall())
                                    .child(format!("Active effects ({chain_len})"))
                                    .child(info_tip(
                                        "info-fx-stack",
                                        "GPU shader effects run top-to-bottom in real time. Reorder with arrows, toggle A/B compare on the bottom dock, or click any slider number to type an exact value.",
                                    )),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("fx-auto-wb")
                                            .xsmall()
                                            .outline()
                                            .disabled(self.active_device.is_none())
                                            .when(self.active_device.is_none(), |b| b.opacity(0.45))
                                            .icon(IconName::Sparkles)
                                            .label("Auto WB")
                                            .tooltip("One-click Gray-World Auto White Balance from current frame")
                                            .on_click(cx.listener(|this, _, _, _| {
                                                this.engine.send(Command::AutoWhiteBalance);
                                            })),
                                    )
                                    .when(chain_len > 0, |d| {
                                        d.child(
                                            Button::new("clear-fx-chain")
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Trash)
                                                .label("Clear")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.effects_chain.nodes.clear();
                                                    this.expanded_effects.clear();
                                                    this.effect_path_inputs.clear();
                                                    this.show_effect_library = true;
                                                    this.push_effects_chain(cx);
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .when(chain_len == 0, |d| {
                        d.child(
                            div()
                                .p_3()
                                .rounded_xl()
                                .bg(card_bg)
                                .border_1()
                                .border_color(border)
                                .text_xs()
                                .text_color(muted)
                                .child("No effects applied. Pick a look from the library above — then toggle A/B compare on the dock and drag the divider across the video."),
                        )
                    })
                    .children(node_cards),
            )
            .when(!hw_image_cards.is_empty(), |el| {
                let hl_hw_img =
                    self.highlighted_inspector == Some(InspectorHighlight::EffectsHwImage);
                el.child(
                    div()
                        .id("insp-anchor-fx-hw-image")
                        .v_flex()
                        .gap_2()
                        .p_3()
                        .rounded_xl()
                        .bg(if hl_hw_img {
                            cx.theme().primary.opacity(0.08)
                        } else {
                            card_bg
                        })
                        .border_1()
                        .border_color(if hl_hw_img {
                            cx.theme().primary.opacity(0.75)
                        } else {
                            border
                        })
                        .anchor_scroll(hl_hw_img.then(|| self.inspector_scroll_anchor.clone()))
                        .child(collapsible_header(
                            "toggle-fx-hw-image",
                            "Camera image & color tuning",
                            &hw_image_badge,
                            hw_image_open,
                            cx,
                            cx.listener(|this, _, _, cx| {
                                this.show_fx_hw_image = !this.show_fx_hw_image;
                                cx.notify();
                            }),
                        ))
                        .when(hw_image_open, |d| {
                            d.child(
                                div()
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(border.opacity(0.6))
                                    .v_flex()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .text_xs()
                                            .text_color(muted)
                                            .child("Sensor Brightness, Contrast, Sharpness & White Balance")
                                            .when(hw_image_mod_count > 0, |row| {
                                                row.child(
                                                    Button::new("fx-reset-hw-image")
                                                        .xsmall()
                                                        .ghost()
                                                        .icon(IconName::RotateCcw)
                                                        .label("Reset")
                                                        .on_click(cx.listener(|this, _, _, _| {
                                                            let ids: Vec<u32> = this
                                                                .controls
                                                                .iter()
                                                                .filter(|c| {
                                                                    !c.is_software
                                                                        && matches!(
                                                                            c.group,
                                                                            ControlGroup::Image
                                                                                | ControlGroup::WhiteBalance
                                                                        )
                                                                        && c.flags.is_writable()
                                                                        && c.value != c.default
                                                                })
                                                                .map(|c| c.id)
                                                                .collect();
                                                            for id in ids {
                                                                this.engine.send(
                                                                    Command::ResetControl { id },
                                                                );
                                                            }
                                                        })),
                                                )
                                            }),
                                    )
                                    .children(hw_image_cards),
                            )
                        }),
                )
            })
    }

    /// Clean, progressive **Output** tab:
    /// - Common controls immediately accessible upfront (VCam switches, Audio Presets & live meter, Snapshot format/timer/burst)
    /// - Niche options (VCam scaling/slate/setup, Video container/codec/bitrate, Detailed Audio DSP, Snapshot toggles) neatly folded with live summary badges
    fn render_output_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let well_bg = cx.theme().muted;
        let primary = cx.theme().primary;
        let success = cx.theme().success;
        let warning = cx.theme().warning;
        let danger = cx.theme().danger;

        // 1. Virtual Camera card
        #[cfg(target_os = "linux")]
        let vcam_any_enabled = self.vcam_spec.enable_pipewire || self.vcam_spec.enable_v4l2loopback;
        #[cfg(not(target_os = "linux"))]
        let vcam_any_enabled = self.vcam_spec.enable_native_vcam;
        let vcam_paused = self.vcam_spec.paused;

        let res_presets: &[(Option<(u32, u32)>, &str)] = &[
            (None, "Match"),
            (Some((1280, 720)), "720p"),
            (Some((1920, 1080)), "1080p"),
            (Some((640, 480)), "480p"),
            (Some((720, 1280)), "9:16"),
        ];
        let cur_out_res = self
            .vcam_spec
            .output_width
            .zip(self.vcam_spec.output_height);
        let res_summary = match cur_out_res {
            None => "Match",
            Some((1280, 720)) => "720p",
            Some((1920, 1080)) => "1080p",
            Some((640, 480)) => "480p",
            Some((720, 1280)) => "9:16",
            Some(_) => "Custom",
        };
        let vcam_adv_summary = if self.vcam_spec.paused_image_path.is_some() {
            format!("{res_summary} · Custom slate")
        } else {
            res_summary.to_owned()
        };

        let vcam_res_pills: Vec<AnyElement> = res_presets
            .iter()
            .enumerate()
            .map(|(i, (opt_wh, label))| {
                let sel = *opt_wh == cur_out_res;
                let wh = *opt_wh;
                let b = Button::new(("vcam-res", i))
                    .xsmall()
                    .selected(sel)
                    .label(*label);
                let b = if sel { b.primary() } else { b.outline() };
                b.on_click(cx.listener(move |this, _, _, cx| {
                    this.vcam_spec.output_width = wh.map(|p| p.0);
                    this.vcam_spec.output_height = wh.map(|p| p.1);
                    this.engine
                        .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                    cx.notify();
                }))
                .into_any_element()
            })
            .collect();

        let vcam_adv_open = self.show_vcam_advanced;
        let mut vcam_card = section_card(cx, "Virtual camera");

        #[cfg(target_os = "linux")]
        {
            let pw_on = self.vcam_spec.enable_pipewire;
            let pw_live = self.vcam_state.pipewire_active;
            let lb_on = self.vcam_spec.enable_v4l2loopback;
            let loopbacks = self.vcam_state.available_loopbacks.clone();
            let lb_mod_installed = self.vcam_state.loopback_module_installed;

            vcam_card = vcam_card
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div().text_xs().font_medium().child("PipeWire camera"),
                                        )
                                        .child(info_tip(
                                            "info-vcam-pw",
                                            "Publishes 'LeCam Virtual Camera' directly over PipeWire with zero kernel module needed. Works natively in OBS Studio and PipeWire-enabled browsers.",
                                        ))
                                        .when(pw_live, |d| {
                                            d.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(success.opacity(0.16))
                                                    .text_color(success)
                                                    .text_xs()
                                                    .child("Live"),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("OBS PipeWire Camera & supported browsers"),
                                ),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                Switch::new("vcam-pw-sw")
                                    .checked(pw_on)
                                    .accessibility_label("PipeWire virtual camera")
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.vcam_spec.enable_pipewire = *checked;
                                        this.engine
                                            .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                                        cx.notify();
                                    })),
                            ),
                        ),
                )
                .child(
                    div()
                        .pt_0p5()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .v_flex()
                                .gap_0p5()
                                .child(
                                    div()
                                        .h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1()
                                        .child(div().text_xs().font_medium().child("V4L2 loopback"))
                                        .child(info_tip(
                                            "info-vcam-lb",
                                            "Writes to a /dev/videoX virtual device via the v4l2loopback kernel module for universal compatibility with Google Meet, Chrome, Zen, and Discord.",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("Google Meet, Chrome, Zen & Discord"),
                                ),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                Switch::new("vcam-lb-sw")
                                    .checked(lb_on)
                                    .disabled(!lb_mod_installed && loopbacks.is_empty())
                                    .accessibility_label("V4L2 loopback virtual camera")
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.vcam_spec.enable_v4l2loopback = *checked;
                                        this.engine
                                            .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                                        cx.notify();
                                    })),
                            ),
                        ),
                )
                .when(!loopbacks.is_empty(), |el| {
                    let pills: Vec<AnyElement> = loopbacks
                        .iter()
                        .enumerate()
                        .map(|(i, path)| {
                            let sel = self.vcam_spec.loopback_device.as_deref()
                                == Some(path.as_str())
                                || (self.vcam_spec.loopback_device.is_none() && i == 0);
                            let p_clone = path.clone();
                            let b = Button::new(("lb-node", i))
                                .xsmall()
                                .selected(sel)
                                .label(path.clone());
                            let b = if sel { b.primary() } else { b.outline() };
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.vcam_spec.loopback_device = Some(p_clone.clone());
                                this.engine
                                    .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                                cx.notify();
                            }))
                            .into_any_element()
                        })
                        .collect();
                    el.child(div().h_flex().flex_wrap().gap_1().children(pills))
                });
        }

        #[cfg(not(target_os = "linux"))]
        {
            let native_on = self.vcam_spec.enable_native_vcam;
            let native_live = self.vcam_state.native_vcam_active;
            let (native_title, native_sub, native_tip) = if cfg!(target_os = "windows") {
                (
                    "Windows virtual camera",
                    "OBS Studio, Chrome, Zoom, Teams & Discord",
                    "Publishes 'LeCam Virtual Camera' via user-mode Windows Media Foundation / DirectShow shared memory.",
                )
            } else {
                (
                    "Syphon Metal camera",
                    "Zero-copy GPU feed into OBS Studio",
                    "Shares live Metal textures directly to OBS Studio via Syphon with zero paid Apple entitlements.",
                )
            };

            vcam_card = vcam_card.child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .child(div().text_xs().font_medium().child(native_title))
                                    .child(info_tip("info-vcam-native", native_tip))
                                    .when(native_live, |d| {
                                        d.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(success.opacity(0.16))
                                                .text_color(success)
                                                .text_xs()
                                                .child("Live"),
                                        )
                                    }),
                            )
                            .child(div().text_xs().text_color(muted).child(native_sub)),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            Switch::new("vcam-native-sw")
                                .checked(native_on)
                                .accessibility_label(native_title)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.vcam_spec.enable_native_vcam = *checked;
                                    this.engine
                                        .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                                    cx.notify();
                                })),
                        ),
                    ),
            );
        }

        let hl_vcam = self.highlighted_inspector == Some(InspectorHighlight::OutputVcam);
        let hl_vcam_adv =
            self.highlighted_inspector == Some(InspectorHighlight::OutputVcamAdvanced);
        let vcam_card = vcam_card
            .id("insp-anchor-vcam")
            .anchor_scroll(hl_vcam.then(|| self.inspector_scroll_anchor.clone()))
            .when(hl_vcam, |d| d.border_color(primary.opacity(0.75)))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .when(!vcam_any_enabled, |d| d.opacity(0.48))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .when(!vcam_any_enabled, |d| {
                                d.text_color(muted)
                                    .child(Icon::new(IconName::Lock).xsmall().text_color(muted))
                            })
                            .child("Pause feed (privacy slate)")
                            .child(info_tip(
                                "info-vcam-pause",
                                "Replaces your live camera feed with a clean privacy slate (or custom image) without disconnecting the meeting or OBS.",
                            ))
                            .when(!vcam_any_enabled, |d| {
                                d.child(disabled_reason_pill(cx, "start VCam first"))
                            }),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            Switch::new("vcam-pause-sw")
                                .checked(vcam_paused)
                                .disabled(!vcam_any_enabled)
                                .accessibility_label("Pause virtual camera feed")
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.vcam_spec.paused = *checked;
                                    this.engine
                                        .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                                    cx.notify();
                                })),
                        ),
                    ),
            )
            // Collapsible niche Virtual Camera options (output size, custom privacy slate, setup guides)
            .child(
                div()
                    .id("insp-anchor-vcam-adv")
                    .pt_1p5()
                    .border_t_1()
                    .border_color(border.opacity(0.55))
                    .when(hl_vcam_adv, |d| {
                        d.p_2()
                            .rounded_lg()
                            .bg(primary.opacity(0.08))
                            .border_1()
                            .border_color(primary.opacity(0.70))
                    })
                    .anchor_scroll(hl_vcam_adv.then(|| self.inspector_scroll_anchor.clone()))
                    .v_flex()
                    .gap_2()
                    .child(collapsible_header(
                        "toggle-vcam-adv",
                        "Size, slate & setup",
                        &vcam_adv_summary,
                        vcam_adv_open,
                        cx,
                        cx.listener(|this, _, _, cx| {
                            this.show_vcam_advanced = !this.show_vcam_advanced;
                            cx.notify();
                        }),
                    ))
                    .when(vcam_adv_open, |el| {
                        let el = el
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .when(cur_out_res.is_some(), |d| {
                                                        d.child(modified_dot())
                                                    })
                                                    .child("Output size")
                                                    .child(info_tip(
                                                        "info-vcam-size",
                                                        "Scale or center-crop virtual camera output. Choose 9:16 for vertical Shorts/Reels.",
                                                    )),
                                            )
                                            .child(
                                                Button::new("reset-vcam-res")
                                                    .xsmall()
                                                    .ghost()
                                                    .disabled(cur_out_res.is_none())
                                                    .icon(IconName::RotateCcw)
                                                    .tooltip("Reset output size to match camera")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.vcam_spec.output_width = None;
                                                        this.vcam_spec.output_height = None;
                                                        this.engine.send(Command::SetVirtualCam(
                                                            this.vcam_spec.clone(),
                                                        ));
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                                    .child(
                                        div().h_flex().flex_wrap().gap_1().children(vcam_res_pills),
                                    ),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .when(
                                                        self.vcam_spec.paused_image_path.is_some(),
                                                        |d| d.child(modified_dot()),
                                                    )
                                                    .child("Custom privacy slate image")
                                                    .child(info_tip(
                                                        "info-vcam-slate-img",
                                                        "Optional PNG, JPEG, or WebP shown whenever Virtual Camera is paused or the source camera is released.",
                                                    )),
                                            )
                                            .child(
                                                Button::new("clear-slate-img")
                                                    .xsmall()
                                                    .ghost()
                                                    .disabled(
                                                        self.vcam_spec.paused_image_path.is_none(),
                                                    )
                                                    .icon(IconName::RotateCcw)
                                                    .tooltip("Revert to default slate graphic")
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.vcam_spec.paused_image_path = None;
                                                            this.paused_slate_input.update(
                                                                cx,
                                                                |st, cx| {
                                                                    st.set_value(
                                                                        String::new(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            );
                                                            this.engine.send(
                                                                Command::SetVirtualCam(
                                                                    this.vcam_spec.clone(),
                                                                ),
                                                            );
                                                            cx.notify();
                                                        },
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(text_input_box(
                                                Input::new(&self.paused_slate_input).small(),
                                            ))
                                            .child(
                                                Button::new("browse-slate-img")
                                                    .small()
                                                    .outline()
                                                    .icon(IconName::FolderOpen)
                                                    .tooltip("Browse for image file")
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.browse_privacy_slate_image(
                                                                window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("apply-slate-img")
                                                    .small()
                                                    .outline()
                                                    .label("Set")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        let raw = this
                                                            .paused_slate_input
                                                            .read(cx)
                                                            .value()
                                                            .trim()
                                                            .to_owned();
                                                        if raw.is_empty() {
                                                            this.vcam_spec.paused_image_path = None;
                                                        } else {
                                                            let path =
                                                                std::path::PathBuf::from(&raw);
                                                            if !path.is_file() {
                                                                this.show_toast(
                                                                    format!(
                                                                        "Slate image not found: {raw}"
                                                                    ),
                                                                    true,
                                                                    cx,
                                                                );
                                                                return;
                                                            }
                                                            this.vcam_spec.paused_image_path =
                                                                Some(path);
                                                        }
                                                        this.engine.send(Command::SetVirtualCam(
                                                            this.vcam_spec.clone(),
                                                        ));
                                                        this.show_toast(
                                                            "Updated privacy slate image"
                                                                .to_owned(),
                                                            false,
                                                            cx,
                                                        );
                                                    })),
                                            ),
                                    ),
                            );

                        #[cfg(target_os = "linux")]
                        {
                            let loopbacks = self.vcam_state.available_loopbacks.clone();
                            let lb_mod_installed = self.vcam_state.loopback_module_installed;
                            let kernel_rel = self.vcam_state.kernel_release.clone();
                            let install_cmd = self.vcam_state.loopback_install_hint.clone();
                            el.child(
                                div()
                                    .p_2()
                                    .rounded_lg()
                                    .bg(primary.opacity(0.11))
                                    .border_1()
                                    .border_color(primary.opacity(0.28))
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .child("OBS: Add \"Video Capture Device (PipeWire)\" → \"LeCam Virtual Camera\". Zen/Firefox: set media.webrtc.camera.allow-pipewire = true in about:config."),
                            )
                            .when(!lb_mod_installed && loopbacks.is_empty(), |d| {
                                let cmd_for_copy = install_cmd.clone();
                                let krel = if kernel_rel.is_empty() {
                                    "current kernel".to_owned()
                                } else {
                                    kernel_rel.clone()
                                };
                                d.child(
                                    div()
                                        .p_2()
                                        .rounded_lg()
                                        .bg(well_bg)
                                        .border_1()
                                        .border_color(border)
                                        .v_flex()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(format!(
                                                    "v4l2loopback not installed ({krel})"
                                                )),
                                        )
                                        .when(!cmd_for_copy.is_empty(), |dd| {
                                            dd.child(
                                                div().h_flex().child(
                                                    Button::new("copy-dkms-install-cmd")
                                                        .xsmall()
                                                        .outline()
                                                        .icon(IconName::Copy)
                                                        .label("Copy install command")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(
                                                                        cmd_for_copy.clone(),
                                                                    ),
                                                                );
                                                                this.show_toast(
                                                                    format!(
                                                                        "Copied: {cmd_for_copy}"
                                                                    ),
                                                                    false,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                ),
                                            )
                                        }),
                                )
                            })
                            .when(lb_mod_installed && loopbacks.is_empty(), |d| {
                                d.child(
                                    div()
                                        .h_flex()
                                        .flex_wrap()
                                        .gap_1()
                                        .child(
                                            Button::new("pkexec-modprobe-btn")
                                                .xsmall()
                                                .outline()
                                                .label("Load module (pkexec)")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    match load_v4l2loopback_via_pkexec(
                                                        10,
                                                        "LeCam Virtual Camera",
                                                    ) {
                                                        Ok(()) => {
                                                            this.show_toast(
                                                                "Loaded v4l2loopback (/dev/video10)"
                                                                    .to_owned(),
                                                                false,
                                                                cx,
                                                            );
                                                            this.engine.send(
                                                                Command::RefreshLoopbackDevices,
                                                            );
                                                        }
                                                        Err(err) => {
                                                            this.show_toast(
                                                                err.to_string(),
                                                                true,
                                                                cx,
                                                            );
                                                        }
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("copy-modprobe-cmd")
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Copy)
                                                .label("Copy cmd")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let cmd = v4l2loopback_modprobe_command(
                                                        10,
                                                        "LeCam Virtual Camera",
                                                    );
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(cmd),
                                                    );
                                                    this.show_toast(
                                                        "Copied modprobe command".to_owned(),
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("copy-modprobe-conf")
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Copy)
                                                .label("Boot config")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    let conf =
                                                        v4l2loopback_persistent_config_snippet(
                                                            10,
                                                            "LeCam Virtual Camera",
                                                        );
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(conf),
                                                    );
                                                    this.show_toast(
                                                        "Copied /etc/modprobe.d snippet"
                                                            .to_owned(),
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                )
                            })
                        }

                        #[cfg(not(target_os = "linux"))]
                        {
                            let guide = if cfg!(target_os = "windows") {
                                "Select \"LeCam Virtual Camera\" inside OBS Studio, Chrome, Zoom, Teams, or Discord."
                            } else {
                                "In OBS Studio, add a \"Syphon Client\" source and select \"LeCam\" for zero-copy Metal capture."
                            };
                            let el = el.child(
                                div()
                                    .p_2()
                                    .rounded_lg()
                                    .bg(primary.opacity(0.11))
                                    .border_1()
                                    .border_color(primary.opacity(0.28))
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .child(guide),
                            );
                            #[cfg(target_os = "windows")]
                            let el = el.when(!is_windows_vcam_registered(), |d| {
                                d.child(
                                    div().h_flex().child(
                                        Button::new("register-win-vcam-dll")
                                            .xsmall()
                                            .outline()
                                            .label("Register Virtual Camera DLL")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                match register_windows_vcam_dll() {
                                                    Ok(()) => {
                                                        this.show_toast(
                                                            "Registered LeCam Virtual Camera DLL"
                                                                .to_owned(),
                                                            false,
                                                            cx,
                                                        );
                                                        this.engine.send(Command::SetVirtualCam(
                                                            this.vcam_spec.clone(),
                                                        ));
                                                    }
                                                    Err(err) => {
                                                        this.show_toast(err.to_string(), true, cx);
                                                    }
                                                }
                                                cx.notify();
                                            })),
                                    ),
                                )
                            });
                            el
                        }
                    }),
            )
            .when_some(self.vcam_state.last_error.clone(), |el, err| {
                el.child(div().text_xs().text_color(warning).child(err))
            });

        // 2. Video Recording + Microphone Studio card
        let is_rec = matches!(self.recording_state, RecordingState::Active { .. });
        let containers = [
            ContainerFormat::Mkv,
            ContainerFormat::Mp4,
            ContainerFormat::Webm,
        ];
        let codecs = [
            VideoCodecPref::Auto,
            VideoCodecPref::H264,
            VideoCodecPref::Hevc,
            VideoCodecPref::Av1,
            VideoCodecPref::Vp9,
        ];
        let bitrates = [
            (3000u32, "3M"),
            (6000, "6M"),
            (12000, "12M"),
            (20000, "20M"),
        ];
        let gate_strengths = [(3u32, "Gentle"), (6, "Balanced"), (12, "Strong")];

        let db = self.stats.audio_level_db.clamp(-60.0, 0.0);
        let meter_pct = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let meter_color = if db > -6.0 {
            danger
        } else if db > -18.0 {
            warning
        } else {
            success
        };
        let threshold_db = self.record_spec.noise_threshold_db.clamp(-60, -10);
        let gate_pct = ((threshold_db as f32 + 60.0) / 60.0).clamp(0.0, 1.0);
        let noise_slider = self.ensure_noise_threshold_slider(threshold_db, window, cx);

        let audio_sources = self.audio_sources.clone();
        let default_mic_label = audio_sources
            .iter()
            .find(|a| a.is_default)
            .map(|a| format!("Default ({})", a.name))
            .unwrap_or_else(|| "System default".to_owned());

        let default_container = ContainerFormat::default_for_host();
        let cont_modified = self.record_spec.container != default_container;
        let br_modified = self.record_spec.bitrate_kbps != 6000;
        let codec_modified = self.record_spec.codec != VideoCodecPref::Auto;
        let thresh_modified = threshold_db != -38;
        let strength_modified = self.record_spec.noise_reduction_ratio != 6;
        let hp_modified = self.record_spec.noise_highpass_hz < 20;
        let has_rnnoise = rnnoise_available();

        let codec_short = match self.record_spec.codec {
            VideoCodecPref::Auto => "Auto HW",
            VideoCodecPref::H264 => "H.264",
            VideoCodecPref::Hevc => "HEVC",
            VideoCodecPref::Av1 => "AV1",
            VideoCodecPref::Vp9 => "VP9",
        };
        let format_summary = format!(
            "{} · {}M · {}",
            self.record_spec.container.extension().to_ascii_uppercase(),
            self.record_spec.bitrate_kbps / 1000,
            codec_short
        );
        let dsp_summary = if !self.record_spec.noise_filter_enabled
            && !self.record_spec.vocal_compressor_enabled
            && !self.record_spec.limiter_enabled
        {
            "Raw bypass".to_owned()
        } else if self.record_spec.noise_filter_enabled {
            format!(
                "RNNoise {threshold_db} dB{}",
                if self.record_spec.vocal_compressor_enabled {
                    " · Comp"
                } else {
                    ""
                }
            )
        } else {
            "Dynamics only".to_owned()
        };

        let rec_fmt_open = self.show_rec_format;
        let audio_dsp_open = self.show_audio_dsp;
        let is_editing_thresh =
            self.active_numeric_edit.as_ref() == Some(&NumericEditTarget::NoiseThreshold);

        let hl_rec = self.highlighted_inspector == Some(InspectorHighlight::OutputRecording);
        let hl_rec_fmt =
            self.highlighted_inspector == Some(InspectorHighlight::OutputRecordingFormat);
        let hl_audio_dsp = self.highlighted_inspector == Some(InspectorHighlight::OutputAudioDsp);
        let rec_card = section_card(cx, "Recording & microphone")
            .id("insp-anchor-rec")
            .anchor_scroll(hl_rec.then(|| self.inspector_scroll_anchor.clone()))
            .when(hl_rec, |d| d.border_color(primary.opacity(0.75)))
            // Primary upfront: Microphone switch, source picker, 1-click Audio Presets, live meter
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .font_medium()
                            .child("Microphone audio")
                            .child(info_tip(
                                "info-rec-mic",
                                "Capture microphone audio alongside video recordings, processed in real time through RNNoise and studio dynamics.",
                            )),
                    )
                    .child(
                        Switch::new("rec-mic-sw")
                            .checked(self.record_spec.include_audio)
                            .disabled(is_rec)
                            .accessibility_label("Record microphone audio")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.record_spec.include_audio = *checked;
                                this.push_record_spec(cx);
                            })),
                    ),
            )
            .when(self.record_spec.include_audio, |el| {
                let pills: Vec<AnyElement> = std::iter::once((None, default_mic_label))
                    .chain(audio_sources.into_iter().map(|a| (Some(a.id), a.name)))
                    .enumerate()
                    .map(|(i, (id_opt, label))| {
                        let sel = self.record_spec.audio_device == id_opt;
                        let b = Button::new(("mic-dev", i))
                            .xsmall()
                            .disabled(is_rec)
                            .icon(IconName::Mic)
                            .selected(sel)
                            .label(label);
                        let b = if sel { b.primary() } else { b.outline() };
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            this.record_spec.audio_device = id_opt.clone();
                            this.push_record_spec(cx);
                        }))
                        .into_any_element()
                    })
                    .collect();
                el.child(div().h_flex().flex_wrap().gap_1().children(pills))
                    // Quick one-click studio audio presets
                    .child({
                        let rs = &self.record_spec;
                        let is_natural = rs.noise_filter_enabled
                            && rs.noise_highpass_hz == 85
                            && rs.noise_threshold_db == -42
                            && rs.noise_reduction_ratio == 3
                            && !rs.vocal_compressor_enabled
                            && rs.limiter_enabled;
                        let is_broadcast = rs.noise_filter_enabled
                            && rs.noise_highpass_hz == 85
                            && rs.noise_threshold_db == -38
                            && rs.noise_reduction_ratio == 6
                            && rs.vocal_compressor_enabled
                            && rs.limiter_enabled;
                        let is_noisy = rs.noise_filter_enabled
                            && rs.noise_highpass_hz == 100
                            && rs.noise_threshold_db == -34
                            && rs.noise_reduction_ratio == 12
                            && rs.vocal_compressor_enabled
                            && rs.limiter_enabled;
                        let is_raw = !rs.noise_filter_enabled
                            && !rs.vocal_compressor_enabled
                            && !rs.limiter_enabled;

                        let mk_preset_btn =
                            |id: &'static str, lbl: &'static str, tip: &'static str, sel: bool| {
                                let b = Button::new(id)
                                    .xsmall()
                                    .disabled(is_rec)
                                    .selected(sel)
                                    .label(lbl)
                                    .tooltip(tip);
                                if sel { b.primary() } else { b.outline() }
                            };

                        div()
                            .v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Audio preset")
                                    .child(info_tip(
                                        "info-aud-preset",
                                        "One-click vocal chains combining RNNoise suppression, high-pass rumble removal, 3:1 compressor, and -1 dBFS limiter.",
                                    )),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(
                                        mk_preset_btn(
                                            "aud-preset-natural",
                                            "Natural",
                                            "Light RNNoise (-42 dB) + 85 Hz HPF + peak limiter",
                                            is_natural,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.record_spec.noise_filter_enabled = true;
                                            this.record_spec.noise_highpass_hz = 85;
                                            this.record_spec.noise_threshold_db = -42;
                                            this.record_spec.noise_reduction_ratio = 3;
                                            this.record_spec.vocal_compressor_enabled = false;
                                            this.record_spec.limiter_enabled = true;
                                            this.push_record_spec(cx);
                                        })),
                                    )
                                    .child(
                                        mk_preset_btn(
                                            "aud-preset-broadcast",
                                            "Broadcast",
                                            "Balanced RNNoise (-38 dB) + 3:1 vocal compressor + -1 dBFS limiter",
                                            is_broadcast,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.record_spec.noise_filter_enabled = true;
                                            this.record_spec.noise_highpass_hz = 85;
                                            this.record_spec.noise_threshold_db = -38;
                                            this.record_spec.noise_reduction_ratio = 6;
                                            this.record_spec.vocal_compressor_enabled = true;
                                            this.record_spec.limiter_enabled = true;
                                            this.push_record_spec(cx);
                                        })),
                                    )
                                    .child(
                                        mk_preset_btn(
                                            "aud-preset-noisy",
                                            "Noisy Room",
                                            "Strong RNNoise (-34 dB) + 100 Hz HPF + compressor + limiter",
                                            is_noisy,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.record_spec.noise_filter_enabled = true;
                                            this.record_spec.noise_highpass_hz = 100;
                                            this.record_spec.noise_threshold_db = -34;
                                            this.record_spec.noise_reduction_ratio = 12;
                                            this.record_spec.vocal_compressor_enabled = true;
                                            this.record_spec.limiter_enabled = true;
                                            this.push_record_spec(cx);
                                        })),
                                    )
                                    .child(
                                        mk_preset_btn(
                                            "aud-preset-raw",
                                            "Raw",
                                            "Bypass all DSP and record unmodified microphone input",
                                            is_raw,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.record_spec.noise_filter_enabled = false;
                                            this.record_spec.vocal_compressor_enabled = false;
                                            this.record_spec.limiter_enabled = false;
                                            this.push_record_spec(cx);
                                        })),
                                    ),
                            )
                    })
                    // Live level bar with threshold marker (always visible for instant mic check)
                    .child(
                        div()
                            .v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .h_flex()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(if self.record_spec.noise_filter_enabled {
                                        "Filtered mic level"
                                    } else {
                                        "Mic level"
                                    })
                                    .child(format!("{db:.1} dB")),
                            )
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .h(px(8.0))
                                    .rounded_full()
                                    .bg(well_bg)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(meter_pct))
                                            .rounded_full()
                                            .bg(meter_color),
                                    )
                                    .when(self.record_spec.noise_filter_enabled, |bar| {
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
                    )
                    // Collapsible Fine-Tune Audio DSP block
                    .child(
                        div()
                            .id("insp-anchor-audio-dsp")
                            .pt_1p5()
                            .border_t_1()
                            .border_color(border.opacity(0.55))
                            .when(hl_audio_dsp, |d| {
                                d.p_2()
                                    .rounded_lg()
                                    .bg(primary.opacity(0.08))
                                    .border_1()
                                    .border_color(primary.opacity(0.70))
                            })
                            .anchor_scroll(
                                hl_audio_dsp.then(|| self.inspector_scroll_anchor.clone()),
                            )
                            .v_flex()
                            .gap_2()
                            .child(collapsible_header(
                                "toggle-audio-dsp",
                                "Audio DSP tuning",
                                &dsp_summary,
                                audio_dsp_open,
                                cx,
                                cx.listener(|this, _, _, cx| {
                                    this.show_audio_dsp = !this.show_audio_dsp;
                                    cx.notify();
                                }),
                            ))
                            .when(audio_dsp_open, |dsp| {
                                dsp.child(
                                    div()
                                        .p_2p5()
                                        .rounded_lg()
                                        .bg(well_bg.opacity(0.6))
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
                                                        .h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .text_xs()
                                                        .font_medium()
                                                        .child(
                                                            Icon::new(IconName::AudioLines)
                                                                .xsmall(),
                                                        )
                                                        .child(if has_rnnoise {
                                                            "RNNoise denoise"
                                                        } else {
                                                            "Noise gate"
                                                        })
                                                        .child(info_tip(
                                                            "info-rec-denoise",
                                                            "Pure-Rust neural RNNoise suppression paired with a smooth noise gate to silence fans, AC, and keyboard clicks between words.",
                                                        )),
                                                )
                                                .child(
                                                    Switch::new("rec-denoise-sw")
                                                        .checked(
                                                            self.record_spec.noise_filter_enabled,
                                                        )
                                                        .disabled(is_rec)
                                                        .accessibility_label(
                                                            "Microphone noise filter",
                                                        )
                                                        .on_click(cx.listener(
                                                            |this, checked: &bool, _, cx| {
                                                                this.record_spec
                                                                    .noise_filter_enabled =
                                                                    *checked;
                                                                this.push_record_spec(cx);
                                                            },
                                                        )),
                                                ),
                                        )
                                        .when(self.record_spec.noise_filter_enabled, |nf| {
                                            let dec_db = (threshold_db - 1).clamp(-60, -10);
                                            let inc_db = (threshold_db + 1).clamp(-60, -10);
                                            nf.child(
                                                div()
                                                    .v_flex()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .h_flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .child(
                                                                div()
                                                                    .h_flex()
                                                                    .items_center()
                                                                    .gap_1()
                                                                    .when(thresh_modified, |d| {
                                                                        d.child(modified_dot())
                                                                    })
                                                                    .child("Gate threshold")
                                                                    .child(info_tip(
                                                                        "info-rec-thresh",
                                                                        "Sounds quieter than this dB threshold (gold notch on the mic meter) are attenuated during pauses.",
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .h_flex()
                                                                    .items_center()
                                                                    .gap_0p5()
                                                                    .child(
                                                                        Button::new("thresh-dec")
                                                                            .xsmall()
                                                                            .ghost()
                                                                            .disabled(
                                                                                is_rec
                                                                                    || threshold_db
                                                                                        <= -60,
                                                                            )
                                                                            .icon(IconName::Minus)
                                                                            .tooltip("Lower by 1 dB")
                                                                            .on_click(cx.listener(
                                                                                move |this, _, _, cx| {
                                                                                    this.record_spec
                                                                                        .noise_threshold_db =
                                                                                        dec_db;
                                                                                    this.push_record_spec(
                                                                                        cx,
                                                                                    );
                                                                                },
                                                                            )),
                                                                    )
                                                                    .child(if is_editing_thresh {
                                                                        div()
                                                                            .w(px(58.0))
                                                                            .key_context(
                                                                                "LeCamTextInput",
                                                                            )
                                                                            .child(
                                                                                Input::new(
                                                                                    &self
                                                                                        .numeric_edit_input,
                                                                                )
                                                                                .xsmall(),
                                                                            )
                                                                            .into_any_element()
                                                                    } else {
                                                                        let init_str =
                                                                            threshold_db.to_string();
                                                                        Button::new("thresh-val")
                                                                            .xsmall()
                                                                            .outline()
                                                                            .disabled(is_rec)
                                                                            .label(format!(
                                                                                "{threshold_db} dB"
                                                                            ))
                                                                            .tooltip(
                                                                                "Click to type exact dB threshold",
                                                                            )
                                                                            .on_click(cx.listener(
                                                                                move |this, _, window, cx| {
                                                                                    this.begin_numeric_edit(
                                                                                        NumericEditTarget::NoiseThreshold,
                                                                                        init_str.clone(),
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                },
                                                                            ))
                                                                            .into_any_element()
                                                                    })
                                                                    .child(
                                                                        Button::new("thresh-inc")
                                                                            .xsmall()
                                                                            .ghost()
                                                                            .disabled(
                                                                                is_rec
                                                                                    || threshold_db
                                                                                        >= -10,
                                                                            )
                                                                            .icon(IconName::Plus)
                                                                            .tooltip("Raise by 1 dB")
                                                                            .on_click(cx.listener(
                                                                                move |this, _, _, cx| {
                                                                                    this.record_spec
                                                                                        .noise_threshold_db =
                                                                                        inc_db;
                                                                                    this.push_record_spec(
                                                                                        cx,
                                                                                    );
                                                                                },
                                                                            )),
                                                                    )
                                                                    .child(
                                                                        Button::new(
                                                                            "reset-gate-thresh",
                                                                        )
                                                                        .xsmall()
                                                                        .ghost()
                                                                        .disabled(
                                                                            is_rec
                                                                                || !thresh_modified,
                                                                        )
                                                                        .icon(IconName::RotateCcw)
                                                                        .tooltip(
                                                                            "Reset threshold to -38 dB",
                                                                        )
                                                                        .on_click(cx.listener(
                                                                            |this, _, _, cx| {
                                                                                this.record_spec
                                                                                    .noise_threshold_db =
                                                                                    -38;
                                                                                this.push_record_spec(
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        )),
                                                                    ),
                                                            ),
                                                    )
                                                    .child(
                                                        Slider::new(&noise_slider).disabled(is_rec),
                                                    )
                                                    .child(render_calibrated_scale(
                                                        -60.0, -10.0, 1.0, -38.0, " dB", cx,
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .h_flex()
                                                            .items_center()
                                                            .gap_1()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .when(strength_modified, |d| {
                                                                d.child(modified_dot())
                                                            })
                                                            .child("Strength")
                                                            .child(info_tip(
                                                                "info-rec-strength",
                                                                "Controls how aggressively background noise is attenuated when the gate closes.",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .h_flex()
                                                            .items_center()
                                                            .gap_1()
                                                            .children(
                                                                gate_strengths
                                                                    .into_iter()
                                                                    .enumerate()
                                                                    .map(|(i, (ratio, lbl))| {
                                                                        let sel = self
                                                                            .record_spec
                                                                            .noise_reduction_ratio
                                                                            == ratio;
                                                                        let b = Button::new((
                                                                            "gate-ratio",
                                                                            i,
                                                                        ))
                                                                        .xsmall()
                                                                        .disabled(is_rec)
                                                                        .selected(sel)
                                                                        .label(lbl);
                                                                        let b = if sel {
                                                                            b.primary()
                                                                        } else {
                                                                            b.outline()
                                                                        };
                                                                        b.on_click(cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                this.record_spec
                                                                                    .noise_reduction_ratio =
                                                                                    ratio;
                                                                                this.push_record_spec(
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        ))
                                                                    }),
                                                            )
                                                            .child(
                                                                Button::new("reset-gate-strength")
                                                                    .xsmall()
                                                                    .ghost()
                                                                    .disabled(
                                                                        is_rec
                                                                            || !strength_modified,
                                                                    )
                                                                    .icon(IconName::RotateCcw)
                                                                    .tooltip(
                                                                        "Reset strength to Balanced",
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.record_spec
                                                                                .noise_reduction_ratio =
                                                                                6;
                                                                            this.push_record_spec(
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .h_flex()
                                                            .items_center()
                                                            .gap_1()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .when(hp_modified, |d| {
                                                                d.child(modified_dot())
                                                            })
                                                            .child("Rumble filter (85 Hz)")
                                                            .child(info_tip(
                                                                "info-rec-hpf",
                                                                "High-pass filter cutting low-frequency desk thumps, AC hum, and mic stand rumble below 85 Hz.",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .h_flex()
                                                            .items_center()
                                                            .gap_1()
                                                            .child(
                                                                Button::new("reset-hp-filter")
                                                                    .xsmall()
                                                                    .ghost()
                                                                    .disabled(
                                                                        is_rec || !hp_modified,
                                                                    )
                                                                    .icon(IconName::RotateCcw)
                                                                    .tooltip(
                                                                        "Reset rumble filter to On",
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this, _, _, cx| {
                                                                            this.record_spec
                                                                                .noise_highpass_hz =
                                                                                85;
                                                                            this.push_record_spec(
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            )
                                                            .child(
                                                                Switch::new("rec-hp-sw")
                                                                    .checked(
                                                                        self.record_spec
                                                                            .noise_highpass_hz
                                                                            >= 20,
                                                                    )
                                                                    .disabled(is_rec)
                                                                    .accessibility_label(
                                                                        "High-pass rumble filter",
                                                                    )
                                                                    .on_click(cx.listener(
                                                                        |this,
                                                                         checked: &bool,
                                                                         _,
                                                                         cx| {
                                                                            this.record_spec
                                                                                .noise_highpass_hz =
                                                                                if *checked {
                                                                                    85
                                                                                } else {
                                                                                    0
                                                                                };
                                                                            this.push_record_spec(
                                                                                cx,
                                                                            );
                                                                        },
                                                                    )),
                                                            ),
                                                    ),
                                            )
                                        })
                                        .child(
                                            div()
                                                .pt_1p5()
                                                .border_t_1()
                                                .border_color(border.opacity(0.55))
                                                .v_flex()
                                                .gap_1p5()
                                                .child(
                                                    div()
                                                        .h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .text_xs()
                                                        .child(
                                                            div()
                                                                .h_flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .when(
                                                                    self.record_spec
                                                                        .vocal_compressor_enabled,
                                                                    |d| d.child(modified_dot()),
                                                                )
                                                                .child("Vocal compressor (3:1)")
                                                                .child(info_tip(
                                                                    "info-rec-comp",
                                                                    "Soft-knee 3:1 compressor with auto makeup gain so quiet and loud speech stay evenly balanced.",
                                                                )),
                                                        )
                                                        .child(
                                                            Switch::new("rec-comp-sw")
                                                                .checked(
                                                                    self.record_spec
                                                                        .vocal_compressor_enabled,
                                                                )
                                                                .disabled(is_rec)
                                                                .accessibility_label(
                                                                    "Vocal compressor",
                                                                )
                                                                .on_click(cx.listener(
                                                                    |this,
                                                                     checked: &bool,
                                                                     _,
                                                                     cx| {
                                                                        this.record_spec
                                                                            .vocal_compressor_enabled =
                                                                            *checked;
                                                                        this.push_record_spec(cx);
                                                                    },
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .h_flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .text_xs()
                                                        .child(
                                                            div()
                                                                .h_flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .when(
                                                                    self.record_spec
                                                                        .limiter_enabled,
                                                                    |d| d.child(modified_dot()),
                                                                )
                                                                .child("Peak limiter (-1 dBFS)")
                                                                .child(info_tip(
                                                                    "info-rec-lim",
                                                                    "Brickwall safety limiter capping peaks at -1.0 dBFS to prevent harsh digital distortion.",
                                                                )),
                                                        )
                                                        .child(
                                                            Switch::new("rec-lim-sw")
                                                                .checked(
                                                                    self.record_spec
                                                                        .limiter_enabled,
                                                                )
                                                                .disabled(is_rec)
                                                                .accessibility_label(
                                                                    "Brickwall peak limiter",
                                                                )
                                                                .on_click(cx.listener(
                                                                    |this,
                                                                     checked: &bool,
                                                                     _,
                                                                     cx| {
                                                                        this.record_spec
                                                                            .limiter_enabled =
                                                                            *checked;
                                                                        this.push_record_spec(cx);
                                                                    },
                                                                )),
                                                        ),
                                                ),
                                        ),
                                )
                            }),
                    )
            })
            // Collapsible Video Format, Bitrate & Codec drawer (clean summary pill when collapsed)
            .child(
                div()
                    .id("insp-anchor-rec-fmt")
                    .pt_1p5()
                    .border_t_1()
                    .border_color(border.opacity(0.55))
                    .when(hl_rec_fmt, |d| {
                        d.p_2()
                            .rounded_lg()
                            .bg(primary.opacity(0.08))
                            .border_1()
                            .border_color(primary.opacity(0.70))
                    })
                    .anchor_scroll(hl_rec_fmt.then(|| self.inspector_scroll_anchor.clone()))
                    .v_flex()
                    .gap_2()
                    .child(collapsible_header(
                        "toggle-rec-format",
                        "Video format & codec",
                        &format_summary,
                        rec_fmt_open,
                        cx,
                        cx.listener(|this, _, _, cx| {
                            this.show_rec_format = !this.show_rec_format;
                            cx.notify();
                        }),
                    ))
                    .when(rec_fmt_open, |fmt| {
                        fmt.child(
                            div()
                                .v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1()
                                                .text_xs()
                                                .text_color(muted)
                                                .when(cont_modified, |d| d.child(modified_dot()))
                                                .child("Container")
                                                .child(info_tip(
                                                    "info-rec-cont",
                                                    if cfg!(target_os = "linux") {
                                                        "MKV is crash-safe if power drops; MP4 is universal across editors/phones; WebM is web-native (VP9/AV1)."
                                                    } else {
                                                        "Native OS recording writes universal MP4 (H.264/HEVC + AAC) with hardware acceleration."
                                                    },
                                                )),
                                        )
                                        .child(
                                            Button::new("reset-rec-cont")
                                                .xsmall()
                                                .ghost()
                                                .disabled(is_rec || !cont_modified)
                                                .icon(IconName::RotateCcw)
                                                .tooltip(format!(
                                                    "Reset container to {}",
                                                    default_container.extension().to_ascii_uppercase()
                                                ))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.record_spec.container = default_container;
                                                    this.push_record_spec(cx);
                                                })),
                                        ),
                                )
                                .child(div().h_flex().flex_wrap().gap_1().children(
                                    containers.into_iter().enumerate().map(|(i, c)| {
                                        let sel = self.record_spec.container == c;
                                        let supported = c.supported_on_host();
                                        let mut b = Button::new(("rec-cont", i))
                                            .xsmall()
                                            .disabled(is_rec || !supported)
                                            .when(!supported, |btn| btn.opacity(0.35))
                                            .selected(sel)
                                            .label(c.extension().to_ascii_uppercase());
                                        if !supported {
                                            b = b.tooltip("Native MP4 recording only on this OS");
                                        }
                                        let b = if sel { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.record_spec.container = c;
                                            if !codec_supported_for_container(
                                                c,
                                                this.record_spec.codec,
                                            ) {
                                                this.record_spec.codec = VideoCodecPref::Auto;
                                            }
                                            this.push_record_spec(cx);
                                        }))
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1()
                                                .text_xs()
                                                .text_color(muted)
                                                .when(br_modified, |d| d.child(modified_dot()))
                                                .child("Bitrate")
                                                .child(info_tip(
                                                    "info-rec-br",
                                                    "Video encoding data rate. 6M is ideal for 720p/1080p calls; 12M–20M preserves crisp motion for editing.",
                                                )),
                                        )
                                        .child(
                                            Button::new("reset-rec-br")
                                                .xsmall()
                                                .ghost()
                                                .disabled(is_rec || !br_modified)
                                                .icon(IconName::RotateCcw)
                                                .tooltip("Reset bitrate to 6 Mbps")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.record_spec.bitrate_kbps = 6000;
                                                    this.push_record_spec(cx);
                                                })),
                                        ),
                                )
                                .child(div().h_flex().flex_wrap().gap_1().children(
                                    bitrates.into_iter().enumerate().map(|(i, (kbps, lbl))| {
                                        let sel = self.record_spec.bitrate_kbps == kbps;
                                        let b = Button::new(("rec-br", i))
                                            .xsmall()
                                            .disabled(is_rec)
                                            .selected(sel)
                                            .label(lbl);
                                        let b = if sel { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.record_spec.bitrate_kbps = kbps;
                                            this.push_record_spec(cx);
                                        }))
                                    }),
                                )),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1()
                                                .text_xs()
                                                .text_color(muted)
                                                .when(codec_modified, |d| d.child(modified_dot()))
                                                .child("Video codec")
                                                .child(info_tip(
                                                    "info-rec-codec",
                                                    "Auto HW automatically picks hardware encoding (NVENC/VA-API on Linux, Media Foundation on Windows, VideoToolbox on macOS) with clean fallback.",
                                                )),
                                        )
                                        .child(
                                            Button::new("reset-rec-codec")
                                                .xsmall()
                                                .ghost()
                                                .disabled(is_rec || !codec_modified)
                                                .icon(IconName::RotateCcw)
                                                .tooltip("Reset codec to Auto HW")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.record_spec.codec = VideoCodecPref::Auto;
                                                    this.push_record_spec(cx);
                                                })),
                                        ),
                                )
                                .child(div().h_flex().flex_wrap().gap_1().children(
                                    codecs.into_iter().enumerate().map(|(i, c)| {
                                        let sel = self.record_spec.codec == c;
                                        let os_supported = c.supported_on_host();
                                        let container_compat = codec_supported_for_container(
                                            self.record_spec.container,
                                            c,
                                        );
                                        let compat = os_supported && container_compat;
                                        let short = match c {
                                            VideoCodecPref::Auto => "Auto HW",
                                            VideoCodecPref::H264 => "H.264",
                                            VideoCodecPref::Hevc => "HEVC",
                                            VideoCodecPref::Av1 => "AV1",
                                            VideoCodecPref::Vp9 => "VP9",
                                        };
                                        let mut b = Button::new(("rec-codec", i))
                                            .xsmall()
                                            .disabled(is_rec || !compat)
                                            .when(!compat, |btn| btn.opacity(0.35))
                                            .selected(sel)
                                            .label(short);
                                        if !os_supported {
                                            b = b.tooltip("Not supported by native recorder on this OS");
                                        } else if !container_compat {
                                            b = b.tooltip("Not supported in WebM container");
                                        }
                                        let b = if sel { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.record_spec.codec = c;
                                            this.push_record_spec(cx);
                                        }))
                                    }),
                                )),
                        )
                    }),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_xs()
                            .text_color(muted)
                            .child(format!(
                                "Saves to: {}",
                                self.record_spec
                                    .output_dir
                                    .clone()
                                    .unwrap_or_else(ConfigStore::default_videos_dir)
                                    .display()
                            )),
                    )
                    .child(
                        Button::new("rec-change-dir")
                            .xsmall()
                            .ghost()
                            .label("Folder →")
                            .tooltip("Change output folders in Studio Settings")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_settings_modal(SettingsTab::General, cx);
                            })),
                    ),
            );

        // 3. Snapshots card
        let snap_formats = [
            SnapshotFormat::Png,
            SnapshotFormat::Jpeg,
            SnapshotFormat::Webp,
            SnapshotFormat::Avif,
        ];
        let timers = [(0u32, "0s"), (3, "3s"), (5, "5s"), (10, "10s")];
        let bursts = [
            (1u32, "1×"),
            (3, "3×"),
            (5, "5×"),
            (10, "10×"),
            (15, "15×"),
            (20, "20×"),
        ];

        let snap_fmt_mod = self.snapshot_spec.format != SnapshotFormat::Png;
        let snap_timer_mod = self.snapshot_spec.delay_secs != 0;
        let snap_burst_mod = self.snapshot_spec.burst_count != 1;
        let snap_fx_mod = !self.snapshot_spec.apply_effects;
        let snap_cb_mod = self.snapshot_spec.copy_to_clipboard;
        let snap_adv_open = self.show_snap_advanced;
        let snap_adv_summary = format!(
            "{}{}",
            if self.snapshot_spec.apply_effects {
                "Effects on"
            } else {
                "Raw frame"
            },
            if self.snapshot_spec.copy_to_clipboard {
                " · Clipboard"
            } else {
                ""
            }
        );

        let hl_snap = self.highlighted_inspector == Some(InspectorHighlight::OutputSnapshots);
        let snap_card = section_card(cx, "Snapshots")
            .id("insp-anchor-snap")
            .anchor_scroll(hl_snap.then(|| self.inspector_scroll_anchor.clone()))
            .when(hl_snap, |d| d.border_color(primary.opacity(0.75)))
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(snap_fmt_mod, |d| d.child(modified_dot()))
                                    .child("Image format")
                                    .child(info_tip(
                                        "info-snap-fmt",
                                        "PNG is lossless; JPEG is universal; WebP and AVIF deliver crisp quality at tiny file sizes.",
                                    )),
                            )
                            .child(
                                Button::new("reset-snap-fmt")
                                    .xsmall()
                                    .ghost()
                                    .disabled(!snap_fmt_mod)
                                    .icon(IconName::RotateCcw)
                                    .tooltip("Reset image format to PNG")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.snapshot_spec.format = SnapshotFormat::Png;
                                        this.persist_ui_prefs();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().h_flex().flex_wrap().gap_1().children(
                        snap_formats.into_iter().enumerate().map(|(i, sf)| {
                            let sel = self.snapshot_spec.format == sf;
                            let b = Button::new(("snap-fmt", i))
                                .xsmall()
                                .selected(sel)
                                .label(sf.label());
                            let b = if sel { b.primary() } else { b.outline() };
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.snapshot_spec.format = sf;
                                this.persist_ui_prefs();
                                cx.notify();
                            }))
                        }),
                    )),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(snap_timer_mod, |d| d.child(modified_dot()))
                                    .child("Self-timer")
                                    .child(info_tip(
                                        "info-snap-timer",
                                        "Countdown delay before capturing a snapshot so you can step back and pose.",
                                    )),
                            )
                            .child(
                                Button::new("reset-snap-timer")
                                    .xsmall()
                                    .ghost()
                                    .disabled(!snap_timer_mod)
                                    .icon(IconName::RotateCcw)
                                    .tooltip("Reset timer to 0s")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.snapshot_spec.delay_secs = 0;
                                        this.persist_ui_prefs();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().h_flex().flex_wrap().gap_1().children(
                        timers.into_iter().map(|(s, lbl)| {
                            let sel = self.snapshot_spec.delay_secs == s;
                            let b = Button::new(("snap-timer", s as usize))
                                .xsmall()
                                .selected(sel)
                                .label(lbl);
                            let b = if sel { b.primary() } else { b.outline() };
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.snapshot_spec.delay_secs = s;
                                this.persist_ui_prefs();
                                cx.notify();
                            }))
                        }),
                    )),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(snap_burst_mod, |d| d.child(modified_dot()))
                                    .child("Burst count")
                                    .child(info_tip(
                                        "info-snap-burst",
                                        "Captures multiple sequential photos in rapid succession from a single shutter press.",
                                    )),
                            )
                            .child(
                                Button::new("reset-snap-burst")
                                    .xsmall()
                                    .ghost()
                                    .disabled(!snap_burst_mod)
                                    .icon(IconName::RotateCcw)
                                    .tooltip("Reset burst count to 1×")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.snapshot_spec.burst_count = 1;
                                        this.persist_ui_prefs();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().h_flex().flex_wrap().gap_1().children(
                        bursts.into_iter().map(|(n, lbl)| {
                            let sel = self.snapshot_spec.burst_count == n;
                            let b = Button::new(("snap-burst", n as usize))
                                .xsmall()
                                .selected(sel)
                                .label(lbl);
                            let b = if sel { b.primary() } else { b.outline() };
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.snapshot_spec.burst_count = n;
                                this.persist_ui_prefs();
                                cx.notify();
                            }))
                        }),
                    )),
            )
            .child(
                div()
                    .pt_1p5()
                    .border_t_1()
                    .border_color(border.opacity(0.55))
                    .v_flex()
                    .gap_2()
                    .child(collapsible_header(
                        "toggle-snap-adv",
                        "Capture options",
                        &snap_adv_summary,
                        snap_adv_open,
                        cx,
                        cx.listener(|this, _, _, cx| {
                            this.show_snap_advanced = !this.show_snap_advanced;
                            cx.notify();
                        }),
                    ))
                    .when(snap_adv_open, |opt| {
                        opt.child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .when(snap_fx_mod, |d| d.child(modified_dot()))
                                        .child("Apply shader effects")
                                        .child(info_tip(
                                            "info-snap-fx",
                                            "Include active GPU color grading, LUTs, and overlays in saved photos. Turn off to save raw sensor frames.",
                                        )),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Button::new("reset-snap-fx")
                                                .xsmall()
                                                .ghost()
                                                .disabled(!snap_fx_mod)
                                                .icon(IconName::RotateCcw)
                                                .tooltip("Reset to On")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.snapshot_spec.apply_effects = true;
                                                    this.persist_ui_prefs();
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Switch::new("snap-fx-sw")
                                                .checked(self.snapshot_spec.apply_effects)
                                                .accessibility_label(
                                                    "Apply shader effects to snapshot",
                                                )
                                                .on_click(cx.listener(
                                                    |this, checked: &bool, _, cx| {
                                                        this.snapshot_spec.apply_effects = *checked;
                                                        this.persist_ui_prefs();
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .when(snap_cb_mod, |d| d.child(modified_dot()))
                                        .child("Copy to clipboard")
                                        .child(info_tip(
                                            "info-snap-cb",
                                            "Automatically copy each captured photo to your desktop clipboard for instant pasting into chat or docs.",
                                        )),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            Button::new("reset-snap-cb")
                                                .xsmall()
                                                .ghost()
                                                .disabled(!snap_cb_mod)
                                                .icon(IconName::RotateCcw)
                                                .tooltip("Reset to Off")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.snapshot_spec.copy_to_clipboard = false;
                                                    this.persist_ui_prefs();
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Switch::new("snap-cb-sw")
                                                .checked(self.snapshot_spec.copy_to_clipboard)
                                                .accessibility_label("Copy snapshot to clipboard")
                                                .on_click(cx.listener(
                                                    |this, checked: &bool, _, cx| {
                                                        this.snapshot_spec.copy_to_clipboard =
                                                            *checked;
                                                        this.persist_ui_prefs();
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                ),
                        )
                    }),
            );

        div()
            .v_flex()
            .gap_3()
            .child(vcam_card)
            .child(rec_card)
            .child(snap_card)
    }

    /// Dedicated **Presets** tab with live GPU preview swatches & Scene Profiles.
    fn render_presets_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let well_bg = cx.theme().muted;
        let border = cx.theme().border;

        let presets_list: Vec<AnyElement> = self
            .presets
            .iter()
            .enumerate()
            .map(|(i, pr)| {
                let is_sel = self.active_preset.as_deref() == Some(pr.id.as_str());
                let pid_apply = pr.id.clone();
                let pid_del = pr.id.clone();
                let swatch = self.preset_swatches.get(&pr.id).cloned();
                let thumb: AnyElement = if let Some(image) = swatch {
                    img(ImageSource::Image(image))
                        .w(px(64.0))
                        .h(px(36.0))
                        .flex_shrink_0()
                        .rounded_md()
                        .border_1()
                        .border_color(if is_sel { cx.theme().primary } else { border })
                        .into_any_element()
                } else {
                    div()
                        .w(px(64.0))
                        .h(px(36.0))
                        .flex_shrink_0()
                        .rounded_md()
                        .bg(well_bg)
                        .border_1()
                        .border_color(border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(IconName::Sparkles).xsmall().text_color(muted))
                        .into_any_element()
                };
                let b = Button::new(("preset-item", i))
                    .small()
                    .flex_1()
                    .selected(is_sel)
                    .label(pr.name.clone());
                let b = if is_sel { b.primary() } else { b.outline() };
                div()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(thumb)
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
        let hl_presets = self.highlighted_inspector == Some(InspectorHighlight::PresetsTop);

        div()
            .v_flex()
            .gap_3()
            .child(
                section_card_with_info(
                    cx,
                    "Camera presets",
                    "info-presets-card",
                    "Per-camera snapshots of your hardware controls, resolution, and GPU effect stack with live GPU preview thumbnails.",
                )
                .id("insp-anchor-presets")
                .anchor_scroll(hl_presets.then(|| self.inspector_scroll_anchor.clone()))
                .when(hl_presets, |d| {
                    d.border_color(cx.theme().primary.opacity(0.75))
                })
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("Live preview swatches"),
                        )
                        .child(
                            Button::new("refresh-preset-swatches")
                                .xsmall()
                                .ghost()
                                .disabled(self.active_device.is_none())
                                .when(self.active_device.is_none(), |b| b.opacity(0.4))
                                .icon(IconName::RefreshCw)
                                .label("Refresh")
                                .tooltip("Re-render preset thumbnails from current camera frame")
                                .on_click(cx.listener(|this, _, _, _| {
                                    this.engine.send(Command::GeneratePresetSwatches);
                                })),
                        ),
                )
                .when(presets_list.is_empty(), |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Save your camera controls & effects as a reusable preset."),
                    )
                })
                .children(presets_list)
                .child(
                    div()
                        .pt_1()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(text_input_box(
                            Input::new(&preset_input)
                                .small()
                                .disabled(self.active_device.is_none()),
                        ))
                        .child(
                            Button::new("save-preset-btn")
                                .small()
                                .primary()
                                .icon(IconName::Plus)
                                .label("Save")
                                .disabled(self.active_device.is_none())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let raw = this.preset_name_input.read(cx).value().to_string();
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
            .child(
                section_card_with_info(
                    cx,
                    "Scene profiles",
                    "info-profiles-card",
                    "Global studio scenes (e.g. Meeting, Streaming, Low Light) that automatically apply your linked preset across cameras.",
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
                            .bg(well_bg)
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
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .text_xs()
                                            .text_color(muted)
                                            .child("Apply on camera connect")
                                            .child(info_tip(
                                                "info-prof-auto",
                                                "Automatically loads this profile's linked preset whenever you plug in or switch to the camera.",
                                            )),
                                    )
                                    .child(
                                        Switch::new("prof-auto-sw")
                                            .checked(prof.auto_apply_on_connect)
                                            .accessibility_label("Apply profile on camera connect")
                                            .on_click(cx.listener(
                                                move |this, checked: &bool, _, _| {
                                                    let mut updated = prof_auto.clone();
                                                    updated.auto_apply_on_connect = *checked;
                                                    this.engine
                                                        .send(Command::SaveProfile(updated));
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
                                            updated
                                                .device_presets
                                                .insert(dev.id.to_string(), preset_id.clone());
                                            this.engine.send(Command::SaveProfile(updated));
                                            this.show_toast(
                                                format!(
                                                    "Linked preset '{preset_id}' to '{}'",
                                                    prof_bind.name
                                                ),
                                                false,
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    )
                }),
            )
    }
}

/// Subtle, consistent hover info `(i)` trigger placed beside every setting & config option.
pub(crate) fn info_tip(
    id: impl Into<ElementId>,
    description: impl Into<SharedString>,
) -> impl IntoElement {
    Button::new(id)
        .xsmall()
        .ghost()
        .compact()
        .opacity(0.62)
        .icon(IconName::Info)
        .tooltip(description)
}

/// Calibrated precision scale ruler painted directly beneath every slider:
/// - Evenly spaced vertical tick marks across `[min, max]` (with step-aligned divisions when small)
/// - Warm `#E9C16C` gold anchor tick at the default value position
/// - Crisp `min`, `±step` level indicator, and `max` labels underneath
fn render_calibrated_scale<T>(
    min: f32,
    max: f32,
    step: f32,
    default_val: f32,
    unit: &str,
    cx: &Context<T>,
) -> Div {
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let span = (max - min).max(1e-5);
    let def_frac = ((default_val - min) / span).clamp(0.0, 1.0);
    let raw_steps = (span / step.max(1e-5)).round();
    let tick_divisions = if (2.0..=20.0).contains(&raw_steps) {
        raw_steps as usize
    } else {
        10usize
    };
    let tick_color = border;
    let gold_color = cx.theme().primary;

    let min_lbl = format!("{}{unit}", format_bound_compact(min, step));
    let max_lbl = format!("{}{unit}", format_bound_compact(max, step));
    let step_lbl = format!("±{}{unit}", format_step_compact(step));

    div()
        .v_flex()
        .gap_0p5()
        .mt_neg_0p5()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, (), window, _| {
                    let ox = f32::from(bounds.origin.x) + 6.0;
                    let oy = f32::from(bounds.origin.y);
                    let w = (f32::from(bounds.size.width) - 12.0).max(1.0);
                    let h = f32::from(bounds.size.height);

                    for i in 0..=tick_divisions {
                        let frac = (i as f32) / (tick_divisions as f32);
                        let is_major = i == 0 || i == tick_divisions || i * 2 == tick_divisions;
                        let th = if is_major { h } else { (h * 0.58).max(2.0) };
                        let rect = Bounds {
                            origin: point(px(ox + frac * w), px(oy)),
                            size: size(px(1.0), px(th)),
                        };
                        window.paint_quad(fill(rect, tick_color));
                    }

                    // Gold default/neutral anchor notch
                    let gx = ox + def_frac * w - 1.0;
                    let gold_rect = Bounds {
                        origin: point(px(gx), px(oy)),
                        size: size(px(2.0), px(h)),
                    };
                    window.paint_quad(fill(gold_rect, gold_color));
                },
            )
            .w_full()
            .h(px(6.0)),
        )
        .child(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .text_size(px(10.0))
                .text_color(muted.opacity(0.85))
                .child(min_lbl)
                .child(step_lbl)
                .child(max_lbl),
        )
}

fn format_float_for_step(val: f32, step: f32) -> String {
    if step >= 1.0 {
        format!("{val:.0}")
    } else if step >= 0.1 {
        format!("{val:.1}")
    } else if step >= 0.01 {
        format!("{val:.2}")
    } else {
        format!("{val:.3}")
    }
}

fn format_bound_compact(val: f32, step: f32) -> String {
    if (val - val.round()).abs() < 1e-4 {
        format!("{:.0}", val.round())
    } else {
        format_float_for_step(val, step)
    }
}

fn format_step_compact(step: f32) -> String {
    if (step - step.round()).abs() < 1e-4 {
        format!("{:.0}", step.round())
    } else if step >= 0.1 {
        format!("{step:.1}")
    } else if step >= 0.01 {
        format!("{step:.2}")
    } else {
        format!("{step:.3}")
    }
}

fn collapsible_header<T: 'static>(
    id: &'static str,
    title: &str,
    summary: &str,
    open: bool,
    cx: &Context<T>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let well_bg = cx.theme().muted;
    let border = cx.theme().border;
    let fg = cx.theme().foreground;
    div()
        .id(id)
        .w_full()
        .h_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .py_0p5()
        .px_1()
        .rounded_md()
        .cursor_pointer()
        .hover(|s| s.bg(well_bg.opacity(0.65)))
        .on_click(on_click)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .font_medium()
                .text_color(fg)
                .child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .xsmall()
                    .text_color(muted),
                )
                .child(title.to_owned()),
        )
        .when(!open && !summary.is_empty(), |d| {
            d.child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(well_bg)
                    .border_1()
                    .border_color(border.opacity(0.75))
                    .text_xs()
                    .text_color(muted)
                    .child(summary.to_owned()),
            )
        })
}

/// Wraps a GPUI `Input` in the `LeCamTextInput` key context so single-letter studio
/// shortcuts (`r`, `v`, `m`, `b`, `f`, `h`, `g`, `space`, arrows) never intercept typing.
pub(crate) fn text_input_box(input: Input) -> Div {
    div().flex_1().key_context("LeCamTextInput").child(input)
}

/// Crisp muted badge explaining why a control is disabled (makes disabled controls immediately
/// distinguishable from enabled controls sitting at `0`).
pub(crate) fn disabled_reason_pill<T>(cx: &Context<T>, reason: &str) -> Div {
    div()
        .px_1p5()
        .py_0p5()
        .rounded_sm()
        .bg(cx.theme().muted)
        .border_1()
        .border_color(cx.theme().border)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(reason.to_owned())
}

fn codec_supported_for_container(container: ContainerFormat, codec: VideoCodecPref) -> bool {
    match container {
        ContainerFormat::Webm => matches!(
            codec,
            VideoCodecPref::Auto | VideoCodecPref::Av1 | VideoCodecPref::Vp9
        ),
        ContainerFormat::Mkv | ContainerFormat::Mp4 => true,
    }
}

/// Determines whether a parameter on an effect node currently affects the output,
/// returning `(is_applicable, optional_short_reason_when_inactive)`.
fn effect_param_applicable(node: &EffectNodeSpec, key: &str) -> (bool, Option<&'static str>) {
    let f = |k: &str, def: f32| node.params.get(k).and_then(|v| v.as_f32()).unwrap_or(def);
    let has_image = node
        .params
        .get("image_path")
        .and_then(|v| v.as_path())
        .is_some_and(|p| !p.trim().is_empty());

    match (node.effect_id.as_str(), key) {
        ("lut_3d", "cube_path") => {
            let is_custom = node
                .params
                .get("preset")
                .and_then(|v| v.as_choice())
                .unwrap_or(0)
                == 2;
            (is_custom, (!is_custom).then_some("custom preset only"))
        }
        ("watermark", "corner" | "scale" | "margin" | "opacity") => {
            (has_image, (!has_image).then_some("select image first"))
        }
        ("frame_overlay", "opacity") => (has_image, (!has_image).then_some("select image first")),
        ("image_overlay", "corner" | "scale" | "margin") => {
            if !has_image {
                (false, Some("select image first"))
            } else {
                let is_corner = node
                    .params
                    .get("mode")
                    .and_then(|v| v.as_choice())
                    .unwrap_or(0)
                    == 0;
                (is_corner, (!is_corner).then_some("corner mode only"))
            }
        }
        ("image_overlay", "mode" | "opacity") => {
            (has_image, (!has_image).then_some("select image first"))
        }
        ("geometry_ptz", "pan" | "tilt") => {
            let zoomed = f("zoom", 1.0) > 1.001;
            (zoomed, (!zoomed).then_some("zoom > 1×"))
        }
        ("vignette", "softness") => {
            let active = f("intensity", 0.45) > 0.001;
            (active, (!active).then_some("intensity > 0"))
        }
        ("sharpen", "radius") => {
            let active = f("amount", 0.8) > 0.001;
            (active, (!active).then_some("amount > 0"))
        }
        ("denoise", "edge_threshold") => {
            let active = f("strength", 0.65) > 0.001;
            (active, (!active).then_some("strength > 0"))
        }
        ("monochrome", "style") => {
            let active = f("strength", 1.0) > 0.001;
            (active, (!active).then_some("blend > 0"))
        }
        ("background_matte", "blur_radius") => {
            let mode = node
                .params
                .get("mode")
                .and_then(|v| v.as_choice())
                .unwrap_or(0);
            let uses_blur = mode == 0 || mode == 2;
            (uses_blur, (!uses_blur).then_some("blur only"))
        }
        ("background_matte", "bg_image_path") => {
            let is_img = node
                .params
                .get("mode")
                .and_then(|v| v.as_choice())
                .unwrap_or(0)
                == 1;
            (is_img, (!is_img).then_some("image mode"))
        }
        _ => (true, None),
    }
}

/// Subtle warm gold indicator dot showing that a setting has been modified from its default.
pub(crate) fn modified_dot() -> Div {
    div().size(px(6.0)).rounded_full().bg(rgb(0xe9c16c))
}

fn param_is_default(cur: &ParamValue, def: &ParamValue) -> bool {
    match (cur, def) {
        (ParamValue::Float(a), ParamValue::Float(b)) => (a - b).abs() < 1e-4,
        (ParamValue::Bool(a), ParamValue::Bool(b)) => a == b,
        (ParamValue::Choice(a), ParamValue::Choice(b)) => a == b,
        (ParamValue::Path(a), ParamValue::Path(b)) => a == b,
        _ => cur == def,
    }
}

pub(crate) fn section_card<T>(cx: &Context<T>, title: &str) -> Div {
    let border = cx.theme().border;
    let card_bg = cx.theme().background;
    let fg = cx.theme().foreground;
    div()
        .v_flex()
        .gap_2()
        .p_3()
        .rounded_xl()
        .bg(card_bg)
        .border_1()
        .border_color(border)
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(fg)
                .child(title.to_owned()),
        )
}

pub(crate) fn section_card_with_info<T>(
    cx: &Context<T>,
    title: &str,
    info_id: &'static str,
    info_text: &'static str,
) -> Div {
    let border = cx.theme().border;
    let card_bg = cx.theme().background;
    let fg = cx.theme().foreground;
    div()
        .v_flex()
        .gap_2()
        .p_3()
        .rounded_xl()
        .bg(card_bg)
        .border_1()
        .border_color(border)
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1()
                .text_xs()
                .font_semibold()
                .text_color(fg)
                .child(title.to_owned())
                .child(info_tip(info_id, info_text)),
        )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use lecam_core::{ContainerFormat, EffectNodeSpec, ParamValue, VideoCodecPref};

    use super::{
        codec_supported_for_container, effect_param_applicable, format_bound_compact,
        format_float_for_step, format_step_compact,
    };

    fn make_node(effect_id: &str, params: Vec<(&str, ParamValue)>) -> EffectNodeSpec {
        let mut map = BTreeMap::new();
        for (k, v) in params {
            map.insert(k.to_owned(), v);
        }
        EffectNodeSpec {
            instance_id: 1,
            effect_id: effect_id.to_owned(),
            enabled: true,
            params: map,
        }
    }

    #[test]
    fn watermark_disables_controls_until_image_selected() {
        let empty = make_node(
            "watermark",
            vec![("image_path", ParamValue::Path("".into()))],
        );
        assert!(!effect_param_applicable(&empty, "corner").0);
        assert!(!effect_param_applicable(&empty, "scale").0);
        assert!(!effect_param_applicable(&empty, "margin").0);
        assert!(!effect_param_applicable(&empty, "opacity").0);
        assert!(effect_param_applicable(&empty, "image_path").0);

        let loaded = make_node(
            "watermark",
            vec![("image_path", ParamValue::Path("/tmp/logo.png".into()))],
        );
        assert!(effect_param_applicable(&loaded, "corner").0);
        assert!(effect_param_applicable(&loaded, "scale").0);
        assert!(effect_param_applicable(&loaded, "margin").0);
        assert!(effect_param_applicable(&loaded, "opacity").0);
    }

    #[test]
    fn lut_disables_cube_path_unless_custom_preset() {
        let built_in = make_node("lut_3d", vec![("preset", ParamValue::Choice(0))]);
        assert!(!effect_param_applicable(&built_in, "cube_path").0);

        let custom = make_node("lut_3d", vec![("preset", ParamValue::Choice(2))]);
        assert!(effect_param_applicable(&custom, "cube_path").0);
    }

    #[test]
    fn geometry_ptz_disables_pan_tilt_at_1x_zoom() {
        let z1 = make_node("geometry_ptz", vec![("zoom", ParamValue::Float(1.0))]);
        assert!(!effect_param_applicable(&z1, "pan").0);
        assert!(!effect_param_applicable(&z1, "tilt").0);

        let z2 = make_node("geometry_ptz", vec![("zoom", ParamValue::Float(1.5))]);
        assert!(effect_param_applicable(&z2, "pan").0);
        assert!(effect_param_applicable(&z2, "tilt").0);
    }

    #[test]
    fn webm_disallows_h264_and_hevc() {
        assert!(codec_supported_for_container(
            ContainerFormat::Webm,
            VideoCodecPref::Auto
        ));
        assert!(codec_supported_for_container(
            ContainerFormat::Webm,
            VideoCodecPref::Vp9
        ));
        assert!(codec_supported_for_container(
            ContainerFormat::Webm,
            VideoCodecPref::Av1
        ));
        assert!(!codec_supported_for_container(
            ContainerFormat::Webm,
            VideoCodecPref::H264
        ));
        assert!(!codec_supported_for_container(
            ContainerFormat::Webm,
            VideoCodecPref::Hevc
        ));
        assert!(codec_supported_for_container(
            ContainerFormat::Mkv,
            VideoCodecPref::H264
        ));
    }

    #[test]
    fn formats_calibrated_slider_labels_cleanly() {
        assert_eq!(format_float_for_step(1.25, 0.05), "1.25");
        assert_eq!(format_float_for_step(2.0, 0.1), "2.0");
        assert_eq!(format_float_for_step(10.0, 1.0), "10");
        assert_eq!(format_bound_compact(-2.0, 0.05), "-2");
        assert_eq!(format_bound_compact(0.05, 0.01), "0.05");
        assert_eq!(format_step_compact(0.05), "0.05");
        assert_eq!(format_step_compact(1.0), "1");
    }
}
