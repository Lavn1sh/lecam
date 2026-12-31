use std::sync::{Arc, OnceLock};

use gpui_kit::{
    component::theme::{Theme, ThemeMode},
    *,
};
use lecam_config::{ColorSchemeId, CustomPaletteColors, CustomThemeFile, parse_hex_rgb};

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

#[derive(Clone, Copy, Debug)]
pub struct StudioPalette {
    pub canvas: u32,
    pub shell: u32,
    pub elevated: u32,
    pub recessed: u32,
    pub border: u32,
    pub ink: u32,
    pub ink_muted: u32,
    pub primary: u32,
    pub on_primary: u32,
    pub danger: u32,
    pub success: u32,
    pub warning: u32,
}

/// Preview swatch triple `(background, surface, primary)` for UI theme cards.
pub fn scheme_preview_swatches(
    scheme: ColorSchemeId,
    dark_mode: bool,
    custom: Option<&CustomThemeFile>,
) -> (u32, u32, u32) {
    let p = resolve_palette(scheme, dark_mode, custom);
    (p.canvas, p.shell, p.primary)
}

/// Formats a `StudioPalette` pair (dark + light) as a clean, editable `~/.config/lecam/theme.toml`.
pub fn export_scheme_as_toml(scheme: ColorSchemeId, custom: Option<&CustomThemeFile>) -> String {
    let dark = resolve_palette(scheme, true, custom);
    let light = resolve_palette(scheme, false, custom);
    let fmt = |c: u32| format!("#{c:06x}");
    let title = format!("{} (Custom)", scheme.label());
    format!(
        r##"# LeCam Custom Color Scheme (exported from {})
# Edit any hex color below and save — LeCam reloads this file automatically!
# Compatible with Matugen, Noctalia, Pywal, or hand-edited palettes.
name = "{title}"

[dark]
background = "{}"
surface = "{}"
elevated = "{}"
muted = "{}"
border = "{}"
foreground = "{}"
muted_foreground = "{}"
primary = "{}"
primary_foreground = "{}"
danger = "{}"
success = "{}"
warning = "{}"

[light]
background = "{}"
surface = "{}"
elevated = "{}"
muted = "{}"
border = "{}"
foreground = "{}"
muted_foreground = "{}"
primary = "{}"
primary_foreground = "{}"
danger = "{}"
success = "{}"
warning = "{}"
"##,
        scheme.label(),
        fmt(dark.canvas),
        fmt(dark.shell),
        fmt(dark.elevated),
        fmt(dark.recessed),
        fmt(dark.border),
        fmt(dark.ink),
        fmt(dark.ink_muted),
        fmt(dark.primary),
        fmt(dark.on_primary),
        fmt(dark.danger),
        fmt(dark.success),
        fmt(dark.warning),
        fmt(light.canvas),
        fmt(light.shell),
        fmt(light.elevated),
        fmt(light.recessed),
        fmt(light.border),
        fmt(light.ink),
        fmt(light.ink_muted),
        fmt(light.primary),
        fmt(light.on_primary),
        fmt(light.danger),
        fmt(light.success),
        fmt(light.warning),
    )
}

pub fn resolve_palette(
    scheme: ColorSchemeId,
    dark_mode: bool,
    custom: Option<&CustomThemeFile>,
) -> StudioPalette {
    match scheme {
        ColorSchemeId::LecamGold => builtin_palette(ColorSchemeId::LecamGold, dark_mode),
        ColorSchemeId::Custom => {
            let base = builtin_palette(ColorSchemeId::LecamGold, dark_mode);
            match custom {
                Some(file) => apply_custom_overrides(base, file, dark_mode),
                None => base,
            }
        }
        other => builtin_palette(other, dark_mode),
    }
}

fn builtin_palette(scheme: ColorSchemeId, dark: bool) -> StudioPalette {
    match (scheme, dark) {
        // 1. LeCam Gold (Default — pure neutral black Dark / warm off-white Light + #E9C16C)
        (ColorSchemeId::LecamGold | ColorSchemeId::Custom, true) => StudioPalette {
            canvas: 0x0f0f0f,
            shell: 0x161616,
            elevated: 0x1c1c1c,
            recessed: 0x242424,
            border: 0x2e2e2e,
            ink: 0xf5f5f4,
            ink_muted: 0xa1a1aa,
            primary: 0xe9c16c,
            on_primary: 0x14110c,
            danger: 0xe05d44,
            success: 0x4ade80,
            warning: 0xf59e0b,
        },
        (ColorSchemeId::LecamGold | ColorSchemeId::Custom, false) => StudioPalette {
            canvas: 0xf6f3ec,
            shell: 0xeee9df,
            elevated: 0xfaf8f3,
            recessed: 0xe4ddd0,
            border: 0xd1c7b6,
            ink: 0x1b1712,
            ink_muted: 0x625849,
            primary: 0xe9c16c,
            on_primary: 0x1a1610,
            danger: 0xc4372c,
            success: 0x2d7a48,
            warning: 0xb07314,
        },

        // 2. Catppuccin (Mocha Dark / Latte Light)
        (ColorSchemeId::Catppuccin, true) => StudioPalette {
            canvas: 0x1e1e2e,
            shell: 0x181825,
            elevated: 0x262637,
            recessed: 0x313244,
            border: 0x45475a,
            ink: 0xcdd6f4,
            ink_muted: 0xa6adc8,
            primary: 0xcba6f7,
            on_primary: 0x11111b,
            danger: 0xf38ba8,
            success: 0xa6e3a1,
            warning: 0xf9e2af,
        },
        (ColorSchemeId::Catppuccin, false) => StudioPalette {
            canvas: 0xeff1f5,
            shell: 0xe6e9ef,
            elevated: 0xf8f9fc,
            recessed: 0xdce0e8,
            border: 0xbcc0cc,
            ink: 0x4c4f69,
            ink_muted: 0x6c6f85,
            primary: 0x8839ef,
            on_primary: 0xffffff,
            danger: 0xd20f39,
            success: 0x40a02b,
            warning: 0xdf8e1d,
        },

        // 3. Gruvbox (Dark Hard / Light)
        (ColorSchemeId::Gruvbox, true) => StudioPalette {
            canvas: 0x1d2021,
            shell: 0x282828,
            elevated: 0x32302f,
            recessed: 0x3c3836,
            border: 0x504945,
            ink: 0xebdbb2,
            ink_muted: 0xbdae93,
            primary: 0xfabd2f,
            on_primary: 0x1d2021,
            danger: 0xfb4934,
            success: 0xb8bb26,
            warning: 0xfe8019,
        },
        (ColorSchemeId::Gruvbox, false) => StudioPalette {
            canvas: 0xfbf1c7,
            shell: 0xf2e5bc,
            elevated: 0xfdf6d9,
            recessed: 0xebdbb2,
            border: 0xd5c4a1,
            ink: 0x3c3836,
            ink_muted: 0x665c54,
            primary: 0xd79921,
            on_primary: 0x1d2021,
            danger: 0xcc241d,
            success: 0x79740e,
            warning: 0xd65d0e,
        },

        // 4. Tokyo Night (Night Dark / Day Light)
        (ColorSchemeId::TokyoNight, true) => StudioPalette {
            canvas: 0x1a1b26,
            shell: 0x16161e,
            elevated: 0x24283b,
            recessed: 0x292e42,
            border: 0x3b4261,
            ink: 0xc0caf5,
            ink_muted: 0x828bb8,
            primary: 0x7aa2f7,
            on_primary: 0x15161e,
            danger: 0xf7768e,
            success: 0x9ece6a,
            warning: 0xe0af68,
        },
        (ColorSchemeId::TokyoNight, false) => StudioPalette {
            canvas: 0xe6e7ed,
            shell: 0xd9dbe3,
            elevated: 0xf2f3f7,
            recessed: 0xcfd2dc,
            border: 0xb4b8c8,
            ink: 0x24283b,
            ink_muted: 0x565f89,
            primary: 0x2e7de9,
            on_primary: 0xffffff,
            danger: 0xf52a65,
            success: 0x587539,
            warning: 0x8c6c3e,
        },

        // 5. Nord (Polar Night Dark / Snow Storm Light)
        (ColorSchemeId::Nord, true) => StudioPalette {
            canvas: 0x2e3440,
            shell: 0x272c36,
            elevated: 0x3b4252,
            recessed: 0x434c5e,
            border: 0x4c566a,
            ink: 0xeceff4,
            ink_muted: 0xd8dee9,
            primary: 0x88c0d0,
            on_primary: 0x242933,
            danger: 0xbf616a,
            success: 0xa3be8c,
            warning: 0xebcb8b,
        },
        (ColorSchemeId::Nord, false) => StudioPalette {
            canvas: 0xeceff4,
            shell: 0xe5e9f0,
            elevated: 0xf7f9fc,
            recessed: 0xd8dee9,
            border: 0xc2cad8,
            ink: 0x2e3440,
            ink_muted: 0x4c566a,
            primary: 0x5e81ac,
            on_primary: 0xffffff,
            danger: 0xbf616a,
            success: 0x5a7f4c,
            warning: 0xb07c24,
        },

        // 6. Rosé Pine (Main Dark / Dawn Light)
        (ColorSchemeId::RosePine, true) => StudioPalette {
            canvas: 0x191724,
            shell: 0x1f1d2e,
            elevated: 0x26233a,
            recessed: 0x2d2a42,
            border: 0x403d52,
            ink: 0xe0def4,
            ink_muted: 0x908caa,
            primary: 0xebbcba,
            on_primary: 0x191724,
            danger: 0xeb6f92,
            success: 0x9ccfd8,
            warning: 0xf6c177,
        },
        (ColorSchemeId::RosePine, false) => StudioPalette {
            canvas: 0xfaf4ed,
            shell: 0xf2e9e1,
            elevated: 0xfffaf3,
            recessed: 0xe8dfd7,
            border: 0xd8d0cc,
            ink: 0x575279,
            ink_muted: 0x797593,
            primary: 0xd7827e,
            on_primary: 0xfffaf3,
            danger: 0xb4637a,
            success: 0x286983,
            warning: 0xc97b1c,
        },

        // 7. Everforest (Dark Hard / Light Soft)
        (ColorSchemeId::Everforest, true) => StudioPalette {
            canvas: 0x272e33,
            shell: 0x1e2326,
            elevated: 0x2e383c,
            recessed: 0x374145,
            border: 0x495156,
            ink: 0xd3c6aa,
            ink_muted: 0x9da9a0,
            primary: 0xa7c080,
            on_primary: 0x1e2326,
            danger: 0xe67e80,
            success: 0x83c092,
            warning: 0xdbbc7f,
        },
        (ColorSchemeId::Everforest, false) => StudioPalette {
            canvas: 0xfdf6e3,
            shell: 0xf4f0d9,
            elevated: 0xfffbef,
            recessed: 0xeae4ca,
            border: 0xd5cfb3,
            ink: 0x4c5860,
            ink_muted: 0x7a887d,
            primary: 0x8da101,
            on_primary: 0xffffff,
            danger: 0xe04845,
            success: 0x35a77c,
            warning: 0xc28600,
        },

        // 8. Kanagawa (Wave Dark / Lotus Light)
        (ColorSchemeId::Kanagawa, true) => StudioPalette {
            canvas: 0x1f1f28,
            shell: 0x16161d,
            elevated: 0x2a2a37,
            recessed: 0x363646,
            border: 0x54546d,
            ink: 0xdcd7ba,
            ink_muted: 0xa6a69c,
            primary: 0x7e9cd8,
            on_primary: 0x16161d,
            danger: 0xe46876,
            success: 0x98bb6c,
            warning: 0xdca561,
        },
        (ColorSchemeId::Kanagawa, false) => StudioPalette {
            canvas: 0xf2ecbc,
            shell: 0xe7dba0,
            elevated: 0xf9f4d4,
            recessed: 0xe2d8a6,
            border: 0xc9be8a,
            ink: 0x434354,
            ink_muted: 0x6c695d,
            primary: 0x4d699b,
            on_primary: 0xf9f4d4,
            danger: 0xc84053,
            success: 0x6f894e,
            warning: 0xb86200,
        },

        // 9. Solarized (Dark / Light)
        (ColorSchemeId::Solarized, true) => StudioPalette {
            canvas: 0x002b36,
            shell: 0x00212b,
            elevated: 0x073642,
            recessed: 0x0d424f,
            border: 0x1c5664,
            ink: 0xeee8d5,
            ink_muted: 0x93a1a1,
            primary: 0x2aa198,
            on_primary: 0x00212b,
            danger: 0xdc322f,
            success: 0x859900,
            warning: 0xb58900,
        },
        (ColorSchemeId::Solarized, false) => StudioPalette {
            canvas: 0xfdf6e3,
            shell: 0xeee8d5,
            elevated: 0xfffdf5,
            recessed: 0xe6dfc9,
            border: 0xcfc7b0,
            ink: 0x073642,
            ink_muted: 0x586e75,
            primary: 0x268bd2,
            on_primary: 0xffffff,
            danger: 0xdc322f,
            success: 0x738500,
            warning: 0xb58900,
        },
    }
}

fn apply_custom_overrides(
    mut p: StudioPalette,
    file: &CustomThemeFile,
    dark_mode: bool,
) -> StudioPalette {
    let mode_sec = if dark_mode {
        file.dark.as_ref()
    } else {
        file.light.as_ref()
    };
    let pick = |f: fn(&CustomPaletteColors) -> &Option<String>| -> Option<u32> {
        mode_sec
            .and_then(|s| f(s).as_deref())
            .or_else(|| f(&file.base).as_deref())
            .and_then(parse_hex_rgb)
    };

    if let Some(v) = pick(|c| &c.background) {
        p.canvas = v;
        // Derive surface / elevated / recessed / border gracefully if omitted in minimal templates
        p.shell = mix_rgb(v, if dark_mode { 0xffffff } else { 0x000000 }, 0.04);
        p.elevated = mix_rgb(v, 0xffffff, if dark_mode { 0.08 } else { 0.45 });
        p.recessed = mix_rgb(v, if dark_mode { 0xffffff } else { 0x000000 }, 0.10);
        p.border = mix_rgb(v, if dark_mode { 0xffffff } else { 0x000000 }, 0.18);
    }
    if let Some(v) = pick(|c| &c.surface) {
        p.shell = v;
    }
    if let Some(v) = pick(|c| &c.elevated) {
        p.elevated = v;
    }
    if let Some(v) = pick(|c| &c.muted) {
        p.recessed = v;
    }
    if let Some(v) = pick(|c| &c.border) {
        p.border = v;
    }
    if let Some(v) = pick(|c| &c.foreground) {
        p.ink = v;
        p.ink_muted = mix_rgb(v, p.canvas, 0.36);
    }
    if let Some(v) = pick(|c| &c.muted_foreground) {
        p.ink_muted = v;
    }
    if let Some(v) = pick(|c| &c.primary) {
        p.primary = v;
        p.on_primary = auto_contrast_ink(v);
    }
    if let Some(v) = pick(|c| &c.primary_foreground) {
        p.on_primary = v;
    }
    if let Some(v) = pick(|c| &c.danger) {
        p.danger = v;
    }
    if let Some(v) = pick(|c| &c.success) {
        p.success = v;
    }
    if let Some(v) = pick(|c| &c.warning) {
        p.warning = v;
    }
    p
}

fn mix_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let r = (((a >> 16) & 0xff) as f32 * inv + ((b >> 16) & 0xff) as f32 * t).round() as u32;
    let g = (((a >> 8) & 0xff) as f32 * inv + ((b >> 8) & 0xff) as f32 * t).round() as u32;
    let bl = ((a & 0xff) as f32 * inv + (b & 0xff) as f32 * t).round() as u32;
    ((r & 0xff) << 16) | ((g & 0xff) << 8) | (bl & 0xff)
}

fn auto_contrast_ink(bg: u32) -> u32 {
    let r = ((bg >> 16) & 0xff) as f32 / 255.0;
    let g = ((bg >> 8) & 0xff) as f32 / 255.0;
    let b = (bg & 0xff) as f32 / 255.0;
    let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if luma > 0.54 { 0x141210 } else { 0xfafaf9 }
}

/// Applies LeCam's active color scheme & Dark/Light mode to GPUI Kit's `Theme`.
/// Preserves LeCam Gold's exact classic dark/light styling while supporting all built-in
/// community schemes (Catppuccin, Gruvbox, Tokyo Night, Nord, Rosé Pine, Everforest, Kanagawa,
/// Solarized) and live-reloaded custom `theme.toml` files (Matugen / Noctalia / Pywal).
pub fn apply_studio_theme(
    dark_mode: bool,
    scheme: ColorSchemeId,
    custom: Option<&CustomThemeFile>,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    Theme::change(
        if dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        window,
        cx,
    );

    // Classic LeCam Gold Dark preserves GPUI Kit's pure neutral black/charcoal base with #E9C16C
    if dark_mode && scheme == ColorSchemeId::LecamGold {
        Theme::update(cx, |theme| {
            let c = &mut theme.colors;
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

    let p = resolve_palette(scheme, dark_mode, custom);
    let hover_mix_target = if dark_mode { 0xffffff } else { 0x000000 };
    let hover_bg: Hsla = rgb(mix_rgb(p.recessed, hover_mix_target, 0.08)).into();
    let active_bg: Hsla = rgb(mix_rgb(p.recessed, hover_mix_target, 0.16)).into();
    let primary_hover: Hsla = rgb(mix_rgb(
        p.primary,
        if dark_mode { 0xffffff } else { 0x000000 },
        0.10,
    ))
    .into();
    let primary_active: Hsla = rgb(mix_rgb(p.primary, 0x000000, 0.16)).into();
    let danger_hover: Hsla = rgb(mix_rgb(p.danger, 0x000000, 0.10)).into();
    let danger_active: Hsla = rgb(mix_rgb(p.danger, 0x000000, 0.20)).into();
    let on_danger: Hsla = rgb(auto_contrast_ink(p.danger)).into();
    let link_color: Hsla = if !dark_mode && scheme == ColorSchemeId::LecamGold {
        rgb(0x8e6818).into()
    } else {
        rgb(p.primary).into()
    };

    let canvas: Hsla = rgb(p.canvas).into();
    let shell: Hsla = rgb(p.shell).into();
    let elevated: Hsla = rgb(p.elevated).into();
    let recessed: Hsla = rgb(p.recessed).into();
    let line: Hsla = rgb(p.border).into();
    let ink: Hsla = rgb(p.ink).into();
    let ink_muted: Hsla = rgb(p.ink_muted).into();
    let primary: Hsla = rgb(p.primary).into();
    let on_primary: Hsla = rgb(p.on_primary).into();
    let danger: Hsla = rgb(p.danger).into();
    let success: Hsla = rgb(p.success).into();
    let warning: Hsla = rgb(p.warning).into();

    Theme::update(cx, |theme| {
        let c = &mut theme.colors;

        c.background = canvas;
        c.foreground = ink;
        c.muted = recessed;
        c.muted_foreground = ink_muted;
        c.border = line;
        c.input = line;
        c.ring = if dark_mode { primary } else { primary_active };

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
        c.info = link_color;
        c.link = link_color;
        c.link_hover = primary_hover;
        c.link_active = primary_active;
        c.selection = primary.opacity(if dark_mode { 0.28 } else { 0.32 });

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

fn unpack_rgb(hex: u32) -> [f32; 3] {
    [
        ((hex >> 16) & 0xFF) as f32,
        ((hex >> 8) & 0xFF) as f32,
        (hex & 0xFF) as f32,
    ]
}

fn tint_logo_rgba(
    src: &image::RgbaImage,
    bg_hex: u32,
    primary_hex: u32,
    dark_mode: bool,
) -> image::RgbaImage {
    let bg = unpack_rgb(bg_hex);
    let pri = unpack_rgb(primary_hex);
    // Subtle sheen highlight on the brightest aperture blade pixels
    let hi_target = if dark_mode {
        [
            pri[0] + (255.0 - pri[0]) * 0.28,
            pri[1] + (255.0 - pri[1]) * 0.28,
            pri[2] + (255.0 - pri[2]) * 0.28,
        ]
    } else {
        [pri[0] * 0.84, pri[1] * 0.84, pri[2] * 0.84]
    };

    let mut out = image::RgbaImage::new(src.width(), src.height());
    for (x, y, px) in src.enumerate_pixels() {
        let [r, g, b, a] = px.0;
        let lum = (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) / 255.0;
        // Original mark is warm gold on near-black (#050505); extract smooth coverage + blade sheen
        let cov = ((lum - 0.04) / 0.68).clamp(0.0, 1.0);
        let sheen = ((lum - 0.72) / 0.22).clamp(0.0, 1.0);
        let mark = [
            pri[0] + (hi_target[0] - pri[0]) * sheen,
            pri[1] + (hi_target[1] - pri[1]) * sheen,
            pri[2] + (hi_target[2] - pri[2]) * sheen,
        ];
        let out_r = (bg[0] + (mark[0] - bg[0]) * cov).round().clamp(0.0, 255.0) as u8;
        let out_g = (bg[1] + (mark[1] - bg[1]) * cov).round().clamp(0.0, 255.0) as u8;
        let out_b = (bg[2] + (mark[2] - bg[2]) * cov).round().clamp(0.0, 255.0) as u8;
        out.put_pixel(x, y, image::Rgba([out_r, out_g, out_b, a]));
    }
    out
}

/// Re-tints the embedded LeCam aperture logo mark to match the active color scheme and
/// Dark/Light mode (including live Matugen / Noctalia `theme.toml` custom palettes).
pub fn build_themed_logo_image(
    base_png: &[u8],
    scheme: ColorSchemeId,
    dark_mode: bool,
    custom: Option<&CustomThemeFile>,
) -> Arc<Image> {
    static BASE_DECODED: OnceLock<Option<image::RgbaImage>> = OnceLock::new();
    let decoded = BASE_DECODED.get_or_init(|| {
        image::load_from_memory(base_png)
            .ok()
            .map(|img| img.to_rgba8())
    });

    let Some(src) = decoded.as_ref() else {
        return Arc::new(Image::from_bytes(ImageFormat::Png, base_png.to_vec()));
    };

    let pal = resolve_palette(scheme, dark_mode, custom);
    let tile_bg = if dark_mode { pal.canvas } else { pal.recessed };
    let tinted = tint_logo_rgba(src, tile_bg, pal.primary, dark_mode);

    let mut png_bytes = Vec::with_capacity(base_png.len());
    let mut cursor = std::io::Cursor::new(&mut png_bytes);
    if tinted
        .write_to(&mut cursor, image::ImageFormat::Png)
        .is_ok()
    {
        Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes))
    } else {
        Arc::new(Image::from_bytes(ImageFormat::Png, base_png.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn themed_logo_recolors_mark_to_active_scheme_primary() {
        // 2x1 synthetic image: left pixel = black background, right pixel = bright gold mark
        let mut src = image::RgbaImage::new(2, 1);
        src.put_pixel(0, 0, image::Rgba([5, 5, 5, 255]));
        src.put_pixel(1, 0, image::Rgba([233, 193, 108, 255]));

        let tokyo = resolve_palette(ColorSchemeId::TokyoNight, true, None);
        let tinted = tint_logo_rgba(&src, tokyo.canvas, tokyo.primary, true);

        let bg_px = tinted.get_pixel(0, 0).0;
        let mark_px = tinted.get_pixel(1, 0).0;
        // Tokyo Night primary (#7aa2f7) is distinctly blue-dominant (B > R)
        assert!(
            mark_px[2] > mark_px[0] + 60,
            "expected Tokyo Night logo mark to be blue-tinted, got {mark_px:?}"
        );
        // Background should stay dark near Tokyo Night canvas (#1a1b26)
        assert!(
            bg_px[0] < 40 && bg_px[1] < 40 && bg_px[2] < 50,
            "expected dark Tokyo Night tile background, got {bg_px:?}"
        );
    }
}
