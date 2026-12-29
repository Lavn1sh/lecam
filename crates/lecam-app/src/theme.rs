use gpui_kit::{
    component::theme::{Theme, ThemeMode},
    *,
};

/// Applies LeCam's UI font scale (`0.85..=1.45`) to both GPUI's root `rem` size and GPUI Kit's
/// `Theme::font_size` so every label, button, slider, and modal scales cleanly and proportionally.
/// Base `1.0` (`Default`) uses `18.5px` rem / `16.0px` body so all presets (`Small`, `Default`,
/// `Large`, `XL`) read comfortably on modern desktop displays.
pub fn apply_ui_font_scale(scale: f32, window: &mut Window, cx: &mut App) {
    let s = scale.clamp(0.85, 1.45);
    window.set_rem_size(px(18.5 * s));
    Theme::update(cx, |theme| {
        theme.font_size = px(16.0 * s);
    });
}

/// Applies LeCam's studio themes:
/// - **Dark mode**: Pure neutral black/charcoal base from GPUI Kit with warm `#E9C16C` champagne
///   gold accents adjusted for dark surfaces (zero blue/violet tint).
/// - **Light mode**: Soft warm off-white surfaces (`#F6F3EC` / `#EEE9DF`) with `#E9C16C` gold
///   accents and high-contrast `#1A1610` ink.
pub fn apply_studio_theme(dark_mode: bool, window: Option<&mut Window>, cx: &mut App) {
    Theme::change(
        if dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        window,
        cx,
    );

    if dark_mode {
        Theme::update(cx, |theme| {
            let c = &mut theme.colors;

            // Keep GPUI Kit's pure neutral black/charcoal surfaces; accent with #E9C16C gold
            let gold: Hsla = rgb(0xe9c16c).into();
            let gold_hover: Hsla = rgb(0xf1cf85).into();
            let gold_active: Hsla = rgb(0xd4aa52).into();
            let on_gold: Hsla = rgb(0x14110c).into();

            c.primary = gold;
            c.primary_hover = gold_hover;
            c.primary_active = gold_active;
            c.primary_foreground = on_gold;

            c.button_primary = gold;
            c.button_primary_hover = gold_hover;
            c.button_primary_active = gold_active;
            c.button_primary_foreground = on_gold;

            c.sidebar_primary = gold;
            c.sidebar_primary_foreground = on_gold;

            c.slider_bar = gold;
            c.ring = gold;
            c.link = gold;
            c.link_hover = gold_hover;
            c.link_active = gold_active;
            c.info = gold;
            c.selection = gold.opacity(0.26);
        });
        return;
    }

    Theme::update(cx, |theme| {
        let c = &mut theme.colors;

        // Soft warm off-white surfaces — zero pure-#FFFFFF glare, zero blue/violet
        let canvas: Hsla = rgb(0xf6f3ec).into();
        let shell: Hsla = rgb(0xeee9df).into();
        let elevated: Hsla = rgb(0xfaf8f3).into();
        let recessed: Hsla = rgb(0xe4ddd0).into();
        let hover_bg: Hsla = rgb(0xdbd2c2).into();
        let active_bg: Hsla = rgb(0xcfc4b1).into();
        let line: Hsla = rgb(0xd1c7b6).into();
        let ink: Hsla = rgb(0x1b1712).into();
        let ink_muted: Hsla = rgb(0x625849).into();

        // Warm #E9C16C champagne-gold accent with crisp #1A1610 ink (10.1:1 contrast)
        let primary: Hsla = rgb(0xe9c16c).into();
        let primary_hover: Hsla = rgb(0xdfb355).into();
        let primary_active: Hsla = rgb(0xcfa03e).into();
        let on_primary: Hsla = rgb(0x1a1610).into();
        let link_gold: Hsla = rgb(0x8e6818).into();

        let danger: Hsla = rgb(0xc4372c).into();
        let danger_hover: Hsla = rgb(0xab2d23).into();
        let danger_active: Hsla = rgb(0x91241b).into();
        let on_danger: Hsla = rgb(0xfff9f5).into();

        let success: Hsla = rgb(0x2d7a48).into();
        let warning: Hsla = rgb(0xb07314).into();

        c.background = canvas;
        c.foreground = ink;
        c.muted = recessed;
        c.muted_foreground = ink_muted;
        c.border = line;
        c.input = line;
        c.ring = primary_active;

        c.sidebar = shell;
        c.sidebar_foreground = ink;
        c.sidebar_border = line;
        c.sidebar_accent = hover_bg;
        c.sidebar_accent_foreground = ink;
        c.sidebar_primary = primary;
        c.sidebar_primary_foreground = on_primary;

        c.title_bar = shell;
        c.title_bar_border = line;
        c.status_bar = shell;
        c.status_bar_border = line;

        c.group_box = canvas;
        c.group_box_foreground = ink;
        c.accordion = canvas;
        c.list = canvas;
        c.list_hover = hover_bg;
        c.list_active = active_bg;
        c.popover = elevated;
        c.popover_foreground = ink;

        c.accent = hover_bg;
        c.accent_foreground = ink;
        c.secondary = recessed;
        c.secondary_hover = hover_bg;
        c.secondary_active = active_bg;
        c.secondary_foreground = ink;

        c.button = elevated;
        c.button_hover = hover_bg;
        c.button_active = active_bg;
        c.button_foreground = ink;
        c.button_secondary = recessed;
        c.button_secondary_hover = hover_bg;
        c.button_secondary_active = active_bg;
        c.button_secondary_foreground = ink;

        c.primary = primary;
        c.primary_hover = primary_hover;
        c.primary_active = primary_active;
        c.primary_foreground = on_primary;
        c.button_primary = primary;
        c.button_primary_hover = primary_hover;
        c.button_primary_active = primary_active;
        c.button_primary_foreground = on_primary;

        c.danger = danger;
        c.danger_hover = danger_hover;
        c.danger_active = danger_active;
        c.danger_foreground = on_danger;
        c.button_danger = danger;
        c.button_danger_hover = danger_hover;
        c.button_danger_active = danger_active;
        c.button_danger_foreground = on_danger;

        c.success = success;
        c.warning = warning;
        c.info = link_gold;
        c.link = link_gold;
        c.link_hover = ink;
        c.link_active = ink;
        c.selection = primary.opacity(0.35);

        c.tab_bar = recessed;
        c.tab_bar_segmented = recessed;
        c.tab = gpui_kit::transparent_black();
        c.tab_foreground = ink_muted;
        c.tab_active = elevated;
        c.tab_active_foreground = ink;

        c.slider_bar = primary;
        c.slider_thumb = elevated;
        c.switch = active_bg;
        c.switch_thumb = elevated;
        c.scrollbar = shell;
        c.scrollbar_thumb = hover_bg;
        c.scrollbar_thumb_hover = ink_muted;
    });
}
