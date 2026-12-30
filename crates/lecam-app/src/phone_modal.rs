//! Phone Link (Zero-App QR) & Network Camera (RTSP / HTTP-MJPEG / SRT) studio modal.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        switch::Switch,
    },
    prelude::FluentBuilder as _,
    *,
};
use lecam_capture::{PHONE_LINK_DEVICE_ID, QrMatrix, RTMP_INGEST_DEVICE_ID};
use lecam_core::{DeviceId, VirtualSourceKind};
use lecam_engine::Command;

use crate::{
    app::LeCamApp,
    inspector::{disabled_reason_pill, text_input_box},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhoneModalTab {
    QrLink,
    LarixRtmp,
    NetworkStream,
    VirtualSources,
}

impl LeCamApp {
    pub(crate) fn open_phone_modal(&mut self, tab: PhoneModalTab, cx: &mut Context<Self>) {
        self.phone_modal_open = true;
        self.phone_modal_tab = tab;
        if tab == PhoneModalTab::QrLink && !self.phone_link_state.running {
            self.engine.send(Command::StartPhoneLink);
        } else if tab == PhoneModalTab::LarixRtmp && !self.rtmp_ingest_state.running {
            self.engine.send(Command::StartRtmpIngest);
        }
        cx.notify();
    }

    pub(crate) fn close_phone_modal(&mut self, cx: &mut Context<Self>) {
        self.phone_modal_open = false;
        // Zero open ports when unused: stop local servers if no phone/publisher is connected.
        if self.phone_link_state.running && self.phone_link_state.connected_clients == 0 {
            self.engine.send(Command::StopPhoneLink);
        }
        if self.rtmp_ingest_state.running && self.rtmp_ingest_state.connected_publishers == 0 {
            self.engine.send(Command::StopRtmpIngest);
        }
        cx.notify();
    }

    pub(crate) fn render_phone_modal(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let card_bg = cx.theme().popover;
        let well_bg = cx.theme().muted;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let warning = cx.theme().warning;

        let active_tab = self.phone_modal_tab;
        let tab_bar = div()
            .h_flex()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(cx.theme().tab_bar)
            .child({
                let sel = active_tab == PhoneModalTab::QrLink;
                let b = Button::new("pm-tab-qr")
                    .small()
                    .flex_1()
                    .icon(IconName::QrCode)
                    .label("Phone Link (QR)")
                    .selected(sel);
                let b = if sel { b.primary() } else { b.ghost() };
                b.on_click(cx.listener(|this, _, _, cx| {
                    this.phone_modal_tab = PhoneModalTab::QrLink;
                    if !this.phone_link_state.running {
                        this.engine.send(Command::StartPhoneLink);
                    }
                    cx.notify();
                }))
            })
            .child({
                let sel = active_tab == PhoneModalTab::LarixRtmp;
                let b = Button::new("pm-tab-rtmp")
                    .small()
                    .flex_1()
                    .icon(IconName::Radio)
                    .label("Larix / RTMP")
                    .selected(sel);
                let b = if sel { b.primary() } else { b.ghost() };
                b.on_click(cx.listener(|this, _, _, cx| {
                    this.phone_modal_tab = PhoneModalTab::LarixRtmp;
                    if !this.rtmp_ingest_state.running {
                        this.engine.send(Command::StartRtmpIngest);
                    }
                    cx.notify();
                }))
            })
            .child({
                let sel = active_tab == PhoneModalTab::NetworkStream;
                let b = Button::new("pm-tab-net")
                    .small()
                    .flex_1()
                    .icon(IconName::Globe)
                    .label("Pull Stream")
                    .selected(sel);
                let b = if sel { b.primary() } else { b.ghost() };
                b.on_click(cx.listener(|this, _, _, cx| {
                    this.phone_modal_tab = PhoneModalTab::NetworkStream;
                    cx.notify();
                }))
            })
            .child({
                let sel = active_tab == PhoneModalTab::VirtualSources;
                let b = Button::new("pm-tab-vsrc")
                    .small()
                    .flex_1()
                    .icon(IconName::Monitor)
                    .label("Virtual")
                    .selected(sel);
                let b = if sel { b.primary() } else { b.ghost() };
                b.on_click(cx.listener(|this, _, _, cx| {
                    this.phone_modal_tab = PhoneModalTab::VirtualSources;
                    cx.notify();
                }))
            });

        let body: AnyElement = match active_tab {
            PhoneModalTab::QrLink => {
                let st = self.phone_link_state.clone();
                let use_usb = st.usb_reverse_active;
                let active_url = if use_usb {
                    st.usb_url.clone()
                } else {
                    st.lan_url.clone().or_else(|| st.usb_url.clone())
                };
                let qr_matrix = active_url.as_deref().and_then(|u| QrMatrix::encode(u).ok());
                let is_phone_active = self
                    .active_device
                    .as_ref()
                    .is_some_and(|d| d.id.as_str() == PHONE_LINK_DEVICE_ID);
                let connected = st.connected_clients > 0;

                let qr_widget: AnyElement = if let Some(matrix) = qr_matrix {
                    div()
                        .flex_shrink_0()
                        .p_3()
                        .rounded_xl()
                        .bg(rgb(0xffffff))
                        .border_1()
                        .border_color(border)
                        .child(render_qr_canvas(matrix, 176.0))
                        .into_any_element()
                } else {
                    div()
                        .flex_shrink_0()
                        .size(px(200.0))
                        .rounded_xl()
                        .bg(well_bg)
                        .border_1()
                        .border_color(border)
                        .v_flex()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(Icon::new(IconName::QrCode).large())
                        .child(if st.running {
                            "Detecting LAN address…"
                        } else {
                            "Starting Phone Link server…"
                        })
                        .into_any_element()
                };

                div()
                    .v_flex()
                    .gap_3()
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_4()
                            .w_full()
                            .min_w_0()
                            .child(qr_widget)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .v_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .size(px(8.0))
                                                    .rounded_full()
                                                    .bg(if connected {
                                                        success
                                                    } else if st.running {
                                                        cx.theme().primary
                                                    } else {
                                                        muted
                                                    }),
                                            )
                                            .child(div().text_xs().font_semibold().child(
                                                if connected {
                                                    format!(
                                                        "Phone connected ({})",
                                                        st.connected_clients
                                                    )
                                                } else if st.running {
                                                    "Waiting for phone…".to_owned()
                                                } else {
                                                    "Server stopped".to_owned()
                                                },
                                            )),
                                    )
                                    .child(div().text_xs().text_color(muted).child(if use_usb {
                                        "USB mode active: open the URL below in Chrome on your Android phone for low-latency wired video with no certificate prompt."
                                    } else if st.tls_enabled {
                                        "Works on both iPhone (Safari) & Android (Chrome) over Wi-Fi: scan the QR code, accept the one-time local HTTPS prompt, then tap Start Camera."
                                    } else {
                                        "Scan on the same Wi-Fi network, or enable Android USB mode below."
                                    }))
                                    .when_some(active_url.clone(), |d, url| {
                                        let url_copy = url.clone();
                                        d.child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .w_full()
                                                .min_w_0()
                                                .p_1p5()
                                                .rounded_lg()
                                                .bg(well_bg)
                                                .border_1()
                                                .border_color(border)
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_xs()
                                                        .font_medium()
                                                        .truncate()
                                                        .child(url),
                                                )
                                                .child(
                                                    Button::new("pm-copy-url")
                                                        .xsmall()
                                                        .outline()
                                                        .icon(IconName::Copy)
                                                        .tooltip("Copy URL")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                cx.write_to_clipboard(
                                                                    ClipboardItem::new_string(
                                                                        url_copy.clone(),
                                                                    ),
                                                                );
                                                                this.show_toast(
                                                                    "Copied Phone Link URL"
                                                                        .to_owned(),
                                                                    false,
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )
                                    })
                                    .when(connected && !is_phone_active, |d| {
                                        d.child(
                                            Button::new("pm-switch-phone")
                                                .small()
                                                .primary()
                                                .icon(IconName::Smartphone)
                                                .label("Switch to Phone Camera")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.engine.send(Command::OpenDevice(
                                                        DeviceId::new(PHONE_LINK_DEVICE_ID),
                                                    ));
                                                    this.phone_modal_open = false;
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            ),
                    )
                    // Android USB mode toggle (adb reverse) with 1-click ADB installer
                    .child(
                        div()
                            .p_2p5()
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
                                    .v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .h_flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_1p5()
                                            .text_xs()
                                            .font_medium()
                                            .child(Icon::new(IconName::Usb).xsmall())
                                            .child("Android USB mode (adb reverse)")
                                            .when(!st.adb_available, |el| {
                                                el.child(disabled_reason_pill(
                                                    cx,
                                                    "adb not installed",
                                                ))
                                            }),
                                    )
                                    .child(div().text_xs().text_color(muted).child(
                                        if st.adb_available {
                                            "Streams over USB cable via http://localhost with zero Wi-Fi jitter (Android only; iPhones connect via Wi-Fi QR above)"
                                        } else {
                                            "Download Google's official ADB (~6 MB, no admin needed) for wired Android USB streaming"
                                        },
                                    )),
                            )
                            .child(if st.adb_available {
                                Switch::new("pm-usb-sw")
                                    .checked(st.usb_reverse_active)
                                    .disabled(!st.running)
                                    .accessibility_label("Enable Android USB adb reverse mode")
                                    .on_click(cx.listener(|this, checked: &bool, _, _| {
                                        this.engine.send(Command::SetPhoneLinkUsbReverse(*checked));
                                    }))
                                    .into_any_element()
                            } else {
                                Button::new("pm-install-adb")
                                    .small()
                                    .primary()
                                    .disabled(self.adb_installing)
                                    .label(if self.adb_installing {
                                        "Installing ADB…"
                                    } else {
                                        "Install ADB (1-Click)"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.adb_installing = true;
                                        this.engine.send(Command::InstallAdb);
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            }),
                    )
                    .when_some(st.last_error, |d, err| {
                        d.child(div().text_xs().text_color(warning).child(err))
                    })
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Button::new("pm-toggle-srv")
                                    .small()
                                    .outline()
                                    .label(if st.running {
                                        "Stop server"
                                    } else {
                                        "Start server"
                                    })
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        if st.running {
                                            this.engine.send(Command::StopPhoneLink);
                                        } else {
                                            this.engine.send(Command::StartPhoneLink);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("pm-done-qr")
                                    .small()
                                    .primary()
                                    .label("Done")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_phone_modal(cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            PhoneModalTab::LarixRtmp => {
                let st = self.rtmp_ingest_state.clone();
                let connected = st.connected_publishers > 0;
                let is_rtmp_active = self
                    .active_device
                    .as_ref()
                    .is_some_and(|d| d.id.as_str() == RTMP_INGEST_DEVICE_ID);

                div()
                    .v_flex()
                    .gap_3()
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .size(px(8.0))
                                    .rounded_full()
                                    .bg(if connected {
                                        success
                                    } else if st.running {
                                        cx.theme().primary
                                    } else {
                                        muted
                                    }),
                            )
                            .child(div().text_xs().font_semibold().child(if connected {
                                "Receiving H.264 hardware stream".to_owned()
                            } else if st.running {
                                "Listening for Larix Broadcaster / RTMP push…".to_owned()
                            } else {
                                "Ingest server stopped".to_owned()
                            })),
                    )
                    .when_some(st.ingest_url.clone(), |d, url| {
                        let url_copy = url.clone();
                        d.child(
                            div()
                                .v_flex()
                                .gap_1()
                                .w_full()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("Outgoing connection URL (paste into Larix / OBS)"),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .w_full()
                                        .min_w_0()
                                        .p_2()
                                        .rounded_lg()
                                        .bg(well_bg)
                                        .border_1()
                                        .border_color(border)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .font_medium()
                                                .truncate()
                                                .child(url),
                                        )
                                        .child(
                                            Button::new("pm-copy-rtmp-url")
                                                .xsmall()
                                                .outline()
                                                .icon(IconName::Copy)
                                                .label("Copy")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(url_copy.clone()),
                                                    );
                                                    this.show_toast(
                                                        "Copied RTMP ingest URL".to_owned(),
                                                        false,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .p_2p5()
                            .rounded_lg()
                            .bg(well_bg)
                            .border_1()
                            .border_color(border)
                            .v_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(muted)
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(fg)
                                    .child("Larix Broadcaster setup (Android & iOS):"),
                            )
                            .child("1. Open Settings → Connections → New Connection.")
                            .child("2. Paste the rtmp:// URL above as URL (Mode: Video only, Codec: H.264 / AVC).")
                            .child("3. Save, tap the red Start button — LeCam switches to your phone automatically with hardware decoding."),
                    )
                    .when(connected && !is_rtmp_active, |d| {
                        d.child(
                            Button::new("pm-switch-rtmp")
                                .small()
                                .primary()
                                .icon(IconName::Radio)
                                .label("Switch to Larix / RTMP Ingest")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.engine
                                        .send(Command::OpenDevice(DeviceId::new(RTMP_INGEST_DEVICE_ID)));
                                    this.phone_modal_open = false;
                                    cx.notify();
                                })),
                        )
                    })
                    .when_some(st.last_error, |d, err| {
                        d.child(div().text_xs().text_color(warning).child(err))
                    })
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Button::new("pm-toggle-rtmp")
                                    .small()
                                    .outline()
                                    .label(if st.running {
                                        "Stop ingest"
                                    } else {
                                        "Start ingest"
                                    })
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        if st.running {
                                            this.engine.send(Command::StopRtmpIngest);
                                        } else {
                                            this.engine.send(Command::StartRtmpIngest);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("pm-done-rtmp")
                                    .small()
                                    .primary()
                                    .label("Done")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_phone_modal(cx);
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            PhoneModalTab::NetworkStream => {
                let name_input = self.net_cam_name_input.clone();
                let url_input = self.net_cam_url_input.clone();
                let url_empty = url_input.read(cx).value().trim().is_empty();
                let saved = self.network_cameras.clone();

                let saved_rows: Vec<AnyElement> = saved
                    .into_iter()
                    .enumerate()
                    .map(|(i, spec)| {
                        let dev_id = spec.device_id();
                        let is_active = self.active_device.as_ref().is_some_and(|d| d.id == dev_id);
                        let rm_id = spec.id.clone();
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .p_2()
                            .rounded_lg()
                            .bg(well_bg)
                            .border_1()
                            .border_color(border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .v_flex()
                                    .gap_0p5()
                                    .overflow_hidden()
                                    .child(
                                        div().text_xs().font_semibold().truncate().child(spec.name),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate()
                                            .child(spec.url),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child({
                                        let b = Button::new(("net-connect", i))
                                            .xsmall()
                                            .label(if is_active { "Active" } else { "Connect" })
                                            .disabled(is_active);
                                        let b = if is_active { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.engine.send(Command::OpenDevice(dev_id.clone()));
                                            this.phone_modal_open = false;
                                            cx.notify();
                                        }))
                                    })
                                    .child(
                                        Button::new(("net-del", i))
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Trash)
                                            .tooltip("Remove saved stream")
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.engine.send(Command::RemoveNetworkCamera {
                                                    id: rm_id.clone(),
                                                });
                                            })),
                                    ),
                            )
                            .into_any_element()
                    })
                    .collect();

                div()
                    .v_flex()
                    .gap_3()
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(div().text_xs().text_color(muted).child("Camera name"))
                                    .child(text_input_box(Input::new(&name_input).small())),
                            )
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1()
                                    .child(div().text_xs().text_color(muted).child("Stream URL"))
                                    .child(text_input_box(Input::new(&url_input).small()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child("HTTP-MJPEG (IP Webcam / DroidCam: http://192.168.x.x:8080/video), RTSP (rtsp://…), or SRT (srt://…)."),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        Button::new("net-add-btn")
                                            .small()
                                            .primary()
                                            .icon(IconName::Plus)
                                            .label("Add & Connect")
                                            .disabled(url_empty)
                                            .when(url_empty, |b| b.opacity(0.45))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let name = this
                                                    .net_cam_name_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_owned();
                                                let url = this
                                                    .net_cam_url_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_owned();
                                                if url.is_empty() {
                                                    return;
                                                }
                                                this.engine
                                                    .send(Command::AddNetworkCamera { name, url });
                                                this.net_cam_name_input.update(cx, |s, cx| {
                                                    s.set_value(String::new(), window, cx);
                                                });
                                                this.net_cam_url_input.update(cx, |s, cx| {
                                                    s.set_value(String::new(), window, cx);
                                                });
                                                this.phone_modal_open = false;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .when(!saved_rows.is_empty(), |d| {
                        d.child(
                            div()
                                .pt_2()
                                .border_t_1()
                                .border_color(border)
                                .v_flex()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(muted)
                                        .child("Saved network cameras"),
                                )
                                .children(saved_rows),
                        )
                    })
                    .child(
                        div().h_flex().justify_end().child(
                            Button::new("pm-done-net")
                                .small()
                                .ghost()
                                .label("Close")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_phone_modal(cx);
                                })),
                        ),
                    )
                    .into_any_element()
            }
            PhoneModalTab::VirtualSources => {
                let saved = self.virtual_sources.clone();
                let saved_rows: Vec<AnyElement> = saved
                    .into_iter()
                    .enumerate()
                    .map(|(i, spec)| {
                        let dev_id = spec.device_id();
                        let is_active = self.active_device.as_ref().is_some_and(|d| d.id == dev_id);
                        let rm_id = spec.id.clone();
                        let (icon, subtitle) = match &spec.kind {
                            VirtualSourceKind::ImageFile { path } => {
                                (IconName::Image, path.display().to_string())
                            }
                            VirtualSourceKind::VideoFile { path, .. } => {
                                (IconName::Film, format!("Looping · {}", path.display()))
                            }
                            VirtualSourceKind::ScreenCast => {
                                (IconName::Monitor, "Portal screen share".to_owned())
                            }
                        };
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .p_2()
                            .rounded_lg()
                            .bg(well_bg)
                            .border_1()
                            .border_color(border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(Icon::new(icon).small().text_color(muted))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .v_flex()
                                            .gap_0p5()
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .truncate()
                                                    .child(spec.name),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .truncate()
                                                    .child(subtitle),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child({
                                        let b = Button::new(("vsrc-open", i))
                                            .xsmall()
                                            .label(if is_active { "Active" } else { "Open" })
                                            .disabled(is_active);
                                        let b = if is_active { b.primary() } else { b.outline() };
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.engine.send(Command::OpenDevice(dev_id.clone()));
                                            this.phone_modal_open = false;
                                            cx.notify();
                                        }))
                                    })
                                    .child(
                                        Button::new(("vsrc-del", i))
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Trash)
                                            .tooltip("Remove virtual source")
                                            .on_click(cx.listener(move |this, _, _, _| {
                                                this.engine.send(Command::RemoveVirtualSource {
                                                    id: rm_id.clone(),
                                                });
                                            })),
                                    ),
                            )
                            .into_any_element()
                    })
                    .collect();

                div()
                    .v_flex()
                    .gap_3()
                    .w_full()
                    .min_w_0()
                    .child(
                        div()
                            .p_3()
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
                                    .v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .text_xs()
                                            .font_semibold()
                                            .child(Icon::new(IconName::Monitor).xsmall())
                                            .child("Screen / Window Capture"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child("Share any monitor or window on Wayland & X11 through LeCam's effects and virtual camera."),
                                    ),
                            )
                            .child(
                                Button::new("vsrc-pick-screen")
                                    .small()
                                    .primary()
                                    .icon(IconName::Monitor)
                                    .label("Pick Screen")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.engine.send(Command::OpenScreenCast);
                                        this.phone_modal_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .v_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Add a static image (slides / LUT calibration) or looping video file as a camera input:"),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("vsrc-add-image")
                                            .small()
                                            .flex_1()
                                            .outline()
                                            .icon(IconName::Image)
                                            .label("Add Image Source…")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.browse_virtual_image_source(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vsrc-add-video")
                                            .small()
                                            .flex_1()
                                            .outline()
                                            .icon(IconName::Film)
                                            .label("Add Looping Video…")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.browse_virtual_video_source(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .when(!saved_rows.is_empty(), |d| {
                        d.child(
                            div()
                                .pt_2()
                                .border_t_1()
                                .border_color(border)
                                .v_flex()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(muted)
                                        .child("Saved virtual sources"),
                                )
                                .children(saved_rows),
                        )
                    })
                    .child(
                        div().h_flex().justify_end().child(
                            Button::new("pm-done-vsrc")
                                .small()
                                .ghost()
                                .label("Close")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_phone_modal(cx);
                                })),
                        ),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("phone-link-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.72))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_phone_modal(cx);
                }),
            )
            .child(
                div()
                    .w(px(560.0))
                    .max_w_full()
                    .overflow_hidden()
                    .p_5()
                    .rounded_xl()
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .text_color(fg)
                    .shadow_lg()
                    .v_flex()
                    .gap_3p5()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .text_sm()
                                    .font_semibold()
                                    .child(Icon::new(IconName::Smartphone).small())
                                    .child("Phone, Network & Virtual Sources"),
                            )
                            .child(
                                Button::new("pm-close-x")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .tooltip("Close")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_phone_modal(cx);
                                    })),
                            ),
                    )
                    .child(tab_bar)
                    .child(body),
            )
    }
}

/// Renders a crisp vector QR matrix directly onto a GPUI canvas (zero PNG encoding overhead).
fn render_qr_canvas(matrix: QrMatrix, display_px: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let n = matrix.size as f32;
            let cell = (f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / n)
                .floor()
                .max(1.0);
            let total = cell * n;
            let ox = f32::from(bounds.origin.x) + (f32::from(bounds.size.width) - total) * 0.5;
            let oy = f32::from(bounds.origin.y) + (f32::from(bounds.size.height) - total) * 0.5;
            let dark = hsla(0.0, 0.0, 0.04, 1.0);

            for y in 0..matrix.size {
                for x in 0..matrix.size {
                    if matrix.get(x, y) {
                        let quad_bounds = Bounds {
                            origin: point(px(ox + (x as f32) * cell), px(oy + (y as f32) * cell)),
                            size: size(px(cell), px(cell)),
                        };
                        window.paint_quad(fill(quad_bounds, dark));
                    }
                }
            }
        },
    )
    .size(px(display_px))
}
