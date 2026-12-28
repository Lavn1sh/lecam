use gpui_kit::{
    component::theme::{Theme, ThemeMode},
    *,
};

/// Applies LeCam's studio themes:
/// - **Dark mode**: Restores GPUI Kit's original neutral black/zinc dark theme with zero blue tint.
/// - **Light mode**: Soft warm off-white surfaces (`#F5F2EB` / `#ECE7DD`) paired with warm
///   amber/rust accents (`#B8501A`) — no pure `#FFFFFF` glare and no blue or violet shades.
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
        // Keep the original default neutral black dark theme untouched.
        return;
    }

    Theme::update(cx, |theme| {
        let c = &mut theme.colors;

        // Warm off-white & amber/rust palette — zero pure white, zero blue/violet
        let canvas: Hsla = rgb(0xf5f2eb).into();
        let shell: Hsla = rgb(0xece7dd).into();
        let elevated: Hsla = rgb(0xfaf8f4).into();
        let recessed: Hsla = rgb(0xe2dbd0).into();
        let hover_bg: Hsla = rgb(0xd8cfc1).into();
        let active_bg: Hsla = rgb(0xccc1b0).into();
        let line: Hsla = rgb(0xcfc5b5).into();
        let ink: Hsla = rgb(0x231e1a).into();
        let ink_muted: Hsla = rgb(0x61564c).into();

        // Warm rust / burnt amber accent
        let primary: Hsla = rgb(0xb8501a).into();
        let primary_hover: Hsla = rgb(0xa14415).into();
        let primary_active: Hsla = rgb(0x8a3910).into();
        let on_primary: Hsla = rgb(0xfaf8f4).into();

        let danger: Hsla = rgb(0xc2352b).into();
        let danger_hover: Hsla = rgb(0xa92b22).into();
        let danger_active: Hsla = rgb(0x8f231b).into();
        let on_danger: Hsla = rgb(0xfff8f5).into();

        let success: Hsla = rgb(0x2f7a4a).into();
        let warning: Hsla = rgb(0xb86b14).into();

        c.background = canvas;
        c.foreground = ink;
        c.muted = recessed;
        c.muted_foreground = ink_muted;
        c.border = line;
        c.input = line;
        c.ring = primary;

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
        c.info = primary;
        c.link = primary;
        c.link_hover = primary_hover;
        c.link_active = primary_active;
        c.selection = primary.opacity(0.22);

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
