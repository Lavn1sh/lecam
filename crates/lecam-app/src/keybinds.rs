//! Dynamic customizable keyboard shortcuts for LeCam.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::*;
use lecam_config::CustomShortcut;

use crate::app::{
    CloseOverlayAction, GalleryNextAction, GalleryPrevAction, OpenColorSchemesAction,
    OpenSearchAction, OpenSettingsAction, QuitAction, TakeSnapshotAction, ToggleCompactAction,
    ToggleGalleryAction, ToggleHudAction, ToggleMirrorAction, ToggleRecordAction,
    ToggleSplitCompareAction, ToggleThemeAction, ToggleVcamAction,
};

/// Snapshot of GPUI Kit's internal keybindings captured right after `gpui_kit::init(cx)`
/// so LeCam can dynamically rebind its own shortcuts without losing text-input or scroll bindings.
pub struct BaseKeyBindings(pub Vec<KeyBinding>);

impl Global for BaseKeyBindings {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutCategory {
    Capture,
    View,
    Navigation,
}

impl ShortcutCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Capture => "Capture & Virtual Camera",
            Self::View => "Preview & Overlays",
            Self::Navigation => "Navigation & Studio",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ShortcutMeta {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub category: ShortcutCategory,
    pub default_key: &'static str,
    pub context: Option<&'static str>,
}

/// Camera / preview / capture shortcuts only fire on the live camera screen (never in Settings,
/// Gallery, Phone modal, Search palette, text inputs, or while recording a new keybind).
const CAMERA_CTX: Option<&str> =
    Some("LeCamCameraView && !LeCamTextInput && !LeCamShortcutCapture");
/// Gallery open/close shortcut works from the live camera screen or inside Gallery, never in modals.
const GALLERY_TOGGLE_CTX: Option<&str> =
    Some("(LeCamCameraView || LeCamGallery) && !LeCamTextInput && !LeCamShortcutCapture");
/// Gallery previous/next stepping only works while viewing the Gallery.
const GALLERY_NAV_CTX: Option<&str> =
    Some("LeCamGallery && !LeCamTextInput && !LeCamShortcutCapture");
/// Global app shortcuts (`Ctrl+K`, `Ctrl+,`, `Ctrl+Q`) work anywhere except during shortcut capture.
const GLOBAL_CTX: Option<&str> = Some("LeCamRoot && !LeCamShortcutCapture");

pub const SHORTCUT_ACTIONS: &[ShortcutMeta] = &[
    ShortcutMeta {
        id: "snapshot",
        label: "Take Snapshot",
        description: "Capture a still photo (or start self-timer / burst)",
        category: ShortcutCategory::Capture,
        default_key: "space",
        context: CAMERA_CTX,
    },
    ShortcutMeta {
        id: "record",
        label: "Start / Stop Recording",
        description: "Toggle video recording to your Videos folder",
        category: ShortcutCategory::Capture,
        default_key: "r",
        context: CAMERA_CTX,
    },
    ShortcutMeta {
        id: "vcam",
        label: "Toggle Virtual Camera",
        description: "Start or stop PipeWire / V4L2 virtual camera output",
        category: ShortcutCategory::Capture,
        default_key: "v",
        context: CAMERA_CTX,
    },
    ShortcutMeta {
        id: "mirror",
        label: "Mirror Horizontal",
        description: "Flip the video feed left-to-right",
        category: ShortcutCategory::View,
        default_key: "m",
        context: CAMERA_CTX,
    },
    ShortcutMeta {
        id: "split_compare",
        label: "A/B Split Compare",
        description: "Show draggable divider comparing Original vs Effects",
        category: ShortcutCategory::View,
        default_key: "b",
        context: CAMERA_CTX,
    },
    ShortcutMeta {
        id: "compact",
        label: "Focus Mode",
        description: "Hide top bar, status bar, and inspector panel",
        category: ShortcutCategory::View,
        default_key: "f",
        context: CAMERA_CTX,
    },
    ShortcutMeta {
        id: "hud",
        label: "Performance Overlay",
        description: "Toggle live FPS, latency, and GPU timing badge",
        category: ShortcutCategory::View,
        default_key: "h",
        context: CAMERA_CTX,
    },
    ShortcutMeta {
        id: "search",
        label: "Quick Search",
        description: "Search effects, settings, controls, presets, and actions",
        category: ShortcutCategory::Navigation,
        #[cfg(target_os = "macos")]
        default_key: "cmd-k",
        #[cfg(not(target_os = "macos"))]
        default_key: "ctrl-k",
        context: GLOBAL_CTX,
    },
    ShortcutMeta {
        id: "settings",
        label: "Studio Settings & Shortcuts",
        description: "Open General, Shortcuts, Remote IPC, and Diagnostics",
        category: ShortcutCategory::Navigation,
        #[cfg(target_os = "macos")]
        default_key: "cmd-,",
        #[cfg(not(target_os = "macos"))]
        default_key: "ctrl-,",
        context: GLOBAL_CTX,
    },
    ShortcutMeta {
        id: "gallery",
        label: "Captures Gallery",
        description: "Open or close the recent snapshots and videos lightbox",
        category: ShortcutCategory::Navigation,
        default_key: "g",
        context: GALLERY_TOGGLE_CTX,
    },
    ShortcutMeta {
        id: "gallery_prev",
        label: "Previous Capture",
        description: "Step to the previous photo in the gallery",
        category: ShortcutCategory::Navigation,
        default_key: "left",
        context: GALLERY_NAV_CTX,
    },
    ShortcutMeta {
        id: "gallery_next",
        label: "Next Capture",
        description: "Step to the next photo in the gallery",
        category: ShortcutCategory::Navigation,
        default_key: "right",
        context: GALLERY_NAV_CTX,
    },
    ShortcutMeta {
        id: "toggle_theme",
        label: "Toggle Dark / Light Mode",
        description: "Switch between Dark and Light variants of the active color scheme",
        category: ShortcutCategory::Navigation,
        default_key: "alt-t",
        context: GLOBAL_CTX,
    },
    ShortcutMeta {
        id: "color_schemes",
        label: "Color Schemes & Custom Theme",
        description: "Open the Color Schemes picker and theme.toml custom theme controls",
        category: ShortcutCategory::Navigation,
        default_key: "alt-c",
        context: GLOBAL_CTX,
    },
    ShortcutMeta {
        id: "quit",
        label: "Quit LeCam",
        description: "Save preferences and exit immediately",
        category: ShortcutCategory::Navigation,
        #[cfg(target_os = "macos")]
        default_key: "cmd-q",
        #[cfg(not(target_os = "macos"))]
        default_key: "ctrl-q",
        context: GLOBAL_CTX,
    },
];

fn boxed_action_for_id(id: &str) -> Option<Box<dyn Action>> {
    Some(match id {
        "snapshot" => Box::new(TakeSnapshotAction),
        "record" => Box::new(ToggleRecordAction),
        "vcam" => Box::new(ToggleVcamAction),
        "mirror" => Box::new(ToggleMirrorAction),
        "split_compare" => Box::new(ToggleSplitCompareAction),
        "compact" => Box::new(ToggleCompactAction),
        "hud" => Box::new(ToggleHudAction),
        "search" => Box::new(OpenSearchAction),
        "settings" => Box::new(OpenSettingsAction),
        "gallery" => Box::new(ToggleGalleryAction),
        "gallery_prev" => Box::new(GalleryPrevAction),
        "gallery_next" => Box::new(GalleryNextAction),
        "toggle_theme" => Box::new(ToggleThemeAction),
        "color_schemes" => Box::new(OpenColorSchemesAction),
        "quit" => Box::new(QuitAction),
        _ => return None,
    })
}

/// Captures GPUI Kit's built-in keybindings into a global so LeCam can rebuild its own bindings
/// live without losing text-input editing or component navigation bindings.
pub fn snapshot_base_keybindings(cx: &mut App) {
    let base: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
    cx.set_global(BaseKeyBindings(base));
}

/// Applies LeCam's resolved keybinding map live to the GPUI keymap, preserving GPUI Kit's
/// built-in bindings and keeping `Escape` always bound to `CloseOverlayAction`.
pub fn apply_lecam_keybindings(resolved: &BTreeMap<String, String>, cx: &mut App) {
    let base = cx
        .try_global::<BaseKeyBindings>()
        .map(|g| g.0.clone())
        .unwrap_or_default();

    let mut lecam_bindings: Vec<KeyBinding> = Vec::with_capacity(SHORTCUT_ACTIONS.len() + 1);
    lecam_bindings.push(KeyBinding::new(
        "escape",
        CloseOverlayAction,
        Some("LeCamRoot && !LeCamShortcutCapture"),
    ));

    for meta in SHORTCUT_ACTIONS {
        let key_str = resolved
            .get(meta.id)
            .map(String::as_str)
            .unwrap_or(meta.default_key)
            .trim();
        if key_str.is_empty() {
            continue;
        }
        let Some(action) = boxed_action_for_id(meta.id) else {
            continue;
        };
        let predicate = meta
            .context
            .and_then(|src| KeyBindingContextPredicate::parse(src).ok().map(Rc::new));
        match KeyBinding::load(key_str, action, predicate.clone(), false, None, cx) {
            Ok(binding) => lecam_bindings.push(binding),
            Err(err) => {
                tracing::warn!(
                    "Ignoring invalid keybinding '{key_str}' for '{}': {err}; falling back to '{}'",
                    meta.id,
                    meta.default_key
                );
                if let Some(fallback_action) = boxed_action_for_id(meta.id)
                    && let Ok(fb) = KeyBinding::load(
                        meta.default_key,
                        fallback_action,
                        predicate,
                        false,
                        None,
                        cx,
                    )
                {
                    lecam_bindings.push(fb);
                }
            }
        }
    }

    cx.clear_key_bindings();
    cx.bind_keys(base);
    cx.bind_keys(lecam_bindings);
}

/// Converts a live GPUI `Keystroke` from `KeyDownEvent` into a canonical GPUI keybinding string
/// (e.g. `"ctrl-shift-s"`, `"space"`, `"f9"`). Returns `None` for bare modifier presses.
pub fn keystroke_to_binding_string(ks: &Keystroke) -> Option<String> {
    let raw_key = ks.key.trim().to_ascii_lowercase();
    if raw_key.is_empty() {
        return None;
    }
    // Ignore bare modifier keys while the user is holding Ctrl/Shift/Alt/Super
    if matches!(
        raw_key.as_str(),
        "control"
            | "ctrl"
            | "shift"
            | "alt"
            | "option"
            | "super"
            | "meta"
            | "cmd"
            | "win"
            | "platform"
            | "fn"
            | "capslock"
            | "numlock"
    ) {
        return None;
    }

    let mut parts: Vec<String> = Vec::with_capacity(5);
    if ks.modifiers.control {
        parts.push("ctrl".to_owned());
    }
    if ks.modifiers.alt {
        parts.push("alt".to_owned());
    }
    if ks.modifiers.shift {
        parts.push("shift".to_owned());
    }
    if ks.modifiers.platform {
        parts.push("cmd".to_owned());
    }
    if ks.modifiers.function {
        parts.push("fn".to_owned());
    }
    parts.push(raw_key);
    Some(parts.join("-"))
}

/// Formats a GPUI keybinding string (e.g. `"ctrl-shift-s"`) into human-readable keycap text
/// (e.g. `"Ctrl + Shift + S"`).
pub fn format_keycap_display(binding: &str) -> String {
    let trimmed = binding.trim();
    if trimmed.is_empty() {
        return "Unbound".to_owned();
    }
    // Preserve literal '-' key (e.g. "ctrl--" or "-")
    let mut tokens: Vec<&str> = Vec::new();
    let mut rest = trimmed;
    loop {
        if rest == "-" {
            tokens.push("-");
            break;
        }
        if let Some(idx) = rest.find('-') {
            let head = &rest[..idx];
            let tail = &rest[idx + 1..];
            if !head.is_empty() {
                tokens.push(head);
            }
            rest = tail;
            if rest.is_empty() {
                break;
            }
        } else {
            tokens.push(rest);
            break;
        }
    }

    tokens
        .into_iter()
        .map(|tok| match tok.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl".to_owned(),
            "alt" | "option" => "Alt".to_owned(),
            "shift" => "Shift".to_owned(),
            "cmd" | "super" | "win" | "platform" => {
                if cfg!(target_os = "macos") {
                    "⌘".to_owned()
                } else {
                    "Super".to_owned()
                }
            }
            "space" => "Space".to_owned(),
            "escape" | "esc" => "Esc".to_owned(),
            "enter" | "return" => "Enter".to_owned(),
            "backspace" => "Backspace".to_owned(),
            "delete" => "Del".to_owned(),
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "up" => "↑".to_owned(),
            "down" => "↓".to_owned(),
            other if other.len() == 1 => other.to_ascii_uppercase(),
            other if other.starts_with('f') && other[1..].chars().all(|c| c.is_ascii_digit()) => {
                other.to_ascii_uppercase()
            }
            other => {
                let mut ch = other.chars();
                match ch.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), ch.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Returns the set of built-in action IDs and custom shortcut IDs (`"custom:<id>"`)
/// that share an identical non-empty keybinding with another action.
pub fn find_shortcut_conflicts(
    resolved: &BTreeMap<String, String>,
    custom: &[CustomShortcut],
) -> HashSet<String> {
    let mut by_key: HashMap<String, Vec<String>> = HashMap::new();
    for meta in SHORTCUT_ACTIONS {
        let key = resolved
            .get(meta.id)
            .map(String::as_str)
            .unwrap_or(meta.default_key)
            .trim()
            .to_ascii_lowercase();
        if !key.is_empty() {
            by_key.entry(key).or_default().push(meta.id.to_owned());
        }
    }
    for cs in custom {
        let key = cs.key.trim().to_ascii_lowercase();
        if !key.is_empty() {
            by_key
                .entry(key)
                .or_default()
                .push(format!("custom:{}", cs.id));
        }
    }
    let mut conflicts = HashSet::new();
    for ids in by_key.values() {
        if ids.len() > 1 {
            for id in ids {
                conflicts.insert(id.clone());
            }
        }
    }
    conflicts
}

#[cfg(test)]
mod tests {
    use lecam_config::{CustomShortcut, CustomShortcutTarget};

    use super::{find_shortcut_conflicts, format_keycap_display};

    #[test]
    fn formats_keycaps_cleanly() {
        assert_eq!(format_keycap_display("space"), "Space");
        assert_eq!(format_keycap_display("ctrl-k"), "Ctrl + K");
        assert_eq!(format_keycap_display("ctrl-,"), "Ctrl + ,");
        assert_eq!(format_keycap_display("ctrl-shift-f9"), "Ctrl + Shift + F9");
        assert_eq!(format_keycap_display("ctrl--"), "Ctrl + -");
        assert_eq!(format_keycap_display(""), "Unbound");
    }

    #[test]
    fn detects_duplicate_shortcut_conflicts() {
        let mut map = lecam_config::default_keybindings();
        assert!(find_shortcut_conflicts(&map, &[]).is_empty());

        map.insert("record".to_owned(), "v".to_owned());
        let conflicts = find_shortcut_conflicts(&map, &[]);
        assert!(conflicts.contains("record"));
        assert!(conflicts.contains("vcam"));
        assert!(!conflicts.contains("snapshot"));

        let custom = vec![CustomShortcut {
            id: "fx1".to_owned(),
            key: "m".to_owned(),
            target: CustomShortcutTarget::ToggleEffect {
                effect_id: "background_matte".to_owned(),
            },
        }];
        let conflicts2 = find_shortcut_conflicts(&lecam_config::default_keybindings(), &custom);
        assert!(conflicts2.contains("mirror"));
        assert!(conflicts2.contains("custom:fx1"));
    }
}
