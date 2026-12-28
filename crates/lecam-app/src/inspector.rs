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
use lecam_config::ConfigStore;
use lecam_core::{
    ContainerFormat, ControlGroup, ControlKind, EffectCategory, EffectNodeSpec, Fraction,
    FrameFormat, ParamKind, ParamValue, RecordingState, SnapshotFormat, VideoCodecPref,
};
use lecam_engine::Command;
use lecam_output::{
    load_v4l2loopback_via_pkexec, v4l2loopback_modprobe_command,
    v4l2loopback_persistent_config_snippet,
};

use crate::app::{InspectorTab, LeCamApp, clean_device_display_name};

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
            (InspectorTab::Format, "Format"),
            (InspectorTab::Controls, "Controls"),
            (InspectorTab::Effects, "Effects"),
            (InspectorTab::Output, "Output"),
            (InspectorTab::Info, "Info"),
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
                            cx.notify();
                        }))
                    })),
            );

        let body: AnyElement = match self.active_tab {
            InspectorTab::Format => self.render_format_tab(cx).into_any_element(),
            InspectorTab::Controls => self.render_controls_tab(window, cx).into_any_element(),
            InspectorTab::Effects => self.render_effects_tab(window, cx).into_any_element(),
            InspectorTab::Output => self.render_output_tab(cx).into_any_element(),
            InspectorTab::Info => self.render_info_tab(cx).into_any_element(),
        };

        div()
            .w(px(384.0))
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

    fn render_format_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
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
                .child("Select a camera in the left sidebar to inspect its supported resolutions and pixel formats.");
        };

        let formats = self.formats.clone();
        let cur_fourcc = active_fmt.fourcc;
        let cur_size = (active_fmt.width, active_fmt.height);
        let cur_fps = active_fmt.interval.fps_rounded();

        // 1. Pixel format selector pills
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
                    .small()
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

        // 2. Resolution selector pills for active pixel format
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
                            .small()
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

        // 3. FPS selector pills for active resolution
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
                            .small()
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

        // 4. Full capability discovery matrix
        let cap_rows: Vec<AnyElement> = formats
            .iter()
            .map(|fcap| {
                let size_lines: Vec<AnyElement> = fcap
                    .sizes
                    .iter()
                    .map(|s| {
                        let fps_txt = s
                            .intervals
                            .iter()
                            .map(|i| format!("{:.0}", i.fps()))
                            .collect::<Vec<_>>()
                            .join(", ")
                            + " fps";
                        div()
                            .h_flex()
                            .justify_between()
                            .text_xs()
                            .child(format!(
                                "{}×{}{}",
                                s.width,
                                s.height,
                                if s.stepwise { " (stepwise)" } else { "" }
                            ))
                            .child(div().text_color(muted).child(fps_txt))
                            .into_any_element()
                    })
                    .collect();

                div()
                    .v_flex()
                    .gap_1p5()
                    .p_3()
                    .rounded_xl()
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .child(
                        div()
                            .h_flex()
                            .justify_between()
                            .text_xs()
                            .font_semibold()
                            .child(fcap.fourcc.to_string())
                            .child(
                                div()
                                    .font_normal()
                                    .text_color(muted)
                                    .child(fcap.description.clone()),
                            ),
                    )
                    .children(size_lines)
                    .into_any_element()
            })
            .collect();

        let measured_text = self
            .last_measured_fps
            .map(|(fps, secs)| format!("Measured sensor rate: {fps:.2} fps over {secs:.1}s"));

        div()
            .v_flex()
            .gap_3()
            .child(
                section_card(cx, "Pixel format")
                    .child(div().h_flex().flex_wrap().gap_1p5().children(fmt_buttons)),
            )
            .child(
                section_card(cx, "Resolution")
                    .child(div().h_flex().flex_wrap().gap_1p5().children(res_buttons)),
            )
            .child(
                section_card(cx, "Frame rate")
                    .child(div().h_flex().flex_wrap().gap_1p5().children(fps_buttons))
                    .child(
                        div()
                            .pt_1()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Button::new("measure-fps-btn")
                                    .small()
                                    .outline()
                                    .icon(IconName::CircleGauge)
                                    .label("Verify sensor frame rate (3s)")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.engine.send(Command::MeasureActualFps { seconds: 3 });
                                    })),
                            ),
                    )
                    .when_some(measured_text, |el, txt| {
                        el.child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(cx.theme().success)
                                .child(txt),
                        )
                    }),
            )
            .child(
                div()
                    .pt_1()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(muted)
                            .child("Supported camera modes"),
                    )
                    .children(cap_rows),
            )
    }

    fn render_controls_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let card_bg = cx.theme().background;
        let border = cx.theme().border;

        if self.controls.is_empty() {
            return div()
                .p_3()
                .rounded_xl()
                .bg(card_bg)
                .border_1()
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .child("No adjustable controls reported by the active camera.");
        }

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

        let controls_snapshot = self.controls.clone();
        let mut group_cards: Vec<AnyElement> = Vec::new();

        for grp in groups {
            let items: Vec<_> = controls_snapshot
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
                            .child(div().text_xs().font_medium().child(ctrl.name.clone()))
                            .when(ctrl.is_software, |d| {
                                d.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(cx.theme().primary.opacity(0.14))
                                        .text_color(cx.theme().primary)
                                        .text_xs()
                                        .child("GPU"),
                                )
                            })
                            .when(!writable, |d| {
                                d.child(div().text_xs().text_color(muted).child("(auto)"))
                            }),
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
                        .label("Run action")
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
                            .child(hdr)
                            .child(widget)
                            .into_any_element(),
                    );
                } else {
                    rows.push(widget);
                }
            }

            group_cards.push(
                section_card(cx, grp.label())
                    .children(rows)
                    .into_any_element(),
            );
        }

        div()
            .v_flex()
            .gap_3()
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
                            .child(Icon::new(IconName::SlidersHorizontal).xsmall())
                            .child("Hardware & GPU fallback controls"),
                    )
                    .child(
                        Button::new("reset-all-ctrls")
                            .small()
                            .outline()
                            .icon(IconName::RotateCcw)
                            .label("Reset all")
                            .on_click(cx.listener(|this, _, _, _| {
                                this.engine.send(Command::ResetAllControls);
                            })),
                    ),
            )
            .children(group_cards)
    }

    fn render_effects_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().background;
        let danger = cx.theme().danger;

        let split_on = self.effects_chain.split_compare;
        let split_slider = self.ensure_split_slider(self.effects_chain.split_pos, window, cx);

        let compare_card = section_card(cx, "Preview orientation & comparison")
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().child("Mirror horizontally"))
                    .child(
                        Switch::new("fx-mirror-sw")
                            .checked(self.effects_chain.mirror_horizontal)
                            .accessibility_label("Mirror horizontally")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.effects_chain.mirror_horizontal = *checked;
                                this.push_effects_chain(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().child("Split before / after view"))
                    .child(
                        Switch::new("fx-split-sw")
                            .checked(split_on)
                            .accessibility_label("Split before and after view")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.effects_chain.split_compare = *checked;
                                this.push_effects_chain(cx);
                            })),
                    ),
            )
            .when(split_on, |el| {
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child(format!(
                            "Split position: {:.0}%",
                            self.effects_chain.split_pos * 100.0
                        )))
                        .child(Slider::new(&split_slider)),
                )
            });

        // Active chain nodes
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

            let node_header = div()
                .h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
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
                        .child(div().text_xs().font_semibold().child(title)),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_0p5()
                        .child(
                            Button::new(("fx-up", inst_id as usize))
                                .xsmall()
                                .ghost()
                                .disabled(idx == 0)
                                .icon(IconName::ArrowUp)
                                .tooltip("Move earlier in pipeline")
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
                                .tooltip("Move later in pipeline")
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
                                    this.effects_chain
                                        .nodes
                                        .retain(|n| n.instance_id != inst_id);
                                    this.push_effects_chain(cx);
                                })),
                        ),
                );

            let mut param_rows: Vec<AnyElement> = Vec::new();
            if let Some(meta) = &meta_opt {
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
                for p in &meta.params {
                    let key = p.key.clone();
                    let cur_val = node
                        .params
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| p.kind.default_value());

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
                                    .child(
                                        div()
                                            .h_flex()
                                            .justify_between()
                                            .text_xs()
                                            .child(p.label.clone())
                                            .child(
                                                div().text_color(muted).child(format!("{fv:.2}")),
                                            ),
                                    )
                                    .child(Slider::new(&sl).disabled(!node.enabled))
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
                                    .child(div().text_xs().child(p.label.clone()))
                                    .child(
                                        Switch::new((
                                            "fx-bool",
                                            (inst_id as usize).wrapping_mul(17) + key.len(),
                                        ))
                                        .checked(bv)
                                        .disabled(!node.enabled)
                                        .accessibility_label(p.label.clone())
                                        .on_click(
                                            cx.listener(move |this, checked: &bool, _, cx| {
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
                                            }),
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
                                        (inst_id as usize).wrapping_mul(97) + oi,
                                    ))
                                    .xsmall()
                                    .disabled(!node.enabled)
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
                                    .child(div().text_xs().child(p.label.clone()))
                                    .child(div().h_flex().flex_wrap().gap_1().children(btns))
                                    .into_any_element(),
                            );
                        }
                        ParamKind::Path { .. } => {
                            let key_cb = key.clone();
                            let lut_input = self.lut_path_input.clone();
                            param_rows.push(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(div().text_xs().child(p.label.clone()))
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .child(Input::new(&lut_input).small()),
                                            )
                                            .child(
                                                Button::new(("apply-lut-path", inst_id as usize))
                                                    .small()
                                                    .outline()
                                                    .label("Load .cube")
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            let p_str = this
                                                                .lut_path_input
                                                                .read(cx)
                                                                .value()
                                                                .to_string();
                                                            if let Some(n) = this
                                                                .effects_chain
                                                                .nodes
                                                                .iter_mut()
                                                                .find(|n| n.instance_id == inst_id)
                                                            {
                                                                n.params.insert(
                                                                    key_cb.clone(),
                                                                    ParamValue::Path(p_str),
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
                    }
                }
            }

            node_cards.push(
                div()
                    .v_flex()
                    .gap_2p5()
                    .p_3()
                    .rounded_xl()
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .child(node_header)
                    .children(param_rows)
                    .into_any_element(),
            );
        }

        // Add-effect picker grouped by category
        let categories = [
            EffectCategory::Color,
            EffectCategory::Detail,
            EffectCategory::Geometry,
            EffectCategory::Fun,
            EffectCategory::Custom,
        ];
        let mut catalog_groups: Vec<AnyElement> = Vec::new();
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

        let shaders_dir = lecam_gpu::default_shaders_dir();

        div()
            .v_flex()
            .gap_3()
            .child(compare_card)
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
                            .when(chain_len > 0, |d| {
                                d.child(
                                    Button::new("clear-fx-chain")
                                        .xsmall()
                                        .ghost()
                                        .icon(IconName::Trash)
                                        .label("Clear all")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.effects_chain.nodes.clear();
                                            this.push_effects_chain(cx);
                                        })),
                                )
                            }),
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
                                .child("No effects applied. Choose an effect below to add it to the GPU shader chain."),
                        )
                    })
                    .children(node_cards),
            )
            .child(
                section_card(cx, "Add GPU shader effect")
                    .children(catalog_groups)
                    .child(
                        div()
                            .pt_1p5()
                            .v_flex()
                            .gap_1p5()
                            .child(
                                Button::new("reload-user-wgsl")
                                    .small()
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
                                    .child(format!("Custom shader folder: {}", shaders_dir.display())),
                            ),
                    ),
            )
    }

    fn render_output_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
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
        let vcam_paused = self.vcam_spec.paused;
        let loopbacks = self.vcam_state.available_loopbacks.clone();
        let lb_mod_installed = self.vcam_state.loopback_module_installed;
        let kernel_rel = self.vcam_state.kernel_release.clone();
        let install_cmd = self.vcam_state.loopback_install_hint.clone();

        let res_presets: &[(Option<(u32, u32)>, &str)] = &[
            (None, "Match camera"),
            (Some((1280, 720)), "720p"),
            (Some((1920, 1080)), "1080p"),
            (Some((640, 480)), "480p"),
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
            // PipeWire camera (Recommended for OBS Studio & browsers)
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
                                    .child("Recommended for OBS Studio, Firefox, and Chromium"),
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
                    .p_2p5()
                    .rounded_lg()
                    .bg(primary.opacity(0.09))
                    .border_1()
                    .border_color(primary.opacity(0.24))
                    .text_xs()
                    .text_color(cx.theme().foreground)
                    .child("OBS Studio: Add \"Video Capture Device (PipeWire)\" and pick \"LeCam Virtual Camera\". For Google Meet in Firefox/Zen, enable media.webrtc.camera.allow-pipewire in about:config (or install v4l2loopback below)."),
            )
            // V4L2 loopback device (for legacy V4L2-only apps)
            .child(
                div()
                    .pt_1()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .child(div().text_xs().font_medium().child("V4L2 loopback device"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Optional kernel node for legacy V4L2-only apps"),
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
                        .p_2p5()
                        .rounded_lg()
                        .bg(well_bg)
                        .border_1()
                        .border_color(border)
                        .v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .child(format!("Kernel module v4l2loopback not installed ({krel})")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("Install DKMS package to enable V4L2 nodes: {install_cmd}")),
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
                                            this.toast_message = Some((
                                                format!("Copied: {cmd_for_copy}"),
                                                false,
                                            ));
                                            cx.notify();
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
                                .label("Load v4l2loopback (pkexec)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    match load_v4l2loopback_via_pkexec(10, "LeCam Virtual Camera") {
                                        Ok(()) => {
                                            this.toast_message = Some((
                                                "Loaded v4l2loopback (/dev/video10)".to_owned(),
                                                false,
                                            ));
                                            this.engine.send(Command::RefreshLoopbackDevices);
                                        }
                                        Err(err) => {
                                            this.toast_message = Some((err.to_string(), true));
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
                                .label("Copy modprobe")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let cmd =
                                        v4l2loopback_modprobe_command(10, "LeCam Virtual Camera");
                                    cx.write_to_clipboard(ClipboardItem::new_string(cmd));
                                    this.toast_message = Some((
                                        "Copied modprobe command to clipboard".to_owned(),
                                        false,
                                    ));
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("copy-modprobe-conf")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Copy)
                                .label("Copy boot config")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let conf = v4l2loopback_persistent_config_snippet(
                                        10,
                                        "LeCam Virtual Camera",
                                    );
                                    cx.write_to_clipboard(ClipboardItem::new_string(conf));
                                    this.toast_message = Some((
                                        "Copied /etc/modprobe.d config snippet".to_owned(),
                                        false,
                                    ));
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                div()
                    .pt_1()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().child("Pause feed (send privacy slate)"))
                    .child(
                        Switch::new("vcam-pause-sw")
                            .checked(vcam_paused)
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
                    .child(div().text_xs().text_color(muted).child("Output resolution"))
                    .child(div().h_flex().flex_wrap().gap_1().children(vcam_res_pills)),
            )
            .when_some(self.vcam_state.last_error.clone(), |el, err| {
                el.child(div().text_xs().text_color(warning).child(err))
            });

        // 2. Video Recording + Microphone Level Meter card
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
            (3000u32, "3 Mbps"),
            (6000, "6 Mbps"),
            (12000, "12 Mbps"),
            (20000, "20 Mbps"),
        ];

        let db = self.stats.audio_level_db.clamp(-60.0, 0.0);
        let meter_pct = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let meter_color = if db > -6.0 {
            danger
        } else if db > -18.0 {
            warning
        } else {
            success
        };

        let audio_sources = self.audio_sources.clone();
        let default_mic_label = audio_sources
            .iter()
            .find(|a| a.is_default)
            .map(|a| format!("Default ({})", a.name))
            .unwrap_or_else(|| "System default mic".to_owned());

        let rec_card = section_card(cx, "Video recording & microphone")
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("Container format"))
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
                                cx.notify();
                            }))
                        }),
                    )),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("Video codec"))
                    .child(div().h_flex().flex_wrap().gap_1().children(
                        codecs.into_iter().enumerate().map(|(i, c)| {
                            let sel = self.record_spec.codec == c;
                            let short = match c {
                                VideoCodecPref::Auto => "Auto (HW)",
                                VideoCodecPref::H264 => "H.264",
                                VideoCodecPref::Hevc => "HEVC",
                                VideoCodecPref::Av1 => "AV1",
                                VideoCodecPref::Vp9 => "VP9",
                            };
                            let b = Button::new(("rec-codec", i))
                                .xsmall()
                                .disabled(is_rec)
                                .selected(sel)
                                .label(short);
                            let b = if sel { b.primary() } else { b.outline() };
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.record_spec.codec = c;
                                cx.notify();
                            }))
                        }),
                    )),
            )
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("Target bitrate"))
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
                                cx.notify();
                            }))
                        }),
                    )),
            )
            .child(
                div()
                    .pt_0p5()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().child("Record microphone audio"))
                    .child(
                        Switch::new("rec-mic-sw")
                            .checked(self.record_spec.include_audio)
                            .disabled(is_rec)
                            .accessibility_label("Record microphone audio")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.record_spec.include_audio = *checked;
                                cx.notify();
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
                            this.engine
                                .send(Command::SetAudioMonitorDevice(id_opt.clone()));
                            cx.notify();
                        }))
                        .into_any_element()
                    })
                    .collect();
                el.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child("Input source"))
                        .child(div().h_flex().flex_wrap().gap_1().children(pills)),
                )
            })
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
                            .child("Input level")
                            .child(format!("{db:.1} dB")),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(7.0))
                            .rounded_full()
                            .bg(well_bg)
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
            )
            .child(div().text_xs().text_color(muted).child(format!(
                "Videos folder: {}",
                self.record_spec
                    .output_dir
                    .clone()
                    .unwrap_or_else(ConfigStore::default_videos_dir)
                    .display()
            )));

        // 3. Snapshots card
        let snap_formats = [
            SnapshotFormat::Png,
            SnapshotFormat::Jpeg,
            SnapshotFormat::Webp,
        ];
        let timers = [(0u32, "Instant"), (3, "3s"), (5, "5s"), (10, "10s")];
        let bursts = [(1u32, "Single"), (3, "3 photos"), (5, "5 photos")];

        let snap_card =
            section_card(cx, "Snapshots")
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child("Image format"))
                        .child(div().h_flex().gap_1().children(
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
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_xs().child("Include active shader effects"))
                        .child(
                            Switch::new("snap-fx-sw")
                                .checked(self.snapshot_spec.apply_effects)
                                .accessibility_label("Include active shader effects")
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.snapshot_spec.apply_effects = *checked;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_xs().child("Copy image to clipboard"))
                        .child(
                            Switch::new("snap-cb-sw")
                                .checked(self.snapshot_spec.copy_to_clipboard)
                                .accessibility_label("Copy snapshot to clipboard")
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.snapshot_spec.copy_to_clipboard = *checked;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child("Self-timer"))
                        .child(div().h_flex().gap_1().children(timers.into_iter().map(
                            |(s, lbl)| {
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
                            },
                        ))),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(div().text_xs().text_color(muted).child("Burst mode"))
                        .child(div().h_flex().gap_1().children(bursts.into_iter().map(
                            |(n, lbl)| {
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
                            },
                        ))),
                )
                .child(div().text_xs().text_color(muted).child(format!(
                    "Pictures folder: {}",
                    ConfigStore::default_pictures_dir().display()
                )));

        div()
            .v_flex()
            .gap_3()
            .child(vcam_card)
            .child(rec_card)
            .child(snap_card)
    }

    fn render_info_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let card_bg = cx.theme().background;
        let border = cx.theme().border;

        let Some(dev) = self.active_device.clone() else {
            return div()
                .p_3()
                .rounded_xl()
                .bg(card_bg)
                .border_1()
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .child("No active camera selected.");
        };

        let usb_id = match (dev.usb_vendor_id, dev.usb_product_id) {
            (Some(v), Some(p)) => format!("{v:04x}:{p:04x}"),
            _ => "N/A".to_owned(),
        };
        let colorimetry = self.active_format.map_or_else(
            || "Default".to_owned(),
            |f| {
                let space = if f.colorspace.effective_is_bt709(f.height) {
                    "BT.709"
                } else {
                    "BT.601"
                };
                let range = if f.colorspace.effective_is_full_range(f.fourcc) {
                    "Full (0–255)"
                } else {
                    "Limited (16–235)"
                };
                format!("{space} · {range}")
            },
        );

        let kv = [
            ("Camera name", clean_device_display_name(&dev.name)),
            ("V4L2 card string", dev.name.clone()),
            ("Device node", dev.path.clone()),
            ("Persistent ID", dev.id.to_string()),
            ("Capture backend", dev.backend.to_string()),
            (
                "Kernel driver",
                format!("{} (v{})", dev.driver, dev.driver_version),
            ),
            ("Bus address", dev.bus_info.clone()),
            ("USB vendor:product", usb_id),
            (
                "Serial number",
                dev.serial.clone().unwrap_or_else(|| "None".to_owned()),
            ),
            (
                "Media controller",
                dev.media_node.clone().unwrap_or_else(|| "None".to_owned()),
            ),
            ("Colorimetry", colorimetry),
            ("V4L2 capabilities", dev.capabilities.join(", ")),
            (
                "GPU preview path",
                self.preview_sink.borrow().mode_label().to_owned(),
            ),
        ];

        let last_idx = kv.len().saturating_sub(1);
        let rows: Vec<AnyElement> = kv
            .into_iter()
            .enumerate()
            .map(|(idx, (k, v))| {
                div()
                    .v_flex()
                    .gap_0p5()
                    .py_1p5()
                    .when(idx < last_idx, |d| {
                        d.border_b_1().border_color(border.opacity(0.55))
                    })
                    .child(div().text_xs().text_color(muted).child(k))
                    .child(div().text_xs().font_medium().child(v))
                    .into_any_element()
            })
            .collect();

        div()
            .v_flex()
            .gap_3()
            .child(section_card(cx, "Hardware & driver details").children(rows))
            .child(
                Button::new("export-device-json")
                    .small()
                    .outline()
                    .icon(IconName::Copy)
                    .label("Copy camera diagnostic report (JSON)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let report = serde_json::json!({
                            "device": this.active_device,
                            "active_format": this.active_format,
                            "formats": this.formats,
                            "controls": this.controls,
                        });
                        if let Ok(json) = serde_json::to_string_pretty(&report) {
                            cx.write_to_clipboard(ClipboardItem::new_string(json));
                            this.toast_message =
                                Some(("Copied camera JSON report to clipboard".to_owned(), false));
                            cx.notify();
                        }
                    })),
            )
    }
}

pub(crate) fn section_card<T>(cx: &Context<T>, title: &str) -> Div {
    let border = cx.theme().border;
    let card_bg = cx.theme().background;
    let fg = cx.theme().foreground;
    div()
        .v_flex()
        .gap_2p5()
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
