//! Dedicated Studio Settings window/modal:
//! - **General**: Appearance, background behavior, and capture folders
//! - **Shortcuts**: Interactive view & edit keybind table with live key capture and conflict checks
//! - **Remote & IPC**: Unix-socket status (`$XDG_RUNTIME_DIR/lecam.sock`) and copyable `lecam-cli ctl` examples
//! - **Diagnostics**: Active hardware metadata, FPS verifier, custom WGSL shaders, and log/JSON reports

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        scroll::Scrollbar,
        switch::Switch,
    },
    prelude::FluentBuilder as _,
    *,
};
use lecam_config::{
    ColorSchemeId, ConfigStore, CustomShortcut, CustomShortcutTarget, PanelSide,
    default_keybindings, matugen_template_snippet,
};
use lecam_core::{AiModelKind, ModelDownloadState};
use lecam_engine::{Command, SELFIE_SEG_SPEC, ULTRAFACE_SPEC, default_ipc_socket_path};

use crate::{
    app::{LeCamApp, clean_device_display_name},
    diagnostics::build_diagnostic_report,
    gallery::{open_path_externally, reveal_in_file_manager},
    inspector::{info_tip, modified_dot},
    keybinds::{
        SHORTCUT_ACTIONS, ShortcutCategory, apply_lecam_keybindings, find_shortcut_conflicts,
        format_keycap_display, keystroke_to_binding_string,
    },
    theme::{apply_ui_font_scale, export_scheme_as_toml, scheme_preview_swatches},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsTab {
    General,
    Shortcuts,
    RemoteIpc,
    Diagnostics,
}

/// Specific section inside Studio Settings so `Ctrl+K` Quick Search can jump directly to and
/// visually highlight the exact setting the user searched for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsSection {
    Theme,
    ColorSchemes,
    FontSize,
    SidebarLayout,
    WindowBehavior,
    CaptureFolders,
    ShortcutsCustom,
    AiModels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CustomShortcutPickerTab {
    Effects,
    Presets,
    Features,
}

impl LeCamApp {
    pub(crate) fn open_settings_modal(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        self.search_modal_open = false;
        self.phone_modal_open = false;
        self.settings_modal_open = true;
        self.settings_modal_tab = tab;
        self.highlighted_setting = None;
        self.pending_settings_scroll = false;
        self.settings_scroll.set_offset(point(px(0.0), px(0.0)));
        self.capturing_shortcut = None;
        cx.notify();
    }

    pub(crate) fn open_settings_section(
        &mut self,
        tab: SettingsTab,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) {
        self.search_modal_open = false;
        self.phone_modal_open = false;
        self.settings_modal_open = true;
        self.settings_modal_tab = tab;
        self.highlighted_setting = Some(section);
        self.pending_settings_scroll = true;
        self.capturing_shortcut = None;
        cx.notify();
    }

    pub(crate) fn close_settings_modal(&mut self, cx: &mut Context<Self>) {
        self.settings_modal_open = false;
        self.highlighted_setting = None;
        self.pending_settings_scroll = false;
        self.capturing_shortcut = None;
        cx.notify();
    }

    pub(crate) fn apply_and_save_keybindings(&mut self, cx: &mut Context<Self>) {
        let resolved = self.resolved_keybindings();
        apply_lecam_keybindings(&resolved, cx);
        if let Ok(mut s) = self.store.load_settings() {
            s.keybindings = self.keybindings.clone();
            s.custom_shortcuts = self.custom_shortcuts.clone();
            let _ = self.store.save_settings(&s);
        }
    }

    pub(crate) fn resolved_keybindings(&self) -> std::collections::BTreeMap<String, String> {
        let mut map = default_keybindings();
        for (k, v) in &self.keybindings {
            map.insert(k.clone(), v.clone());
        }
        map
    }

    fn custom_shortcut_label(&self, target: &CustomShortcutTarget) -> (&'static str, String) {
        match target {
            CustomShortcutTarget::ToggleEffect { effect_id } => {
                let name = self
                    .effects_catalog
                    .iter()
                    .find(|m| m.id == *effect_id)
                    .map_or_else(|| effect_id.clone(), |m| m.name.clone());
                ("Effect", format!("Toggle {name}"))
            }
            CustomShortcutTarget::ApplyPreset { preset_id } => {
                let name = self
                    .presets
                    .iter()
                    .find(|p| p.id == *preset_id)
                    .map_or_else(|| preset_id.clone(), |p| p.name.clone());
                ("Preset", format!("Apply {name}"))
            }
            CustomShortcutTarget::ToggleAutoFrame => {
                ("Feature", "Toggle Smart Auto-Framing".to_owned())
            }
            CustomShortcutTarget::ToggleVcamPause => {
                ("Feature", "Toggle Privacy Slate (Pause VCam)".to_owned())
            }
            CustomShortcutTarget::AutoWhiteBalance => {
                ("Feature", "Auto White Balance (1-Click)".to_owned())
            }
            CustomShortcutTarget::ToggleMicDenoise => {
                ("Feature", "Toggle Mic Noise Filter (RNNoise)".to_owned())
            }
            CustomShortcutTarget::ToggleZebras => {
                ("Feature", "Toggle Overexposure Zebras".to_owned())
            }
            CustomShortcutTarget::ToggleHistogram => {
                ("Feature", "Toggle Luminance Histogram".to_owned())
            }
            CustomShortcutTarget::ToggleTheme => ("Feature", "Toggle Dark / Light Mode".to_owned()),
            CustomShortcutTarget::CycleColorScheme => ("Feature", "Cycle Color Scheme".to_owned()),
            CustomShortcutTarget::OpenColorSchemes => {
                ("Feature", "Open Color Schemes List".to_owned())
            }
            CustomShortcutTarget::ToggleRecordPause => {
                ("Feature", "Pause / Resume Recording".to_owned())
            }
            CustomShortcutTarget::CycleTimer => ("Feature", "Cycle Snapshot Self-Timer".to_owned()),
            CustomShortcutTarget::CycleBurst => {
                ("Feature", "Cycle Snapshot Burst Count".to_owned())
            }
            CustomShortcutTarget::CycleFramingGuide => {
                ("Feature", "Cycle Framing Guide".to_owned())
            }
            CustomShortcutTarget::CycleCamera => {
                ("Feature", "Switch / Cycle Camera Source".to_owned())
            }
            CustomShortcutTarget::ToggleCameraConnection => {
                ("Feature", "Release / Reconnect Camera".to_owned())
            }
            CustomShortcutTarget::ToggleSidebar => {
                ("Feature", "Show / Hide Controls Sidebar".to_owned())
            }
            CustomShortcutTarget::ToggleSidebarSide => {
                ("Feature", "Move Sidebar Left / Right".to_owned())
            }
            CustomShortcutTarget::OpenPhoneModal => {
                ("Feature", "Open Phone & Virtual Sources".to_owned())
            }
            CustomShortcutTarget::OpenScreenCast => {
                ("Feature", "Start Screen / Window Share".to_owned())
            }
        }
    }

    pub(crate) fn handle_shortcut_capture_key(
        &mut self,
        ev: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(action_id) = self.capturing_shortcut.clone() else {
            return false;
        };
        let key_lower = ev.keystroke.key.trim().to_ascii_lowercase();
        if key_lower == "escape" {
            self.capturing_shortcut = None;
            cx.notify();
            return true;
        }
        if key_lower == "backspace" || key_lower == "delete" {
            if let Some(custom_id) = action_id.strip_prefix("custom:") {
                if let Some(cs) = self.custom_shortcuts.iter_mut().find(|c| c.id == custom_id) {
                    cs.key.clear();
                }
            } else {
                self.keybindings.insert(action_id, String::new());
            }
            self.capturing_shortcut = None;
            self.apply_and_save_keybindings(cx);
            self.show_toast("Shortcut cleared (unbound)".to_owned(), false, cx);
            return true;
        }
        // Disallow bare Tab / Enter so modal navigation keys aren't accidentally bound alone
        let no_mods = !ev.keystroke.modifiers.control
            && !ev.keystroke.modifiers.alt
            && !ev.keystroke.modifiers.shift
            && !ev.keystroke.modifiers.platform;
        if no_mods && matches!(key_lower.as_str(), "tab" | "enter" | "return") {
            return true;
        }
        let Some(binding_str) = keystroke_to_binding_string(&ev.keystroke) else {
            // Bare modifier press (e.g. holding Ctrl) — wait for the actual key
            return true;
        };

        let pretty = format_keycap_display(&binding_str);
        if let Some(custom_id) = action_id.strip_prefix("custom:") {
            let mut label = "Custom shortcut".to_owned();
            if let Some(target) = self
                .custom_shortcuts
                .iter()
                .find(|c| c.id == custom_id)
                .map(|c| c.target.clone())
            {
                label = self.custom_shortcut_label(&target).1;
            }
            if let Some(cs) = self.custom_shortcuts.iter_mut().find(|c| c.id == custom_id) {
                cs.key = binding_str;
            }
            self.capturing_shortcut = None;
            self.apply_and_save_keybindings(cx);
            self.show_toast(format!("{label} bound to {pretty}"), false, cx);
            return true;
        }

        let label = SHORTCUT_ACTIONS
            .iter()
            .find(|m| m.id == action_id)
            .map_or_else(|| action_id.clone(), |m| m.label.to_owned());
        let default_key = SHORTCUT_ACTIONS
            .iter()
            .find(|m| m.id == action_id)
            .map_or("", |m| m.default_key);

        if binding_str == default_key {
            self.keybindings.remove(&action_id);
        } else {
            self.keybindings.insert(action_id, binding_str);
        }
        self.capturing_shortcut = None;
        self.apply_and_save_keybindings(cx);
        self.show_toast(format!("{label} bound to {pretty}"), false, cx);
        true
    }

    pub(crate) fn browse_capture_directory(
        &mut self,
        for_videos: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                if for_videos {
                    "Choose Recordings Output Folder"
                } else {
                    "Choose Snapshots Output Folder"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |app, _, cx| {
                    let display = dir.display().to_string();
                    if for_videos {
                        app.record_spec.output_dir = Some(dir);
                        app.push_record_spec(cx);
                        app.show_toast(format!("Recordings folder set to {display}"), false, cx);
                    } else {
                        app.snapshot_spec.output_dir = Some(dir);
                        app.persist_ui_prefs();
                        app.show_toast(format!("Snapshots folder set to {display}"), false, cx);
                    }
                    app.refresh_recent_captures();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn render_settings_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let card_bg = cx.theme().popover;
        let well_bg = cx.theme().muted;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let success = cx.theme().success;
        let warning = cx.theme().warning;
        let primary = cx.theme().primary;

        let active_tab = self.settings_modal_tab;
        let nav_tabs = [
            (SettingsTab::General, IconName::Settings, "General"),
            (SettingsTab::Shortcuts, IconName::Keyboard, "Shortcuts"),
            (SettingsTab::RemoteIpc, IconName::Terminal, "Remote / IPC"),
            (SettingsTab::Diagnostics, IconName::Activity, "Diagnostics"),
        ];

        let tab_bar = div()
            .h_flex()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(cx.theme().tab_bar)
            .children(
                nav_tabs
                    .into_iter()
                    .enumerate()
                    .map(|(i, (tab, icon, label))| {
                        let sel = active_tab == tab;
                        let b = Button::new(("settings-tab", i))
                            .small()
                            .flex_1()
                            .icon(icon)
                            .label(label)
                            .selected(sel);
                        let b = if sel { b.primary() } else { b.ghost() };
                        b.on_click(cx.listener(move |this, _, _, cx| {
                            this.settings_modal_tab = tab;
                            this.highlighted_setting = None;
                            this.capturing_shortcut = None;
                            cx.notify();
                        }))
                    }),
            );

        let body: AnyElement = match active_tab {
            SettingsTab::General => {
                let snap_dir = self
                    .snapshot_spec
                    .output_dir
                    .clone()
                    .unwrap_or_else(ConfigStore::default_pictures_dir);
                let vid_dir = self
                    .record_spec
                    .output_dir
                    .clone()
                    .unwrap_or_else(ConfigStore::default_videos_dir);
                let snap_dir_open = snap_dir.clone();
                let vid_dir_open = vid_dir.clone();
                let snap_custom = self.snapshot_spec.output_dir.is_some();
                let vid_custom = self.record_spec.output_dir.is_some();

                let font_scale = self.ui_font_scale;
                let font_pct = (font_scale * 100.0).round() as i32;
                let font_presets = [
                    (0.90f32, "Small"),
                    (1.00, "Default"),
                    (1.15, "Large"),
                    (1.30, "XL"),
                ];
                let panel_side = self.panel_side;
                let hl = self.highlighted_setting;
                let hl_theme = hl == Some(SettingsSection::Theme);
                let hl_schemes = hl == Some(SettingsSection::ColorSchemes);
                let hl_font = hl == Some(SettingsSection::FontSize);
                let hl_sidebar = hl == Some(SettingsSection::SidebarLayout);
                let hl_window = hl == Some(SettingsSection::WindowBehavior);
                let hl_folders = hl == Some(SettingsSection::CaptureFolders);

                div()
                    .v_flex()
                    .gap_3()
                    .child(
                        settings_group(cx, "Appearance & Layout")
                            .child(
                                div()
                                    .id("set-anchor-theme")
                                    .p_2()
                                    .rounded_lg()
                                    .anchor_scroll(
                                        hl_theme.then(|| self.settings_scroll_anchor.clone()),
                                    )
                                    .when(hl_theme, |d| {
                                        d.bg(primary.opacity(0.10))
                                            .border_1()
                                            .border_color(primary.opacity(0.65))
                                    })
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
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
                                                    .gap_1()
                                                    .text_xs()
                                                    .font_medium()
                                                    .child("Studio theme")
                                                    .child(info_tip(
                                                        "info-set-theme",
                                                        "Switch between LeCam's pure-black Dark theme and warm off-white Light theme.",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("Warm champagne gold accent across both modes"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .h_flex()
                                            .gap_1()
                                            .child({
                                                let b = Button::new("set-theme-dark")
                                                    .xsmall()
                                                    .icon(IconName::Moon)
                                                    .label("Dark")
                                                    .selected(self.dark_mode);
                                                let b = if self.dark_mode {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                };
                                                b.on_click(cx.listener(|this, _, window, cx| {
                                                    this.dark_mode = true;
                                                    this.apply_active_theme(Some(window), cx);
                                                    this.persist_ui_prefs();
                                                    cx.notify();
                                                }))
                                            })
                                            .child({
                                                let b = Button::new("set-theme-light")
                                                    .xsmall()
                                                    .icon(IconName::Sun)
                                                    .label("Light")
                                                    .selected(!self.dark_mode);
                                                let b = if !self.dark_mode {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                };
                                                b.on_click(cx.listener(|this, _, window, cx| {
                                                    this.dark_mode = false;
                                                    this.apply_active_theme(Some(window), cx);
                                                    this.persist_ui_prefs();
                                                    cx.notify();
                                                }))
                                            }),
                                    ),
                            )
                            .child({
                                let active_scheme = self.color_scheme;
                                let dark_now = self.dark_mode;
                                let custom_ref = self.custom_theme.as_ref();
                                let theme_file_path = self.store.custom_theme_path();
                                let custom_name = custom_ref
                                    .and_then(|t| t.name.clone())
                                    .unwrap_or_else(|| "Custom (theme.toml)".to_owned());
                                let custom_err = self.custom_theme_error.clone();

                                let scheme_pills: Vec<AnyElement> = ColorSchemeId::ALL
                                    .iter()
                                    .enumerate()
                                    .map(|(i, &scheme)| {
                                        let sel = scheme == active_scheme;
                                        let (bg_hex, _surf_hex, acc_hex) =
                                            scheme_preview_swatches(scheme, dark_now, custom_ref);
                                        let label = if scheme == ColorSchemeId::Custom {
                                            custom_name.clone()
                                        } else {
                                            scheme.label().to_owned()
                                        };
                                        div()
                                            .id(("set-scheme", i))
                                            .cursor_pointer()
                                            .px_2p5()
                                            .py_1()
                                            .rounded_lg()
                                            .border_1()
                                            .border_color(if sel { primary } else { border })
                                            .bg(if sel {
                                                primary.opacity(0.16)
                                            } else {
                                                well_bg.opacity(0.65)
                                            })
                                            .hover(|s| s.bg(well_bg))
                                            .h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.set_color_scheme(scheme, Some(window), cx);
                                            }))
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_0p5()
                                                    .child(
                                                        div()
                                                            .size(px(10.0))
                                                            .rounded_full()
                                                            .bg(rgb(bg_hex))
                                                            .border_1()
                                                            .border_color(border),
                                                    )
                                                    .child(
                                                        div()
                                                            .size(px(10.0))
                                                            .rounded_full()
                                                            .bg(rgb(acc_hex)),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(fg)
                                                    .child(label),
                                            )
                                            .into_any_element()
                                    })
                                    .collect();

                                div()
                                    .id("set-anchor-schemes")
                                    .p_2()
                                    .rounded_lg()
                                    .anchor_scroll(
                                        hl_schemes.then(|| self.settings_scroll_anchor.clone()),
                                    )
                                    .border_t_1()
                                    .border_color(if hl_schemes || hl_theme {
                                        primary.opacity(0.65)
                                    } else {
                                        border.opacity(0.5)
                                    })
                                    .when(hl_schemes || hl_theme, |d| {
                                        d.bg(primary.opacity(0.10))
                                            .border_1()
                                            .border_color(primary.opacity(0.65))
                                    })
                                    .v_flex()
                                    .gap_2()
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
                                                    .font_medium()
                                                    .when(
                                                        active_scheme != ColorSchemeId::LecamGold,
                                                        |d| d.child(modified_dot()),
                                                    )
                                                    .child("Color scheme")
                                                    .child(info_tip(
                                                        "info-set-scheme",
                                                        "Choose from 9 curated Dark + Light color schemes or use Custom (theme.toml) with live auto-reload for Matugen, Noctalia, or Pywal wallpaper colors.",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("Each scheme adapts to Dark & Light mode"),
                                            ),
                                    )
                                    .child(div().h_flex().flex_wrap().gap_1p5().children(scheme_pills))
                                    .child(
                                        div()
                                            .p_2()
                                            .rounded_lg()
                                            .bg(well_bg.opacity(0.7))
                                            .border_1()
                                            .border_color(if active_scheme == ColorSchemeId::Custom {
                                                primary.opacity(0.55)
                                            } else {
                                                border
                                            })
                                            .v_flex()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .v_flex()
                                                    .gap_0p5()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_medium()
                                                            .child("Custom theme config (Matugen / Noctalia / Pywal)"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .overflow_hidden()
                                                            .child(format!(
                                                                "Auto-reloads on save: {}",
                                                                theme_file_path.display()
                                                            )),
                                                    ),
                                            )
                                            .when_some(custom_err, |d, err| {
                                                d.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(warning)
                                                        .child(format!("Parse error: {err}")),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .flex_wrap()
                                                    .gap_1()
                                                    .child(
                                                        Button::new("theme-open-toml")
                                                            .xsmall()
                                                            .outline()
                                                            .icon(IconName::FolderOpen)
                                                            .label("Open theme.toml")
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    match this
                                                                        .store
                                                                        .ensure_custom_theme_file()
                                                                    {
                                                                        Ok(path) => {
                                                                            this.reload_custom_theme(
                                                                                Some(window),
                                                                                false,
                                                                                cx,
                                                                            );
                                                                            if let Err(err) =
                                                                                open_path_externally(
                                                                                    &path,
                                                                                )
                                                                            {
                                                                                let _ = reveal_in_file_manager(&path);
                                                                                this.show_toast(
                                                                                    format!(
                                                                                        "Opened folder ({err})"
                                                                                    ),
                                                                                    false,
                                                                                    cx,
                                                                                );
                                                                            }
                                                                        }
                                                                        Err(err) => {
                                                                            this.show_toast(
                                                                                format!(
                                                                                    "Failed creating theme.toml: {err}"
                                                                                ),
                                                                                true,
                                                                                cx,
                                                                            );
                                                                        }
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("theme-clone-current")
                                                            .xsmall()
                                                            .outline()
                                                            .icon(IconName::Copy)
                                                            .label("Clone current to theme.toml")
                                                            .tooltip("Export active palette to theme.toml as a starting point and switch to Custom")
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    let toml_txt =
                                                                        export_scheme_as_toml(
                                                                            this.color_scheme,
                                                                            this.custom_theme
                                                                                .as_ref(),
                                                                        );
                                                                    match this
                                                                        .store
                                                                        .write_custom_theme_toml(
                                                                            &toml_txt,
                                                                        ) {
                                                                        Ok(path) => {
                                                                            this.color_scheme =
                                                                                ColorSchemeId::Custom;
                                                                            this.reload_custom_theme(
                                                                                Some(window),
                                                                                false,
                                                                                cx,
                                                                            );
                                                                            this.persist_ui_prefs();
                                                                            this.show_toast(
                                                                                format!(
                                                                                    "Wrote {} — edit & save to live-reload",
                                                                                    path.display()
                                                                                ),
                                                                                false,
                                                                                cx,
                                                                            );
                                                                        }
                                                                        Err(err) => {
                                                                            this.show_toast(
                                                                                format!(
                                                                                    "Failed writing theme.toml: {err}"
                                                                                ),
                                                                                true,
                                                                                cx,
                                                                            );
                                                                        }
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("theme-reload-toml")
                                                            .xsmall()
                                                            .ghost()
                                                            .icon(IconName::RefreshCw)
                                                            .label("Reload")
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.reload_custom_theme(
                                                                        Some(window),
                                                                        true,
                                                                        cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("theme-copy-matugen")
                                                            .xsmall()
                                                            .ghost()
                                                            .icon(IconName::Terminal)
                                                            .label("Copy Matugen template")
                                                            .tooltip("Copy ready-to-use Matugen / Noctalia template targeting ~/.config/lecam/theme.toml")
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    cx.write_to_clipboard(
                                                                        ClipboardItem::new_string(
                                                                            matugen_template_snippet()
                                                                                .to_owned(),
                                                                        ),
                                                                    );
                                                                    this.show_toast(
                                                                        "Copied Matugen / Noctalia template to clipboard".to_owned(),
                                                                        false,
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
                                    .id("set-anchor-font")
                                    .p_2()
                                    .rounded_lg()
                                    .anchor_scroll(
                                        hl_font.then(|| self.settings_scroll_anchor.clone()),
                                    )
                                    .border_t_1()
                                    .border_color(if hl_font {
                                        primary.opacity(0.65)
                                    } else {
                                        border.opacity(0.5)
                                    })
                                    .when(hl_font, |d| {
                                        d.bg(primary.opacity(0.10))
                                            .border_1()
                                            .border_color(primary.opacity(0.65))
                                    })
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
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
                                                    .gap_1()
                                                    .text_xs()
                                                    .font_medium()
                                                    .when((font_scale - 1.0).abs() > 0.01, |d| {
                                                        d.child(modified_dot())
                                                    })
                                                    .child("Interface text size")
                                                    .child(info_tip(
                                                        "info-set-font-scale",
                                                        "Scales all labels, controls, and menus proportionally (85%–145%) for comfortable readability.",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(format!("Current scale: {font_pct}%")),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                Button::new("set-font-dec")
                                                    .xsmall()
                                                    .ghost()
                                                    .disabled(font_scale <= 0.86)
                                                    .icon(IconName::Minus)
                                                    .tooltip("Decrease text size (-5%)")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.ui_font_scale =
                                                            (this.ui_font_scale - 0.05)
                                                                .clamp(0.85, 1.45);
                                                        apply_ui_font_scale(
                                                            this.ui_font_scale,
                                                            window,
                                                            cx,
                                                        );
                                                        this.persist_ui_prefs();
                                                        cx.notify();
                                                    })),
                                            )
                                            .children(font_presets.into_iter().enumerate().map(
                                                |(i, (sc, lbl))| {
                                                    let sel = (font_scale - sc).abs() < 0.03;
                                                    let b = Button::new(("set-font-pre", i))
                                                        .xsmall()
                                                        .selected(sel)
                                                        .label(lbl);
                                                    let b = if sel {
                                                        b.primary()
                                                    } else {
                                                        b.outline()
                                                    };
                                                    b.on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.ui_font_scale = sc;
                                                            apply_ui_font_scale(sc, window, cx);
                                                            this.persist_ui_prefs();
                                                            cx.notify();
                                                        },
                                                    ))
                                                },
                                            ))
                                            .child(
                                                Button::new("set-font-inc")
                                                    .xsmall()
                                                    .ghost()
                                                    .disabled(font_scale >= 1.44)
                                                    .icon(IconName::Plus)
                                                    .tooltip("Increase text size (+5%)")
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.ui_font_scale =
                                                            (this.ui_font_scale + 0.05)
                                                                .clamp(0.85, 1.45);
                                                        apply_ui_font_scale(
                                                            this.ui_font_scale,
                                                            window,
                                                            cx,
                                                        );
                                                        this.persist_ui_prefs();
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id("set-anchor-sidebar")
                                    .p_2()
                                    .rounded_lg()
                                    .anchor_scroll(
                                        hl_sidebar.then(|| self.settings_scroll_anchor.clone()),
                                    )
                                    .border_t_1()
                                    .border_color(if hl_sidebar {
                                        primary.opacity(0.65)
                                    } else {
                                        border.opacity(0.5)
                                    })
                                    .when(hl_sidebar, |d| {
                                        d.bg(primary.opacity(0.10))
                                            .border_1()
                                            .border_color(primary.opacity(0.65))
                                    })
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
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
                                                    .gap_1()
                                                    .text_xs()
                                                    .font_medium()
                                                    .when(panel_side == PanelSide::Left, |d| {
                                                        d.child(modified_dot())
                                                    })
                                                    .child("Controls sidebar position")
                                                    .child(info_tip(
                                                        "info-set-panel-side",
                                                        "Dock the controls panel Left or Right here, or grab the grip handle in its header and drag it across the window. Drag its inner border anytime to resize width.",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(format!(
                                                        "Width: {} px · drag header grip to dock Left/Right",
                                                        self.panel_width.round() as i32
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .h_flex()
                                            .items_center()
                                            .gap_1()
                                            .child({
                                                let sel = panel_side == PanelSide::Left;
                                                let b = Button::new("set-side-left")
                                                    .xsmall()
                                                    .icon(IconName::PanelLeft)
                                                    .label("Left")
                                                    .selected(sel);
                                                let b = if sel { b.primary() } else { b.outline() };
                                                b.on_click(cx.listener(|this, _, _, cx| {
                                                    this.panel_side = PanelSide::Left;
                                                    this.persist_ui_prefs();
                                                    cx.notify();
                                                }))
                                            })
                                            .child({
                                                let sel = panel_side == PanelSide::Right;
                                                let b = Button::new("set-side-right")
                                                    .xsmall()
                                                    .icon(IconName::PanelRight)
                                                    .label("Right")
                                                    .selected(sel);
                                                let b = if sel { b.primary() } else { b.outline() };
                                                b.on_click(cx.listener(|this, _, _, cx| {
                                                    this.panel_side = PanelSide::Right;
                                                    this.persist_ui_prefs();
                                                    cx.notify();
                                                }))
                                            })
                                            .when((self.panel_width - 396.0).abs() > 4.0, |d| {
                                                d.child(
                                                    Button::new("set-panel-reset-w")
                                                        .xsmall()
                                                        .ghost()
                                                        .icon(IconName::RotateCcw)
                                                        .tooltip("Reset sidebar width to 396 px")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.panel_width = 396.0;
                                                            this.persist_ui_prefs();
                                                            cx.notify();
                                                        })),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        settings_group(cx, "Window & Background Behavior")
                            .id("set-anchor-window")
                            .anchor_scroll(
                                hl_window.then(|| self.settings_scroll_anchor.clone()),
                            )
                            .when(hl_window, |d| d.border_color(primary.opacity(0.75)))
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .v_flex()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .text_xs()
                                                    .font_medium()
                                                    .child("Keep virtual camera live on window close")
                                                    .child(info_tip(
                                                        "info-set-keep-live",
                                                        "When enabled, clicking the window close button minimizes LeCam while the virtual camera is active so your call never drops. Press Quit (Ctrl+Q) to force exit.",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("Prevents accidentally cutting your OBS or Meet video feed"),
                                            ),
                                    )
                                    .child(
                                        Switch::new("set-keep-vcam-sw")
                                            .checked(self.keep_running_when_vcam_active)
                                            .accessibility_label("Keep virtual camera live on close")
                                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                                this.keep_running_when_vcam_active = *checked;
                                                this.persist_ui_prefs();
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(border.opacity(0.5))
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .v_flex()
                                            .gap_0p5()
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .text_xs()
                                                    .font_medium()
                                                    .child("Performance overlay (HUD)")
                                                    .child(info_tip(
                                                        "info-set-hud",
                                                        "Shows real-time output FPS, end-to-end capture latency, dropped frames, and GPU pass timing in the corner of the preview.",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("Preview-only telemetry — never recorded or sent to virtual cam"),
                                            ),
                                    )
                                    .child(
                                        Switch::new("set-hud-sw")
                                            .checked(self.show_hud)
                                            .accessibility_label("Show performance HUD")
                                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                                this.show_hud = *checked;
                                                this.persist_ui_prefs();
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        settings_group(cx, "Capture Folders")
                            .id("set-anchor-folders")
                            .anchor_scroll(
                                hl_folders.then(|| self.settings_scroll_anchor.clone()),
                            )
                            .when(hl_folders, |d| d.border_color(primary.opacity(0.75)))
                            .child(
                                div()
                                    .v_flex()
                                    .gap_1p5()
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
                                                    .when(snap_custom, |d| d.child(modified_dot()))
                                                    .child("Snapshots folder")
                                                    .child(info_tip(
                                                        "info-set-snap-dir",
                                                        "Destination folder where still photos (PNG, JPEG, WebP, AVIF) are saved.",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .gap_1()
                                                    .child(
                                                        Button::new("set-snap-browse")
                                                            .xsmall()
                                                            .outline()
                                                            .icon(IconName::FolderOpen)
                                                            .label("Browse")
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.browse_capture_directory(
                                                                        false, window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("set-snap-open")
                                                            .xsmall()
                                                            .ghost()
                                                            .label("Open")
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    let _ = std::fs::create_dir_all(
                                                                        &snap_dir_open,
                                                                    );
                                                                    if let Err(err) =
                                                                        reveal_in_file_manager(
                                                                            &snap_dir_open,
                                                                        )
                                                                    {
                                                                        this.show_toast(
                                                                            format!(
                                                                                "Could not open folder: {err}"
                                                                            ),
                                                                            true,
                                                                            cx,
                                                                        );
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .when(snap_custom, |d| {
                                                        d.child(
                                                            Button::new("set-snap-reset")
                                                                .xsmall()
                                                                .ghost()
                                                                .icon(IconName::RotateCcw)
                                                                .tooltip("Reset to default Pictures/LeCam")
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.snapshot_spec
                                                                            .output_dir = None;
                                                                        this.persist_ui_prefs();
                                                                        this.refresh_recent_captures();
                                                                        cx.notify();
                                                                    },
                                                                )),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .rounded_md()
                                            .bg(well_bg)
                                            .text_xs()
                                            .text_color(muted)
                                            .overflow_hidden()
                                            .child(snap_dir.display().to_string()),
                                    ),
                            )
                            .child(
                                div()
                                    .pt_1p5()
                                    .border_t_1()
                                    .border_color(border.opacity(0.5))
                                    .v_flex()
                                    .gap_1p5()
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
                                                    .when(vid_custom, |d| d.child(modified_dot()))
                                                    .child("Recordings folder")
                                                    .child(info_tip(
                                                        "info-set-vid-dir",
                                                        "Destination folder where recorded video clips (MKV, MP4, WebM) are saved.",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .h_flex()
                                                    .gap_1()
                                                    .child(
                                                        Button::new("set-vid-browse")
                                                            .xsmall()
                                                            .outline()
                                                            .icon(IconName::FolderOpen)
                                                            .label("Browse")
                                                            .on_click(cx.listener(
                                                                |this, _, window, cx| {
                                                                    this.browse_capture_directory(
                                                                        true, window, cx,
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                    .child(
                                                        Button::new("set-vid-open")
                                                            .xsmall()
                                                            .ghost()
                                                            .label("Open")
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    let _ = std::fs::create_dir_all(
                                                                        &vid_dir_open,
                                                                    );
                                                                    if let Err(err) =
                                                                        reveal_in_file_manager(
                                                                            &vid_dir_open,
                                                                        )
                                                                    {
                                                                        this.show_toast(
                                                                            format!(
                                                                                "Could not open folder: {err}"
                                                                            ),
                                                                            true,
                                                                            cx,
                                                                        );
                                                                    }
                                                                },
                                                            )),
                                                    )
                                                    .when(vid_custom, |d| {
                                                        d.child(
                                                            Button::new("set-vid-reset")
                                                                .xsmall()
                                                                .ghost()
                                                                .icon(IconName::RotateCcw)
                                                                .tooltip("Reset to default Videos/LeCam")
                                                                .on_click(cx.listener(
                                                                    |this, _, _, cx| {
                                                                        this.record_spec
                                                                            .output_dir = None;
                                                                        this.push_record_spec(cx);
                                                                        this.refresh_recent_captures();
                                                                    },
                                                                )),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .rounded_md()
                                            .bg(well_bg)
                                            .text_xs()
                                            .text_color(muted)
                                            .overflow_hidden()
                                            .child(vid_dir.display().to_string()),
                                    ),
                            ),
                    )
                    .into_any_element()
            }

            SettingsTab::Shortcuts => {
                let resolved = self.resolved_keybindings();
                let conflicts = find_shortcut_conflicts(&resolved, &self.custom_shortcuts);
                let any_custom = !self.keybindings.is_empty();
                let hl_custom = self.highlighted_setting == Some(SettingsSection::ShortcutsCustom);
                let categories = [
                    ShortcutCategory::Capture,
                    ShortcutCategory::View,
                    ShortcutCategory::Navigation,
                ];

                let mut sections: Vec<AnyElement> = Vec::new();
                for cat in categories {
                    let rows: Vec<AnyElement> = SHORTCUT_ACTIONS
                        .iter()
                        .enumerate()
                        .filter(|(_, m)| m.category == cat)
                        .map(|(idx, meta)| {
                            let cur_key = resolved
                                .get(meta.id)
                                .map(String::as_str)
                                .unwrap_or(meta.default_key);
                            let is_modified = cur_key != meta.default_key;
                            let is_conflict = conflicts.contains(meta.id);
                            let is_recording =
                                self.capturing_shortcut.as_deref() == Some(meta.id);
                            let action_id = meta.id;

                            let keycap_label = if is_recording {
                                "Press any key…".to_owned()
                            } else {
                                format_keycap_display(cur_key)
                            };

                            div()
                                .h_flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .py_1p5()
                                .border_t_1()
                                .border_color(border.opacity(0.45))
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
                                                .when(is_modified, |d| d.child(modified_dot()))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_medium()
                                                        .child(meta.label),
                                                )
                                                .when(is_conflict, |d| {
                                                    d.child(
                                                        div()
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(warning.opacity(0.18))
                                                            .text_xs()
                                                            .text_color(warning)
                                                            .child("conflict"),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(meta.description),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .h_flex()
                                        .items_center()
                                        .gap_1()
                                        .child({
                                            let b = Button::new(("kb-edit", idx))
                                                .xsmall()
                                                .label(keycap_label)
                                                .tooltip(if is_recording {
                                                    "Press any single key or key combination, Backspace to unbind, or Esc to cancel"
                                                } else {
                                                    "Click and press any single key or combination to rebind"
                                                })
                                                .selected(is_recording);
                                            let b = if is_recording {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            };
                                            b.on_click(cx.listener(move |this, _, window, cx| {
                                                if this.capturing_shortcut.as_deref()
                                                    == Some(action_id)
                                                {
                                                    this.capturing_shortcut = None;
                                                } else {
                                                    this.capturing_shortcut =
                                                        Some(action_id.to_owned());
                                                    window.focus(&this.focus_handle, cx);
                                                }
                                                cx.notify();
                                            }))
                                        })
                                        .child(
                                            Button::new(("kb-reset", idx))
                                                .xsmall()
                                                .ghost()
                                                .disabled(!is_modified)
                                                .when(!is_modified, |b| b.opacity(0.3))
                                                .icon(IconName::RotateCcw)
                                                .tooltip(format!(
                                                    "Reset to default ({})",
                                                    format_keycap_display(meta.default_key)
                                                ))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.keybindings.remove(action_id);
                                                    this.capturing_shortcut = None;
                                                    this.apply_and_save_keybindings(cx);
                                                    cx.notify();
                                                })),
                                        ),
                                )
                                .into_any_element()
                        })
                        .collect();

                    sections.push(
                        settings_group(cx, cat.label())
                            .children(rows)
                            .into_any_element(),
                    );
                }

                // Custom shortcuts section: bind any single key or combo to toggle an effect,
                // apply a preset, or run a studio feature on the live camera screen.
                let custom_rows: Vec<AnyElement> = self
                    .custom_shortcuts
                    .iter()
                    .enumerate()
                    .map(|(idx, cs)| {
                        let cid = cs.id.clone();
                        let cap_key = format!("custom:{cid}");
                        let is_recording = self.capturing_shortcut.as_deref() == Some(&cap_key);
                        let is_conflict = conflicts.contains(&cap_key);
                        let (kind_badge, label) = self.custom_shortcut_label(&cs.target);
                        let keycap_label = if is_recording {
                            "Press any key…".to_owned()
                        } else {
                            format_keycap_display(&cs.key)
                        };
                        let cid_del = cid.clone();
                        let cap_key_click = cap_key.clone();

                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .py_1p5()
                            .border_t_1()
                            .border_color(border.opacity(0.45))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(well_bg)
                                            .text_xs()
                                            .text_color(muted)
                                            .child(kind_badge),
                                    )
                                    .child(div().text_xs().font_medium().child(label))
                                    .when(is_conflict, |d| {
                                        d.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(warning.opacity(0.18))
                                                .text_xs()
                                                .text_color(warning)
                                                .child("conflict"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child({
                                        let b = Button::new(("kb-custom-edit", idx))
                                            .xsmall()
                                            .label(keycap_label)
                                            .selected(is_recording);
                                        let b = if is_recording {
                                            b.primary()
                                        } else {
                                            b.outline()
                                        };
                                        b.on_click(cx.listener(move |this, _, window, cx| {
                                            if this.capturing_shortcut.as_deref()
                                                == Some(cap_key_click.as_str())
                                            {
                                                this.capturing_shortcut = None;
                                            } else {
                                                this.capturing_shortcut =
                                                    Some(cap_key_click.clone());
                                                window.focus(&this.focus_handle, cx);
                                            }
                                            cx.notify();
                                        }))
                                    })
                                    .child(
                                        Button::new(("kb-custom-del", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Trash)
                                            .tooltip("Remove custom shortcut")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.custom_shortcuts.retain(|c| c.id != cid_del);
                                                if this.capturing_shortcut.as_deref()
                                                    == Some(format!("custom:{cid_del}").as_str())
                                                {
                                                    this.capturing_shortcut = None;
                                                }
                                                this.apply_and_save_keybindings(cx);
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .into_any_element()
                    })
                    .collect();

                let picker_tab = self.custom_shortcut_picker_tab;
                let picker_pills: Vec<AnyElement> = match picker_tab {
                    CustomShortcutPickerTab::Effects => self
                        .effects_catalog
                        .iter()
                        .enumerate()
                        .map(|(i, meta)| {
                            let eff_id = meta.id.clone();
                            let eff_name = meta.name.clone();
                            let already = self.custom_shortcuts.iter().any(|c| {
                                matches!(&c.target, CustomShortcutTarget::ToggleEffect { effect_id } if effect_id == &eff_id)
                            });
                            let b = Button::new(("add-cs-fx", i))
                                .xsmall()
                                .icon(if already { IconName::Check } else { IconName::Plus })
                                .label(eff_name)
                                .tooltip("Click to add shortcut and press a key to bind");
                            let b = if already { b.primary() } else { b.outline() };
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                let target = CustomShortcutTarget::ToggleEffect {
                                    effect_id: eff_id.clone(),
                                };
                                let id = if let Some(ex) =
                                    this.custom_shortcuts.iter().find(|c| c.target == target)
                                {
                                    ex.id.clone()
                                } else {
                                    let new_id = format!("fx_{eff_id}");
                                    this.custom_shortcuts.push(CustomShortcut {
                                        id: new_id.clone(),
                                        key: String::new(),
                                        target,
                                    });
                                    this.apply_and_save_keybindings(cx);
                                    new_id
                                };
                                this.capturing_shortcut = Some(format!("custom:{id}"));
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .into_any_element()
                        })
                        .collect(),
                    CustomShortcutPickerTab::Presets => self
                        .presets
                        .iter()
                        .enumerate()
                        .map(|(i, preset)| {
                            let pid = preset.id.clone();
                            let pname = preset.name.clone();
                            let already = self.custom_shortcuts.iter().any(|c| {
                                matches!(&c.target, CustomShortcutTarget::ApplyPreset { preset_id } if preset_id == &pid)
                            });
                            let b = Button::new(("add-cs-pre", i))
                                .xsmall()
                                .icon(if already { IconName::Check } else { IconName::Plus })
                                .label(pname)
                                .tooltip("Click to add shortcut and press a key to bind");
                            let b = if already { b.primary() } else { b.outline() };
                            b.on_click(cx.listener(move |this, _, window, cx| {
                                let target = CustomShortcutTarget::ApplyPreset {
                                    preset_id: pid.clone(),
                                };
                                let id = if let Some(ex) =
                                    this.custom_shortcuts.iter().find(|c| c.target == target)
                                {
                                    ex.id.clone()
                                } else {
                                    let new_id = format!("pre_{pid}");
                                    this.custom_shortcuts.push(CustomShortcut {
                                        id: new_id.clone(),
                                        key: String::new(),
                                        target,
                                    });
                                    this.apply_and_save_keybindings(cx);
                                    new_id
                                };
                                this.capturing_shortcut = Some(format!("custom:{id}"));
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .into_any_element()
                        })
                        .collect(),
                    CustomShortcutPickerTab::Features => {
                        let feats = [
                            ("auto_frame", "Smart Auto-Framing", CustomShortcutTarget::ToggleAutoFrame),
                            ("vcam_pause", "Privacy Slate Pause", CustomShortcutTarget::ToggleVcamPause),
                            ("auto_wb", "Auto White Balance", CustomShortcutTarget::AutoWhiteBalance),
                            ("mic_denoise", "Mic Noise Filter", CustomShortcutTarget::ToggleMicDenoise),
                            ("zebras", "Zebra Stripes", CustomShortcutTarget::ToggleZebras),
                            ("histogram", "Luminance Histogram", CustomShortcutTarget::ToggleHistogram),
                            ("toggle_theme", "Toggle Dark / Light", CustomShortcutTarget::ToggleTheme),
                            ("cycle_scheme", "Cycle Color Scheme", CustomShortcutTarget::CycleColorScheme),
                            ("open_schemes", "Open Color Schemes", CustomShortcutTarget::OpenColorSchemes),
                            ("rec_pause", "Pause / Resume Recording", CustomShortcutTarget::ToggleRecordPause),
                            ("cycle_timer", "Cycle Self-Timer", CustomShortcutTarget::CycleTimer),
                            ("cycle_burst", "Cycle Burst Count", CustomShortcutTarget::CycleBurst),
                            ("cycle_guide", "Cycle Framing Guide", CustomShortcutTarget::CycleFramingGuide),
                            ("cycle_cam", "Cycle Camera Source", CustomShortcutTarget::CycleCamera),
                            ("toggle_cam", "Release / Reconnect Camera", CustomShortcutTarget::ToggleCameraConnection),
                            ("toggle_sidebar", "Show / Hide Sidebar", CustomShortcutTarget::ToggleSidebar),
                            ("sidebar_side", "Swap Sidebar Left / Right", CustomShortcutTarget::ToggleSidebarSide),
                            ("open_phone", "Open Phone & Sources", CustomShortcutTarget::OpenPhoneModal),
                            ("screen_share", "Screen / Window Share", CustomShortcutTarget::OpenScreenCast),
                        ];
                        feats
                            .into_iter()
                            .enumerate()
                            .map(|(i, (slug, lbl, target))| {
                                let already =
                                    self.custom_shortcuts.iter().any(|c| c.target == target);
                                let b = Button::new(("add-cs-feat", i))
                                    .xsmall()
                                    .icon(if already { IconName::Check } else { IconName::Plus })
                                    .label(lbl)
                                    .tooltip("Click to add shortcut and press a key to bind");
                                let b = if already { b.primary() } else { b.outline() };
                                b.on_click(cx.listener(move |this, _, window, cx| {
                                    let id = if let Some(ex) =
                                        this.custom_shortcuts.iter().find(|c| c.target == target)
                                    {
                                        ex.id.clone()
                                    } else {
                                        let new_id = format!("feat_{slug}");
                                        this.custom_shortcuts.push(CustomShortcut {
                                            id: new_id.clone(),
                                            key: String::new(),
                                            target: target.clone(),
                                        });
                                        this.apply_and_save_keybindings(cx);
                                        new_id
                                    };
                                    this.capturing_shortcut = Some(format!("custom:{id}"));
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }))
                                .into_any_element()
                            })
                            .collect()
                    }
                };

                let custom_section = settings_group(cx, "Custom Effect, Preset & Feature Shortcuts")
                    .id("set-anchor-custom-shortcuts")
                    .anchor_scroll(hl_custom.then(|| self.settings_scroll_anchor.clone()))
                    .when(hl_custom, |d| d.border_color(primary.opacity(0.75)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Bind any single key (e.g. 1, E, F2) or combo (e.g. Alt+B) to toggle an effect, apply a preset, or switch studio features while on the live camera screen."),
                    )
                    .children(custom_rows)
                    .child(
                        div()
                            .pt_2()
                            .border_t_1()
                            .border_color(border.opacity(0.5))
                            .v_flex()
                            .gap_2()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(muted)
                                            .child("Add shortcut for:"),
                                    )
                                    .children(
                                        [
                                            (CustomShortcutPickerTab::Effects, "Toggle Effect"),
                                            (CustomShortcutPickerTab::Presets, "Apply Preset"),
                                            (CustomShortcutPickerTab::Features, "Studio Feature"),
                                        ]
                                        .into_iter()
                                        .enumerate()
                                        .map(|(i, (tab, lbl))| {
                                            let sel = picker_tab == tab;
                                            let b = Button::new(("cs-pick-tab", i))
                                                .xsmall()
                                                .selected(sel)
                                                .label(lbl);
                                            let b = if sel { b.primary() } else { b.outline() };
                                            b.on_click(cx.listener(move |this, _, _, cx| {
                                                this.custom_shortcut_picker_tab = tab;
                                                cx.notify();
                                            }))
                                        }),
                                    ),
                            )
                            .child(div().h_flex().flex_wrap().gap_1().children(picker_pills)),
                    );

                div()
                    .v_flex()
                    .gap_3()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2p5()
                            .py_2()
                            .rounded_lg()
                            .bg(well_bg)
                            .border_1()
                            .border_color(if self.capturing_shortcut.is_some() {
                                primary
                            } else {
                                border
                            })
                            .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(
                                if self.capturing_shortcut.is_some() {
                                    "Listening — press any single key (e.g. W, 1, F2) or combo (e.g. Alt+B, Ctrl+Shift+S), Backspace to unbind, or Esc to cancel."
                                } else {
                                    "Click any badge to rebind with a single key or combo. Camera shortcuts only trigger on the live camera screen (never in Settings or Gallery)."
                                },
                            ))
                            .child(
                                div().flex_shrink_0().child(
                                    Button::new("kb-reset-all")
                                        .xsmall()
                                        .outline()
                                        .disabled(!any_custom)
                                        .icon(IconName::RotateCcw)
                                        .label("Reset defaults")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.keybindings.clear();
                                            this.capturing_shortcut = None;
                                            this.apply_and_save_keybindings(cx);
                                            this.show_toast(
                                                "Restored all default keyboard shortcuts".to_owned(),
                                                false,
                                                cx,
                                            );
                                        })),
                                ),
                            ),
                    )
                    .child(custom_section)
                    .children(sections)
                    .into_any_element()
            }

            SettingsTab::RemoteIpc => {
                let active_sock = self.engine.ipc_socket_path().map(ToOwned::to_owned);
                let sock_display = active_sock
                    .clone()
                    .unwrap_or_else(default_ipc_socket_path)
                    .display()
                    .to_string();
                let sock_live = active_sock.is_some();
                let sock_for_copy = sock_display.clone();

                let examples = [
                    ("Live studio status (JSON)", "lecam-cli --json ctl status"),
                    ("Trigger snapshot", "lecam-cli ctl snapshot"),
                    ("Toggle video recording", "lecam-cli ctl toggle-record"),
                    ("Toggle virtual camera", "lecam-cli ctl toggle-vcam"),
                    (
                        "Pause virtual cam (privacy slate)",
                        "lecam-cli ctl vcam pause",
                    ),
                    ("Apply a camera preset", "lecam-cli ctl preset studio_crisp"),
                    (
                        "Toggle AI Background Blur",
                        "lecam-cli ctl effect background_matte toggle",
                    ),
                    (
                        "Toggle Smart Auto-Framing",
                        "lecam-cli ctl auto-frame toggle",
                    ),
                    (
                        "Toggle a shader effect",
                        "lecam-cli ctl effect vignette toggle",
                    ),
                    (
                        "Release camera for OBS/Meet",
                        "lecam-cli ctl camera release",
                    ),
                ];

                div()
                    .v_flex()
                    .gap_3()
                    .child(
                        settings_group(cx, "Unix Socket Remote Control")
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
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .size(px(8.0))
                                                    .rounded_full()
                                                    .bg(if sock_live { success } else { warning }),
                                            )
                                            .child(div().text_xs().font_medium().child(
                                                if sock_live {
                                                    "Listening (0600 user-private)"
                                                } else {
                                                    "Not bound (another instance may own socket)"
                                                },
                                            ))
                                            .child(info_tip(
                                                "info-set-ipc",
                                                "Control LeCam from Hyprland/Sway keybinds, Elgato Stream Deck, Waybar modules, or shell scripts using `lecam-cli ctl`.",
                                            )),
                                    )
                                    .child(
                                        Button::new("ipc-copy-sock")
                                            .xsmall()
                                            .outline()
                                            .icon(IconName::Copy)
                                            .label("Copy path")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    sock_for_copy.clone(),
                                                ));
                                                this.show_toast(
                                                    "Copied IPC socket path".to_owned(),
                                                    false,
                                                    cx,
                                                );
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(well_bg)
                                    .text_xs()
                                    .text_color(muted)
                                    .child(sock_display),
                            ),
                    )
                    .child(
                        settings_group(cx, "Quick CLI & Automation Examples").children(
                            examples.into_iter().enumerate().map(|(i, (desc, cmd))| {
                                let cmd_copy = cmd.to_owned();
                                div()
                                    .h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .py_1()
                                    .border_t_1()
                                    .border_color(border.opacity(0.45))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .v_flex()
                                            .gap_0p5()
                                            .child(div().text_xs().text_color(muted).child(desc))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(fg)
                                                    .child(cmd),
                                            ),
                                    )
                                    .child(
                                        Button::new(("ipc-ex-copy", i))
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Copy)
                                            .tooltip("Copy command")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    cmd_copy.clone(),
                                                ));
                                                this.show_toast(
                                                    format!("Copied: {cmd_copy}"),
                                                    false,
                                                    cx,
                                                );
                                            })),
                                    )
                            }),
                        ),
                    )
                    .into_any_element()
            }

            SettingsTab::Diagnostics => {
                let measured_text = self.last_measured_fps.map(|(fps, secs)| {
                    format!("Measured sensor rate: {fps:.2} fps over {secs:.1}s")
                });
                let shaders_dir = lecam_gpu::default_shaders_dir();
                let shaders_dir_open = shaders_dir.clone();

                let meta_rows: Vec<AnyElement> = if let Some(dev) = self.active_device.clone() {
                    let usb_id = match (dev.usb_vendor_id, dev.usb_product_id) {
                        (Some(v), Some(p)) => format!("{v:04x}:{p:04x}"),
                        _ => "N/A".to_owned(),
                    };
                    let transport = match dev.backend {
                        lecam_core::BackendKind::PipeWire => "PipeWire (multi-app shared)",
                        lecam_core::BackendKind::V4l2 => "Direct V4L2",
                        lecam_core::BackendKind::MediaFoundation => "Windows Media Foundation",
                        lecam_core::BackendKind::AvFoundation => "macOS AVFoundation",
                        lecam_core::BackendKind::Network => "Network stream",
                        lecam_core::BackendKind::PhoneLink => "Phone Camera (QR Link)",
                        lecam_core::BackendKind::VirtualSource => "Virtual input source",
                        lecam_core::BackendKind::Synthetic => "Synthetic test pattern",
                    };
                    let kv = [
                        ("Active camera", clean_device_display_name(&dev.name)),
                        ("Transport", transport.to_owned()),
                        ("Node / URI", dev.path),
                        ("Driver", format!("{} ({})", dev.driver, dev.driver_version)),
                        ("USB ID", usb_id),
                        (
                            "Preview path",
                            self.preview_sink.borrow().mode_label().to_owned(),
                        ),
                    ];
                    kv.into_iter()
                        .map(|(k, v)| {
                            div()
                                .h_flex()
                                .justify_between()
                                .gap_3()
                                .py_1()
                                .border_t_1()
                                .border_color(border.opacity(0.4))
                                .text_xs()
                                .child(div().text_color(muted).child(k))
                                .child(div().font_medium().child(v))
                                .into_any_element()
                        })
                        .collect()
                } else {
                    vec![
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("No active camera connected.")
                            .into_any_element(),
                    ]
                };

                let models_dir = self.ai_models_status.models_dir.clone();
                let models_dir_open = models_dir.clone();
                let model_entries = [
                    (SELFIE_SEG_SPEC, self.ai_models_status.selfie_seg.clone()),
                    (ULTRAFACE_SPEC, self.ai_models_status.ultraface.clone()),
                ];

                div()
                    .v_flex()
                    .gap_3()
                    .child(settings_group(cx, "Hardware & Pipeline Details").children(meta_rows))
                    .child(
                        settings_group(cx, "On-Demand AI Models (Optional)")
                            .id("set-anchor-ai-models")
                            .anchor_scroll(
                                (self.highlighted_setting == Some(SettingsSection::AiModels))
                                    .then(|| self.settings_scroll_anchor.clone()),
                            )
                            .when(self.highlighted_setting == Some(SettingsSection::AiModels), |d| {
                                d.border_color(primary.opacity(0.75))
                            })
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
                                                "SHA-256 verified cache: {}",
                                                models_dir.display()
                                            )),
                                    )
                                    .child(
                                        Button::new("ai-models-open-dir")
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::FolderOpen)
                                            .label("Folder")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let _ = std::fs::create_dir_all(&models_dir_open);
                                                if let Err(err) =
                                                    reveal_in_file_manager(&models_dir_open)
                                                {
                                                    this.show_toast(
                                                        format!("Could not open folder: {err}"),
                                                        true,
                                                        cx,
                                                    );
                                                }
                                            })),
                                    ),
                            )
                            .children(model_entries.into_iter().enumerate().map(
                                |(idx, (spec, st))| {
                                    let kind: AiModelKind = spec.kind;
                                    let is_ready = st == ModelDownloadState::Ready;
                                    let is_dl = st == ModelDownloadState::Downloading;
                                    let badge_txt = match &st {
                                        ModelDownloadState::Ready => "Installed".to_owned(),
                                        ModelDownloadState::Downloading => {
                                            "Downloading…".to_owned()
                                        }
                                        ModelDownloadState::NotDownloaded => {
                                            format!("{} KB", spec.approx_size_kb)
                                        }
                                        ModelDownloadState::Error(_) => "Error".to_owned(),
                                    };
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .py_1p5()
                                        .border_t_1()
                                        .border_color(border.opacity(0.45))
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
                                                                .child(spec.display_name),
                                                        )
                                                        .child(
                                                            div()
                                                                .px_1p5()
                                                                .py_0p5()
                                                                .rounded_sm()
                                                                .bg(if is_ready {
                                                                    success.opacity(0.16)
                                                                } else {
                                                                    well_bg
                                                                })
                                                                .text_xs()
                                                                .text_color(if is_ready {
                                                                    success
                                                                } else {
                                                                    muted
                                                                })
                                                                .child(badge_txt),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(muted)
                                                        .child(format!(
                                                            "{} · {} KB · Pure-Rust ONNX",
                                                            spec.license, spec.approx_size_kb
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .h_flex()
                                                .gap_1()
                                                .when(!is_ready, |d| {
                                                    d.child(
                                                        Button::new(("ai-dl-btn", idx))
                                                            .xsmall()
                                                            .primary()
                                                            .disabled(is_dl)
                                                            .label(if is_dl {
                                                                "Downloading…"
                                                            } else {
                                                                "Download"
                                                            })
                                                            .on_click(cx.listener(
                                                                move |this, _, _, _| {
                                                                    this.engine.send(
                                                                        Command::DownloadAiModel(
                                                                            kind,
                                                                        ),
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                })
                                                .when(is_ready, |d| {
                                                    d.child(
                                                        Button::new(("ai-del-btn", idx))
                                                            .xsmall()
                                                            .ghost()
                                                            .icon(IconName::Trash)
                                                            .tooltip(
                                                                "Delete cached model from disk",
                                                            )
                                                            .on_click(cx.listener(
                                                                move |this, _, _, _| {
                                                                    this.engine.send(
                                                                        Command::DeleteAiModel(
                                                                            kind,
                                                                        ),
                                                                    );
                                                                },
                                                            )),
                                                    )
                                                }),
                                        )
                                },
                            )),
                    )
                    .child(
                        settings_group(cx, "Tools, Logs & Custom Shaders")
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .child(
                                        Button::new("diag-measure-fps")
                                            .small()
                                            .outline()
                                            .disabled(self.active_device.is_none())
                                            .icon(IconName::CircleGauge)
                                            .label("Verify FPS (3s)")
                                            .on_click(cx.listener(|this, _, _, _| {
                                                this.engine
                                                    .send(Command::MeasureActualFps { seconds: 3 });
                                            })),
                                    )
                                    .child(
                                        Button::new("diag-rescan")
                                            .small()
                                            .outline()
                                            .icon(IconName::RefreshCw)
                                            .label("Rescan cameras")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.engine.send(Command::RefreshDevices);
                                                this.show_toast(
                                                    "Rescanned video devices".to_owned(),
                                                    false,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("diag-copy-json")
                                            .small()
                                            .outline()
                                            .icon(IconName::Copy)
                                            .label("Copy camera JSON")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let report = serde_json::json!({
                                                    "device": this.active_device,
                                                    "active_format": this.active_format,
                                                    "formats": this.formats,
                                                    "controls": this.controls,
                                                });
                                                if let Ok(json) =
                                                    serde_json::to_string_pretty(&report)
                                                {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(json),
                                                    );
                                                    this.show_toast(
                                                        "Copied camera JSON report to clipboard"
                                                            .to_owned(),
                                                        false,
                                                        cx,
                                                    );
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("diag-copy-bundle")
                                            .small()
                                            .outline()
                                            .icon(IconName::Info)
                                            .label("Copy diagnostic report")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let mode = this
                                                    .preview_sink
                                                    .borrow()
                                                    .mode_label()
                                                    .to_owned();
                                                let report = build_diagnostic_report(
                                                    &this.log_path,
                                                    &mode,
                                                    this.active_device.as_ref(),
                                                    this.active_format,
                                                    &this.vcam_state,
                                                );
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    report,
                                                ));
                                                this.show_toast(
                                                    "Copied diagnostic report to clipboard"
                                                        .to_owned(),
                                                    false,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("diag-open-log")
                                            .small()
                                            .outline()
                                            .icon(IconName::FolderOpen)
                                            .label("Open log file")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Err(err) =
                                                    reveal_in_file_manager(&this.log_path)
                                                {
                                                    this.show_toast(
                                                        format!(
                                                            "Could not open log folder: {err}"
                                                        ),
                                                        true,
                                                        cx,
                                                    );
                                                }
                                            })),
                                    ),
                            )
                            .when_some(measured_text, |el, txt| {
                                el.child(div().text_xs().text_color(success).child(txt))
                            })
                            .child(
                                div()
                                    .pt_2()
                                    .border_t_1()
                                    .border_color(border.opacity(0.5))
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
                                                    .text_xs()
                                                    .font_medium()
                                                    .child("Custom WGSL Shaders"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .overflow_hidden()
                                                    .child(shaders_dir.display().to_string()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .h_flex()
                                            .gap_1()
                                            .child(
                                                Button::new("diag-reload-wgsl")
                                                    .xsmall()
                                                    .outline()
                                                    .icon(IconName::RefreshCw)
                                                    .label("Reload")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.engine.send(Command::ReloadShaders);
                                                        this.show_toast(
                                                            "Reloaded custom WGSL shaders"
                                                                .to_owned(),
                                                            false,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                            .child(
                                                Button::new("diag-open-shaders")
                                                    .xsmall()
                                                    .ghost()
                                                    .icon(IconName::FolderOpen)
                                                    .label("Folder")
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            let _ = std::fs::create_dir_all(
                                                                &shaders_dir_open,
                                                            );
                                                            if let Err(err) =
                                                                reveal_in_file_manager(
                                                                    &shaders_dir_open,
                                                                )
                                                            {
                                                                this.show_toast(
                                                                    format!(
                                                                        "Could not open folder: {err}"
                                                                    ),
                                                                    true,
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    )),
                                            ),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("settings-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.68))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_settings_modal(cx);
                }),
            )
            .child(
                div()
                    .id("settings-modal-card")
                    .w(px(720.0))
                    .max_h(px(660.0))
                    .p_5()
                    .rounded_2xl()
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
                                    .child(Icon::new(IconName::Settings).small())
                                    .child("Studio Settings"),
                            )
                            .child(
                                Button::new("settings-modal-close")
                                    .xsmall()
                                    .ghost()
                                    .icon(IconName::Close)
                                    .tooltip("Close (Esc)")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_settings_modal(cx);
                                    })),
                            ),
                    )
                    .child(tab_bar)
                    .child({
                        if self.pending_settings_scroll {
                            self.pending_settings_scroll = false;
                            self.settings_scroll_anchor.scroll_to(window, cx);
                        }
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .max_h(px(500.0))
                            .child(
                                div()
                                    .id("settings-modal-scroll")
                                    .size_full()
                                    .max_h(px(500.0))
                                    .pr_2()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.settings_scroll)
                                    .child(body),
                            )
                            .child(Scrollbar::vertical(&self.settings_scroll))
                    }),
            )
    }
}

fn settings_group<T>(cx: &Context<T>, title: &str) -> Div {
    let bg = cx.theme().background;
    let border = cx.theme().border;
    let fg = cx.theme().foreground;
    div()
        .v_flex()
        .gap_2()
        .p_3p5()
        .rounded_xl()
        .bg(bg)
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
