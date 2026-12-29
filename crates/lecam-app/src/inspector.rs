use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        scroll::ScrollableElement as _,
        slider::Slider,
        switch::Switch,
    },
    prelude::FluentBuilder as _,
    *,
};
use lecam_config::{CompositionGuide, ConfigStore};
use lecam_core::{
    ContainerFormat, ControlGroup, ControlKind, EffectCategory, EffectNodeSpec, Fraction,
    FrameFormat, ParamKind, ParamValue, RecordingState, SnapshotFormat, VideoCodecPref,
};
use lecam_engine::Command;
use lecam_output::{
    load_v4l2loopback_via_pkexec, rnnoise_available, v4l2loopback_modprobe_command,
    v4l2loopback_persistent_config_snippet,
};

use crate::{
    app::{InspectorTab, LeCamApp, clean_device_display_name},
    diagnostics::build_diagnostic_report,
    gallery::reveal_in_file_manager,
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
        let tab_bar = div()
            .px_3()
            .py_2p5()
            .border_b_1()
            .border_color(border)
            .child(
                div()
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

        div()
            .w(px(344.0))
            .h_full()
            .flex_shrink_0()
            .v_flex()
            .bg(bg)
            .text_color(fg)
            .border_l_1()
            .border_color(border)
            .child(tab_bar)
            .child(
                div()
                    .id("inspector-scroll")
                    .flex_1()
                    .p_3()
                    .v_flex()
                    .gap_3()
                    .overflow_y_scrollbar()
                    .child(body),
            )
    }

    /// Clean, unified **Camera** tab:
    /// - Quick Resolution & Frame Rate pickers
    /// - Genuine **Hardware V4L2 Controls** only (no duplicate SW controls that belong in Effects)
    /// - Collapsible "Formats & hardware details" drawer so raw capability tables stay out of the way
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
                .text_xs()
                .text_color(muted)
                .child("No active camera. Select or reconnect a camera in the top bar.");
        };

        let formats = self.formats.clone();
        let cur_fourcc = active_fmt.fourcc;
        let cur_size = (active_fmt.width, active_fmt.height);
        let cur_fps = active_fmt.interval.fps_rounded();
        let active_fcap = formats.iter().find(|f| f.fourcc == cur_fourcc);

        // Quick Resolution pills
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

        // Quick FPS pills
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

        let mode_card = section_card(cx, "Capture mode")
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("Resolution"))
                    .child(div().h_flex().flex_wrap().gap_1().children(res_buttons)),
            )
            .when(!fps_buttons.is_empty(), |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child("Frame rate"))
                        .child(div().h_flex().flex_wrap().gap_1().children(fps_buttons)),
                )
            })
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Framing guide (preview only)"),
                    )
                    .child(div().h_flex().flex_wrap().gap_1().children(guide_buttons)),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Exposure assist (preview only)"),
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

        // Hardware V4L2 controls only — software zoom/color fallbacks live in Effects to avoid duplicates
        let hw_controls: Vec<_> = self
            .controls
            .iter()
            .filter(|c| !c.is_software)
            .cloned()
            .collect();

        let groups = [
            ControlGroup::Exposure,
            ControlGroup::Focus,
            ControlGroup::Gain,
            ControlGroup::WhiteBalance,
            ControlGroup::Zoom,
            ControlGroup::PanTilt,
            ControlGroup::Image,
            ControlGroup::Power,
            ControlGroup::Other,
        ];

        let mut group_cards: Vec<AnyElement> = Vec::new();
        for grp in groups {
            let items: Vec<_> = hw_controls
                .iter()
                .filter(|c| c.group == grp)
                .cloned()
                .collect();
            if items.is_empty() {
                continue;
            }

            let mut rows: Vec<AnyElement> = Vec::new();
            for ctrl in items {
                let id = ctrl.id;
                let writable = ctrl.flags.is_writable();
                let is_default = ctrl.value == ctrl.default;

                let header = div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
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
                            .when(!writable, |d| d.child(disabled_reason_pill(cx, "auto"))),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .when(
                                !matches!(ctrl.kind, ControlKind::Boolean | ControlKind::Button),
                                |d| {
                                    d.child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(format!("{}", ctrl.value)),
                                    )
                                },
                            )
                            .when(!matches!(ctrl.kind, ControlKind::Button), |d| {
                                d.child(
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
                            }),
                    );

                let mut header_opt = Some(header);
                let widget: AnyElement = match &ctrl.kind {
                    ControlKind::Integer { min, max, step } => {
                        let slider_entity = self
                            .ensure_control_slider(id, *min, *max, *step, ctrl.value, window, cx);
                        Slider::new(&slider_entity)
                            .disabled(!writable)
                            .into_any_element()
                    }
                    ControlKind::Boolean => {
                        let checked = ctrl.value != 0;
                        let hdr = header_opt.take().expect("header present");
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .py_0p5()
                            .child(hdr.flex_1())
                            .child(
                                Switch::new(("ctrl-sw", id as usize))
                                    .checked(checked)
                                    .disabled(!writable)
                                    .accessibility_label(ctrl.name.clone())
                                    .on_click(cx.listener(move |this, checked: &bool, _, _| {
                                        this.engine.send(Command::SetControl {
                                            id,
                                            value: i64::from(*checked),
                                        });
                                    })),
                            )
                            .into_any_element()
                    }
                    ControlKind::Menu(menu_items) => {
                        let cur = ctrl.value;
                        div()
                            .h_flex()
                            .flex_wrap()
                            .gap_1()
                            .children(menu_items.iter().map(|mi| {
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
                                    this.engine.send(Command::SetControl { id, value: idx_val });
                                }))
                            }))
                            .into_any_element()
                    }
                    ControlKind::IntegerMenu(int_items) => {
                        let cur = ctrl.value;
                        div()
                            .h_flex()
                            .flex_wrap()
                            .gap_1()
                            .children(int_items.iter().map(|(mi_idx, mi_val)| {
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
                                    this.engine.send(Command::SetControl { id, value: idx_val });
                                }))
                            }))
                            .into_any_element()
                    }
                    ControlKind::Button => Button::new(("ctrl-btn", id as usize))
                        .xsmall()
                        .outline()
                        .disabled(!writable)
                        .label("Trigger")
                        .on_click(cx.listener(move |this, _, _, _| {
                            this.engine.send(Command::SetControl { id, value: 1 });
                        }))
                        .into_any_element(),
                    ControlKind::Bitmask { .. } => div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("0x{:08x}", ctrl.value))
                        .into_any_element(),
                };

                if let Some(hdr) = header_opt {
                    rows.push(
                        div()
                            .v_flex()
                            .gap_1()
                            .py_1()
                            .when(!writable, |d| d.opacity(0.45))
                            .child(hdr)
                            .child(widget)
                            .into_any_element(),
                    );
                } else {
                    rows.push(
                        div()
                            .when(!writable, |d| d.opacity(0.45))
                            .child(widget)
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

        // Collapsible advanced formats & hardware details drawer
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

            let measured_text = self
                .last_measured_fps
                .map(|(fps, secs)| format!("Measured sensor rate: {fps:.2} fps over {secs:.1}s"));

            let meta_rows: Vec<AnyElement> = if let Some(dev) = self.active_device.clone() {
                let usb_id = match (dev.usb_vendor_id, dev.usb_product_id) {
                    (Some(v), Some(p)) => format!("{v:04x}:{p:04x}"),
                    _ => "N/A".to_owned(),
                };
                let transport = match dev.backend {
                    lecam_core::BackendKind::PipeWire => "PipeWire (multi-app shared)",
                    lecam_core::BackendKind::V4l2 => "Direct V4L2",
                    lecam_core::BackendKind::Network => "Network stream (GStreamer)",
                    lecam_core::BackendKind::PhoneLink => "Phone Camera (QR Link)",
                    lecam_core::BackendKind::VirtualSource => "Virtual input source",
                    lecam_core::BackendKind::Synthetic => "Synthetic test pattern",
                };
                let kv = [
                    ("Device", clean_device_display_name(&dev.name)),
                    ("Transport", transport.to_owned()),
                    ("Node", dev.path),
                    ("Driver", format!("{} ({})", dev.driver, dev.driver_version)),
                    ("USB ID", usb_id),
                    (
                        "Preview",
                        self.preview_sink.borrow().mode_label().to_owned(),
                    ),
                ];
                kv.into_iter()
                    .map(|(k, v)| {
                        div()
                            .h_flex()
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .child(div().text_color(muted).child(k))
                            .child(div().font_medium().child(v))
                            .into_any_element()
                    })
                    .collect()
            } else {
                Vec::new()
            };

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
                            .child(div().text_xs().text_color(muted).child("Pixel format"))
                            .child(div().h_flex().flex_wrap().gap_1().children(fmt_buttons)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .gap_1p5()
                            .child(
                                Button::new("measure-fps-btn")
                                    .xsmall()
                                    .outline()
                                    .icon(IconName::CircleGauge)
                                    .label("Verify FPS (3s)")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.engine.send(Command::MeasureActualFps { seconds: 3 });
                                    })),
                            )
                            .child(
                                Button::new("export-device-json")
                                    .xsmall()
                                    .outline()
                                    .icon(IconName::Copy)
                                    .label("Copy JSON report")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let report = serde_json::json!({
                                            "device": this.active_device,
                                            "active_format": this.active_format,
                                            "formats": this.formats,
                                            "controls": this.controls,
                                        });
                                        if let Ok(json) = serde_json::to_string_pretty(&report) {
                                            cx.write_to_clipboard(ClipboardItem::new_string(json));
                                            this.show_toast(
                                                "Copied camera JSON report to clipboard".to_owned(),
                                                false,
                                                cx,
                                            );
                                        }
                                    })),
                            )
                            .child(
                                Button::new("copy-diagnostic-bundle")
                                    .xsmall()
                                    .outline()
                                    .icon(IconName::Info)
                                    .label("Copy diagnostics")
                                    .tooltip("Copy system, encoder, and recent log report")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let mode =
                                            this.preview_sink.borrow().mode_label().to_owned();
                                        let report = build_diagnostic_report(
                                            &this.log_path,
                                            &mode,
                                            this.active_device.as_ref(),
                                            this.active_format,
                                            &this.vcam_state,
                                        );
                                        cx.write_to_clipboard(ClipboardItem::new_string(report));
                                        this.show_toast(
                                            "Copied diagnostic report to clipboard".to_owned(),
                                            false,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("open-log-folder")
                                    .xsmall()
                                    .outline()
                                    .icon(IconName::FolderOpen)
                                    .label("Log file")
                                    .tooltip("Show rolling lecam.log in file manager")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Err(err) = reveal_in_file_manager(&this.log_path) {
                                            this.show_toast(
                                                format!("Could not open log folder: {err}"),
                                                true,
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    )
                    .when_some(measured_text, |el, txt| {
                        el.child(div().text_xs().text_color(cx.theme().success).child(txt))
                    })
                    .children(meta_rows)
                    .into_any_element(),
            )
        } else {
            None
        };

        let details_card = div()
            .v_flex()
            .p_3()
            .rounded_xl()
            .bg(card_bg)
            .border_1()
            .border_color(border)
            .child(
                Button::new("toggle-cam-details")
                    .small()
                    .w_full()
                    .ghost()
                    .icon(if details_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label("Formats & hardware details")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_camera_details = !this.show_camera_details;
                        cx.notify();
                    })),
            )
            .when_some(details_body, |el, b| el.child(b));

        let any_hw_modified = hw_controls
            .iter()
            .any(|c| c.flags.is_writable() && c.value != c.default);

        div()
            .v_flex()
            .gap_3()
            .child(mode_card)
            .when(!group_cards.is_empty(), |el| {
                el.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(muted)
                                .child("Hardware controls"),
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
            .child(details_card)
    }

    /// Streamlined **Effects** tab:
    /// - No duplicate Mirror/Split toggles (use preview dock + direct line drag on video)
    /// - Active shader stack on top, collapsible effect catalog below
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
                        .gap_1p5()
                        .flex_1()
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
                        .when(!node.enabled, |d| d.child(disabled_reason_pill(cx, "off")))
                        .when(any_param_modified && node.enabled, |d| {
                            d.child(modified_dot())
                        }),
                )
                .child(
                    div()
                        .h_flex()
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
                                .tooltip("Move up")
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
                                .tooltip("Move down")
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
                    let key_reset = key.clone();
                    let def_reset = default_val.clone();

                    let reset_btn =
                        Button::new(("fx-p-reset", (inst_id as usize).wrapping_mul(53) + p_idx))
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
                            let fv = cur_val.as_f32().unwrap_or(*default);
                            let sl = self.ensure_effect_param_slider(
                                inst_id, &key, *min, *max, *step, fv, window, cx,
                            );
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
                                            .text_xs()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1p5()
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
                                                    .when_some(inactive_hint, |d, hint| {
                                                        d.child(disabled_reason_pill(cx, hint))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(
                                                        div()
                                                            .text_color(muted)
                                                            .child(format!("{fv:.2}")),
                                                    )
                                                    .child(reset_btn),
                                            ),
                                    )
                                    .child(Slider::new(&sl).disabled(!param_enabled))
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
                                            .gap_1p5()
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
                                                    .gap_1p5()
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
                            } else if node.effect_id == "frame_overlay" {
                                "Select PNG, WebP, or JPEG image"
                            } else {
                                "Select PNG, WebP, or JPEG logo"
                            };
                            let prompt_title = if is_cube {
                                "Select 3D LUT (.cube) File".to_owned()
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
                                                    .gap_1p5()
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
                                                    if !p_str.is_empty()
                                                        && !std::path::Path::new(&p_str).is_file()
                                                    {
                                                        this.show_toast(
                                                            format!("File not found: {p_str}"),
                                                            true,
                                                            cx,
                                                        );
                                                        return;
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

            node_cards.push(
                div()
                    .v_flex()
                    .gap_2()
                    .p_2p5()
                    .rounded_xl()
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .child(node_header)
                    .when(!param_rows.is_empty(), |el| {
                        el.child(
                            div()
                                .pt_1p5()
                                .border_t_1()
                                .border_color(border.opacity(0.55))
                                .v_flex()
                                .gap_2()
                                .when(!node.enabled, |d| d.opacity(0.42))
                                .children(param_rows),
                        )
                    })
                    .into_any_element(),
            );
        }

        // Collapsible effect library
        let lib_open = self.show_effect_library || chain_len == 0;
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
                    .filter(|m| m.category == cat)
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
                        Button::new(("add-fx", (cat as usize) * 50 + i))
                            .xsmall()
                            .outline()
                            .icon(icon)
                            .label(meta.name.clone())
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

        let shaders_dir = lecam_gpu::default_shaders_dir();

        div()
            .v_flex()
            .gap_3()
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
                                    .gap_1p5()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted)
                                    .child(Icon::new(IconName::Sparkles).xsmall())
                                    .child(format!("Active effects ({chain_len})")),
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
                                .child("No effects applied. Add color grade, digital zoom/PTZ, blur, or LUTs below — then toggle A/B compare on the video bar and drag the line to compare."),
                        )
                    })
                    .children(node_cards),
            )
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .p_3()
                    .rounded_xl()
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .child(
                        Button::new("toggle-fx-lib")
                            .small()
                            .w_full()
                            .ghost()
                            .icon(if lib_open {
                                IconName::ChevronDown
                            } else {
                                IconName::Plus
                            })
                            .label(if lib_open {
                                "Effect library"
                            } else {
                                "Add effect"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_effect_library = !this.show_effect_library;
                                cx.notify();
                            })),
                    )
                    .when(lib_open, |el| {
                        el.children(catalog_groups).child(
                            div()
                                .pt_1p5()
                                .v_flex()
                                .gap_1()
                                .border_t_1()
                                .border_color(border.opacity(0.6))
                                .child(
                                    Button::new("reload-user-wgsl")
                                        .xsmall()
                                        .outline()
                                        .icon(IconName::RefreshCw)
                                        .label("Reload custom WGSL shaders")
                                        .on_click(cx.listener(|this, _, _, _| {
                                            this.engine.send(Command::ReloadShaders);
                                        })),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(format!("Folder: {}", shaders_dir.display())),
                                ),
                        )
                    }),
            )
    }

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
        let pw_on = self.vcam_spec.enable_pipewire;
        let pw_live = self.vcam_state.pipewire_active;
        let lb_on = self.vcam_spec.enable_v4l2loopback;
        let vcam_any_enabled = pw_on || lb_on;
        let vcam_paused = self.vcam_spec.paused;
        let loopbacks = self.vcam_state.available_loopbacks.clone();
        let lb_mod_installed = self.vcam_state.loopback_module_installed;
        let kernel_rel = self.vcam_state.kernel_release.clone();
        let install_cmd = self.vcam_state.loopback_install_hint.clone();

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

        let vcam_card = section_card(cx, "Virtual camera")
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(div().text_xs().font_medium().child("PipeWire camera"))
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
            )
            .child(
                div()
                    .p_2()
                    .rounded_lg()
                    .bg(primary.opacity(0.12))
                    .border_1()
                    .border_color(primary.opacity(0.32))
                    .text_xs()
                    .text_color(cx.theme().foreground)
                    .child("OBS: Add \"Video Capture Device (PipeWire)\" → \"LeCam Virtual Camera\". Zen/Firefox: set media.webrtc.camera.allow-pipewire = true in about:config."),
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
                            .v_flex()
                            .gap_0p5()
                            .child(div().text_xs().font_medium().child("V4L2 loopback"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Recommended for Google Meet, Chrome, Zen & Discord"),
                            ),
                    )
                    .child(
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
            )
            .when(!loopbacks.is_empty(), |el| {
                let pills: Vec<AnyElement> = loopbacks
                    .iter()
                    .enumerate()
                    .map(|(i, path)| {
                        let sel = self.vcam_spec.loopback_device.as_deref() == Some(path.as_str())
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
            })
            .when(!lb_mod_installed && loopbacks.is_empty(), |el| {
                let cmd_for_copy = install_cmd.clone();
                let krel = if kernel_rel.is_empty() {
                    "current kernel".to_owned()
                } else {
                    kernel_rel.clone()
                };
                el.child(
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
                                .child(format!("v4l2loopback not installed ({krel})")),
                        )
                        .when(!cmd_for_copy.is_empty(), |d| {
                            d.child(
                                div().h_flex().child(
                                    Button::new("copy-dkms-install-cmd")
                                        .xsmall()
                                        .outline()
                                        .icon(IconName::Copy)
                                        .label("Copy install command")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                cmd_for_copy.clone(),
                                            ));
                                            this.show_toast(
                                                format!("Copied: {cmd_for_copy}"),
                                                false,
                                                cx,
                                            );
                                        })),
                                ),
                            )
                        }),
                )
            })
            .when(lb_mod_installed && loopbacks.is_empty(), |el| {
                el.child(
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
                                    match load_v4l2loopback_via_pkexec(10, "LeCam Virtual Camera") {
                                        Ok(()) => {
                                            this.show_toast(
                                                "Loaded v4l2loopback (/dev/video10)".to_owned(),
                                                false,
                                                cx,
                                            );
                                            this.engine.send(Command::RefreshLoopbackDevices);
                                        }
                                        Err(err) => {
                                            this.show_toast(err.to_string(), true, cx);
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
                                    let cmd =
                                        v4l2loopback_modprobe_command(10, "LeCam Virtual Camera");
                                    cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                                    this.show_toast("Copied modprobe command".to_owned(), false, cx);
                                })),
                        )
                        .child(
                            Button::new("copy-modprobe-conf")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Copy)
                                .label("Boot config")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let conf = v4l2loopback_persistent_config_snippet(
                                        10,
                                        "LeCam Virtual Camera",
                                    );
                                    cx.write_to_clipboard(ClipboardItem::new_string(conf));
                                    this.show_toast(
                                        "Copied /etc/modprobe.d snippet".to_owned(),
                                        false,
                                        cx,
                                    );
                                })),
                        ),
                )
            })
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .when(!vcam_any_enabled, |d| d.opacity(0.48))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .when(!vcam_any_enabled, |d| {
                                d.text_color(muted)
                                    .child(Icon::new(IconName::Lock).xsmall().text_color(muted))
                            })
                            .child("Pause feed (privacy slate)")
                            .when(!vcam_any_enabled, |d| {
                                d.child(disabled_reason_pill(cx, "start VCam first"))
                            }),
                    )
                    .child(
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
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(self.vcam_spec.paused_image_path.is_some(), |d| {
                                        d.child(modified_dot())
                                    })
                                    .child("Custom privacy slate image"),
                            )
                            .child(
                                Button::new("clear-slate-img")
                                    .xsmall()
                                    .ghost()
                                    .disabled(self.vcam_spec.paused_image_path.is_none())
                                    .icon(IconName::RotateCcw)
                                    .tooltip("Revert to default slate graphic")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.vcam_spec.paused_image_path = None;
                                        this.paused_slate_input.update(cx, |st, cx| {
                                            st.set_value(String::new(), window, cx);
                                        });
                                        this.engine
                                            .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                                        cx.notify();
                                    })),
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
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.browse_privacy_slate_image(window, cx);
                                    })),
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
                                            let path = std::path::PathBuf::from(&raw);
                                            if !path.is_file() {
                                                this.show_toast(
                                                    format!("Slate image not found: {raw}"),
                                                    true,
                                                    cx,
                                                );
                                                return;
                                            }
                                            this.vcam_spec.paused_image_path = Some(path);
                                        }
                                        this.engine
                                            .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                                        this.show_toast(
                                            "Updated privacy slate image".to_owned(),
                                            false,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .v_flex()
                            .child(div().text_xs().child("Keep live on window close"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Minimize instead of quitting while active"),
                            ),
                    )
                    .child(
                        Switch::new("vcam-keep-live-sw")
                            .checked(self.keep_running_when_vcam_active)
                            .accessibility_label("Keep virtual camera live when closing window")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.keep_running_when_vcam_active = *checked;
                                this.persist_ui_prefs();
                                cx.notify();
                            })),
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
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(cur_out_res.is_some(), |d| d.child(modified_dot()))
                                    .child("Output size"),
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
                                        this.engine
                                            .send(Command::SetVirtualCam(this.vcam_spec.clone()));
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().h_flex().flex_wrap().gap_1().children(vcam_res_pills)),
            )
            .when_some(self.vcam_state.last_error.clone(), |el, err| {
                el.child(div().text_xs().text_color(warning).child(err))
            });

        // 2. Video Recording + Microphone Noise Filter card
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

        let cont_modified = self.record_spec.container != ContainerFormat::Mkv;
        let br_modified = self.record_spec.bitrate_kbps != 6000;
        let codec_modified = self.record_spec.codec != VideoCodecPref::Auto;
        let thresh_modified = threshold_db != -38;
        let strength_modified = self.record_spec.noise_reduction_ratio != 6;
        let hp_modified = self.record_spec.noise_highpass_hz < 20;
        let has_rnnoise = rnnoise_available();

        let rec_card = section_card(cx, "Recording & microphone")
            // Container (independent setting + reset)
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
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(cont_modified, |d| d.child(modified_dot()))
                                    .child("Container"),
                            )
                            .child(
                                Button::new("reset-rec-cont")
                                    .xsmall()
                                    .ghost()
                                    .disabled(is_rec || !cont_modified)
                                    .icon(IconName::RotateCcw)
                                    .tooltip("Reset container to MKV")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.record_spec.container = ContainerFormat::Mkv;
                                        this.push_record_spec(cx);
                                    })),
                            ),
                    )
                    .child(div().h_flex().flex_wrap().gap_1().children(
                        containers.into_iter().enumerate().map(|(i, c)| {
                            let sel = self.record_spec.container == c;
                            let b = Button::new(("rec-cont", i))
                                .xsmall()
                                .disabled(is_rec)
                                .selected(sel)
                                .label(c.extension().to_ascii_uppercase());
                            let b = if sel { b.primary() } else { b.outline() };
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.record_spec.container = c;
                                if !codec_supported_for_container(c, this.record_spec.codec) {
                                    this.record_spec.codec = VideoCodecPref::Auto;
                                }
                                this.push_record_spec(cx);
                            }))
                        }),
                    )),
            )
            // Bitrate (independent setting + reset)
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
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(br_modified, |d| d.child(modified_dot()))
                                    .child("Bitrate"),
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
            // Video codec (independent setting + reset)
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
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(muted)
                                    .when(codec_modified, |d| d.child(modified_dot()))
                                    .child("Video codec"),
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
                            let compat =
                                codec_supported_for_container(self.record_spec.container, c);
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
                            if !compat {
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
            .child(
                div()
                    .pt_1()
                    .border_t_1()
                    .border_color(border.opacity(0.6))
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().font_medium().child("Microphone audio"))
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

                        let mk_preset_btn = |id: &'static str, lbl: &'static str, sel: bool| {
                            let b = Button::new(id)
                                .xsmall()
                                .disabled(is_rec)
                                .selected(sel)
                                .label(lbl);
                            if sel { b.primary() } else { b.outline() }
                        };

                        div()
                            .v_flex()
                            .gap_1()
                            .child(div().text_xs().text_color(muted).child("Audio preset"))
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(
                                        mk_preset_btn("aud-preset-natural", "Natural", is_natural)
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
                                            is_broadcast,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.record_spec.noise_filter_enabled = true;
                                                this.record_spec.noise_highpass_hz = 85;
                                                this.record_spec.noise_threshold_db = -38;
                                                this.record_spec.noise_reduction_ratio = 6;
                                                this.record_spec.vocal_compressor_enabled = true;
                                                this.record_spec.limiter_enabled = true;
                                                this.push_record_spec(cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        mk_preset_btn("aud-preset-noisy", "Noisy room", is_noisy)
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
                                        mk_preset_btn("aud-preset-raw", "Raw", is_raw).on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.record_spec.noise_filter_enabled = false;
                                                this.record_spec.vocal_compressor_enabled = false;
                                                this.record_spec.limiter_enabled = false;
                                                this.push_record_spec(cx);
                                            }),
                                        ),
                                    ),
                            )
                    })
                    // Noise filter / denoiser section
                    .child(
                        div()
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
                                            .gap_1p5()
                                            .text_xs()
                                            .font_medium()
                                            .child(Icon::new(IconName::AudioLines).xsmall())
                                            .child("Noise suppression")
                                            .when(has_rnnoise, |d| {
                                                d.child(
                                                    div()
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded_sm()
                                                        .bg(primary.opacity(0.18))
                                                        .text_color(primary)
                                                        .text_xs()
                                                        .child("RNNoise AI"),
                                                )
                                            }),
                                    )
                                    .child(
                                        Switch::new("rec-denoise-sw")
                                            .checked(self.record_spec.noise_filter_enabled)
                                            .disabled(is_rec)
                                            .accessibility_label("Enable microphone noise filter")
                                            .on_click(cx.listener(
                                                |this, checked: &bool, _, cx| {
                                                    this.record_spec.noise_filter_enabled =
                                                        *checked;
                                                    this.push_record_spec(cx);
                                                },
                                            )),
                                    ),
                            )
                            .when(self.record_spec.noise_filter_enabled, |d| {
                                d.child(
                                    div()
                                        .v_flex()
                                        .gap_0p5()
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
                                                        .gap_1p5()
                                                        .when(thresh_modified, |el| {
                                                            el.child(modified_dot())
                                                        })
                                                        .child("Gate threshold"),
                                                )
                                                .child(
                                                    div()
                                                        .h_flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .child(format!("{threshold_db} dB"))
                                                        .child(
                                                            Button::new("reset-gate-thresh")
                                                                .xsmall()
                                                                .ghost()
                                                                .disabled(
                                                                    is_rec || !thresh_modified,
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
                                                                        this.push_record_spec(cx);
                                                                    },
                                                                )),
                                                        ),
                                                ),
                                        )
                                        .child(Slider::new(&noise_slider).disabled(is_rec)),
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
                                                .gap_1p5()
                                                .text_xs()
                                                .text_color(muted)
                                                .when(strength_modified, |el| {
                                                    el.child(modified_dot())
                                                })
                                                .child("Strength"),
                                        )
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1()
                                                .children(
                                                    gate_strengths.into_iter().enumerate().map(
                                                        |(i, (ratio, lbl))| {
                                                            let sel = self
                                                                .record_spec
                                                                .noise_reduction_ratio
                                                                == ratio;
                                                            let b = Button::new(("gate-ratio", i))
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
                                                                    this.push_record_spec(cx);
                                                                },
                                                            ))
                                                        },
                                                    ),
                                                )
                                                .child(
                                                    Button::new("reset-gate-strength")
                                                        .xsmall()
                                                        .ghost()
                                                        .disabled(is_rec || !strength_modified)
                                                        .icon(IconName::RotateCcw)
                                                        .tooltip("Reset strength to Balanced")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.record_spec
                                                                .noise_reduction_ratio = 6;
                                                            this.push_record_spec(cx);
                                                        })),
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
                                                .gap_1p5()
                                                .text_xs()
                                                .text_color(muted)
                                                .when(hp_modified, |el| el.child(modified_dot()))
                                                .child("Rumble filter (85 Hz high-pass)"),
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
                                                        .disabled(is_rec || !hp_modified)
                                                        .icon(IconName::RotateCcw)
                                                        .tooltip("Reset rumble filter to On")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.record_spec.noise_highpass_hz = 85;
                                                            this.push_record_spec(cx);
                                                        })),
                                                )
                                                .child(
                                                    Switch::new("rec-hp-sw")
                                                        .checked(
                                                            self.record_spec.noise_highpass_hz
                                                                >= 20,
                                                        )
                                                        .disabled(is_rec)
                                                        .accessibility_label(
                                                            "High-pass rumble filter",
                                                        )
                                                        .on_click(cx.listener(
                                                            |this, checked: &bool, _, cx| {
                                                                this.record_spec
                                                                    .noise_highpass_hz =
                                                                    if *checked { 85 } else { 0 };
                                                                this.push_record_spec(cx);
                                                            },
                                                        )),
                                                ),
                                        ),
                                )
                            })
                            // Vocal dynamics (soft-knee compressor + -1 dBFS brickwall limiter)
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
                                                    .gap_1p5()
                                                    .when(
                                                        self.record_spec.vocal_compressor_enabled,
                                                        |el| el.child(modified_dot()),
                                                    )
                                                    .child("Vocal compressor (3:1)"),
                                            )
                                            .child(
                                                Switch::new("rec-comp-sw")
                                                    .checked(
                                                        self.record_spec.vocal_compressor_enabled,
                                                    )
                                                    .disabled(is_rec)
                                                    .accessibility_label("Vocal compressor")
                                                    .on_click(cx.listener(
                                                        |this, checked: &bool, _, cx| {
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
                                                    .gap_1p5()
                                                    .when(self.record_spec.limiter_enabled, |el| {
                                                        el.child(modified_dot())
                                                    })
                                                    .child("Peak limiter (-1 dBFS)"),
                                            )
                                            .child(
                                                Switch::new("rec-lim-sw")
                                                    .checked(self.record_spec.limiter_enabled)
                                                    .disabled(is_rec)
                                                    .accessibility_label("Brickwall peak limiter")
                                                    .on_click(cx.listener(
                                                        |this, checked: &bool, _, cx| {
                                                            this.record_spec.limiter_enabled =
                                                                *checked;
                                                            this.push_record_spec(cx);
                                                        },
                                                    )),
                                            ),
                                    ),
                            ),
                    )
                    // Live level bar with threshold marker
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
                                                .bg(rgb(0xe9c16c)),
                                        )
                                    }),
                            ),
                    )
            })
            .child(div().text_xs().text_color(muted).child(format!(
                "Saves to: {}",
                self.record_spec
                    .output_dir
                    .clone()
                    .unwrap_or_else(ConfigStore::default_videos_dir)
                    .display()
            )));

        // 3. Snapshots card — each setting separated with independent modified marker + reset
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

        let snap_card =
            section_card(cx, "Snapshots")
                // Image format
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
                                        .gap_1p5()
                                        .text_xs()
                                        .text_color(muted)
                                        .when(snap_fmt_mod, |d| d.child(modified_dot()))
                                        .child("Image format"),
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
                                    cx.notify();
                                }))
                            }),
                        )),
                )
                // Self-timer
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
                                        .gap_1p5()
                                        .text_xs()
                                        .text_color(muted)
                                        .when(snap_timer_mod, |d| d.child(modified_dot()))
                                        .child("Self-timer"),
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
                                    cx.notify();
                                }))
                            }),
                        )),
                )
                // Burst count (extended up to 20×)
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
                                        .gap_1p5()
                                        .text_xs()
                                        .text_color(muted)
                                        .when(snap_burst_mod, |d| d.child(modified_dot()))
                                        .child("Burst count"),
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
                                    cx.notify();
                                }))
                            }),
                        )),
                )
                // Apply shader effects
                .child(
                    div()
                        .pt_0p5()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .text_xs()
                                .when(snap_fx_mod, |d| d.child(modified_dot()))
                                .child("Apply shader effects"),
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
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Switch::new("snap-fx-sw")
                                        .checked(self.snapshot_spec.apply_effects)
                                        .accessibility_label("Apply shader effects to snapshot")
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.snapshot_spec.apply_effects = *checked;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                // Copy to clipboard
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .text_xs()
                                .when(snap_cb_mod, |d| d.child(modified_dot()))
                                .child("Copy to clipboard"),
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
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Switch::new("snap-cb-sw")
                                        .checked(self.snapshot_spec.copy_to_clipboard)
                                        .accessibility_label("Copy snapshot to clipboard")
                                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                            this.snapshot_spec.copy_to_clipboard = *checked;
                                            cx.notify();
                                        })),
                                ),
                        ),
                );

        div()
            .v_flex()
            .gap_3()
            .child(vcam_card)
            .child(rec_card)
            .child(snap_card)
    }

    /// Dedicated **Presets** tab (frees 252px of permanent left-sidebar space!).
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
                        .border_color(if is_sel {
                            Hsla::from(rgb(0xe9c16c))
                        } else {
                            border
                        })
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

        div()
            .v_flex()
            .gap_3()
            .child(
                section_card(cx, "Camera presets")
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
                                    .tooltip(
                                        "Re-render preset thumbnails from current camera frame",
                                    )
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
                                        let raw =
                                            this.preset_name_input.read(cx).value().to_string();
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
                section_card(cx, "Scene profiles")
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use lecam_core::{ContainerFormat, EffectNodeSpec, ParamValue, VideoCodecPref};

    use super::{codec_supported_for_container, effect_param_applicable};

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
}
