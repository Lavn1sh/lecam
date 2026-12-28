use bitflags::bitflags;
use serde::{Deserialize, Serialize};

/// Synthetic control IDs used for software fallbacks when a device lacks hardware PTZ/WB.
pub const SW_CTRL_BASE: u32 = 0x7000_0000;
pub const SW_CTRL_ZOOM: u32 = SW_CTRL_BASE + 1;
pub const SW_CTRL_PAN: u32 = SW_CTRL_BASE + 2;
pub const SW_CTRL_TILT: u32 = SW_CTRL_BASE + 3;
pub const SW_CTRL_WB_TEMP: u32 = SW_CTRL_BASE + 4;
pub const SW_CTRL_BRIGHTNESS: u32 = SW_CTRL_BASE + 5;

pub const fn is_software_control_id(id: u32) -> bool {
    id >= SW_CTRL_BASE
}

bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct ControlFlags: u32 {
        const DISABLED         = 0x0001;
        const GRABBED          = 0x0002;
        const READ_ONLY        = 0x0004;
        const UPDATE           = 0x0008;
        const INACTIVE         = 0x0010;
        const SLIDER           = 0x0020;
        const WRITE_ONLY       = 0x0040;
        const VOLATILE         = 0x0080;
        const HAS_PAYLOAD      = 0x0100;
        const EXECUTE_ON_WRITE = 0x0200;
    }
}

impl Serialize for ControlFlags {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.bits().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ControlFlags {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bits = u32::deserialize(deserializer)?;
        Ok(Self::from_bits_retain(bits))
    }
}

impl ControlFlags {
    pub fn is_writable(self) -> bool {
        !self.intersects(Self::DISABLED | Self::READ_ONLY | Self::INACTIVE | Self::GRABBED)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuItem {
    pub index: u32,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlKind {
    Integer { min: i64, max: i64, step: i64 },
    Boolean,
    Menu(Vec<MenuItem>),
    IntegerMenu(Vec<(u32, i64)>),
    Button,
    Bitmask { max: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ControlGroup {
    Exposure,
    Focus,
    Gain,
    WhiteBalance,
    Zoom,
    PanTilt,
    Image,
    Power,
    Other,
}

impl ControlGroup {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Exposure => "Exposure",
            Self::Focus => "Focus",
            Self::Gain => "Gain & ISO",
            Self::WhiteBalance => "White Balance",
            Self::Zoom => "Zoom",
            Self::PanTilt => "Pan & Tilt",
            Self::Image => "Image Tuning",
            Self::Power => "Power & Anti-Flicker",
            Self::Other => "Other",
        }
    }

    pub fn classify(name_or_slug: &str) -> Self {
        let lower = name_or_slug.to_ascii_lowercase();
        if lower.contains("exposure") || lower.contains("iris") || lower.contains("backlight") {
            Self::Exposure
        } else if lower.contains("focus") {
            Self::Focus
        } else if lower.contains("gain") || lower.contains("iso") {
            Self::Gain
        } else if lower.contains("white_balance")
            || lower.contains("white balance")
            || lower.contains("temperature")
            || lower.contains("red_balance")
            || lower.contains("blue_balance")
        {
            Self::WhiteBalance
        } else if lower.contains("zoom") {
            Self::Zoom
        } else if lower.contains("pan") || lower.contains("tilt") || lower.contains("roll") {
            Self::PanTilt
        } else if lower.contains("power_line")
            || lower.contains("power line")
            || lower.contains("frequency")
        {
            Self::Power
        } else if lower.contains("brightness")
            || lower.contains("contrast")
            || lower.contains("saturation")
            || lower.contains("hue")
            || lower.contains("gamma")
            || lower.contains("sharpness")
            || lower.contains("flip")
            || lower.contains("rotate")
        {
            Self::Image
        } else {
            Self::Other
        }
    }
}

pub fn slugify_control_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_underscore = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// Returns true if a control slug represents an automatic/mode toggle that must be applied
/// before its dependent manual value controls (e.g. `auto_exposure` before `exposure_time_absolute`).
pub fn is_auto_mode_slug(slug: &str) -> bool {
    slug.contains("auto") || slug.ends_with("_mode")
}

/// Sorts `(slug, value)` pairs so auto/mode controls are applied before dependent manual values.
pub fn sort_preset_controls<T: Clone>(entries: &[(String, T)]) -> Vec<(String, T)> {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|(a, _), (b, _)| {
        let a_auto = is_auto_mode_slug(a);
        let b_auto = is_auto_mode_slug(b);
        b_auto.cmp(&a_auto).then_with(|| a.cmp(b))
    });
    sorted
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlDesc {
    pub id: u32,
    pub slug: String,
    pub name: String,
    pub kind: ControlKind,
    pub default: i64,
    pub value: i64,
    pub flags: ControlFlags,
    pub group: ControlGroup,
    pub is_software: bool,
}

impl ControlDesc {
    /// Generates standard software fallback controls for capabilities missing on the hardware device.
    pub fn synthesize_software_fallbacks(existing: &[Self]) -> Vec<Self> {
        let has_group = |g: ControlGroup| existing.iter().any(|c| c.group == g && !c.is_software);
        let has_slug = |needle: &str| existing.iter().any(|c| c.slug.contains(needle));
        let mut sw = Vec::new();

        if !has_group(ControlGroup::Zoom) {
            sw.push(Self {
                id: SW_CTRL_ZOOM,
                slug: "sw_digital_zoom".to_owned(),
                name: "Digital Zoom".to_owned(),
                kind: ControlKind::Integer {
                    min: 100,
                    max: 400,
                    step: 5,
                },
                default: 100,
                value: 100,
                flags: ControlFlags::SLIDER,
                group: ControlGroup::Zoom,
                is_software: true,
            });
        }
        if !has_group(ControlGroup::PanTilt) {
            sw.push(Self {
                id: SW_CTRL_PAN,
                slug: "sw_digital_pan".to_owned(),
                name: "Digital Pan".to_owned(),
                kind: ControlKind::Integer {
                    min: -100,
                    max: 100,
                    step: 1,
                },
                default: 0,
                value: 0,
                flags: ControlFlags::SLIDER,
                group: ControlGroup::PanTilt,
                is_software: true,
            });
            sw.push(Self {
                id: SW_CTRL_TILT,
                slug: "sw_digital_tilt".to_owned(),
                name: "Digital Tilt".to_owned(),
                kind: ControlKind::Integer {
                    min: -100,
                    max: 100,
                    step: 1,
                },
                default: 0,
                value: 0,
                flags: ControlFlags::SLIDER,
                group: ControlGroup::PanTilt,
                is_software: true,
            });
        }
        if !has_group(ControlGroup::WhiteBalance) {
            sw.push(Self {
                id: SW_CTRL_WB_TEMP,
                slug: "sw_white_balance_temp".to_owned(),
                name: "Software White Balance (K)".to_owned(),
                kind: ControlKind::Integer {
                    min: 2500,
                    max: 8500,
                    step: 50,
                },
                default: 6500,
                value: 6500,
                flags: ControlFlags::SLIDER,
                group: ControlGroup::WhiteBalance,
                is_software: true,
            });
        }
        if !has_slug("brightness") {
            sw.push(Self {
                id: SW_CTRL_BRIGHTNESS,
                slug: "sw_brightness".to_owned(),
                name: "Software Brightness".to_owned(),
                kind: ControlKind::Integer {
                    min: -100,
                    max: 100,
                    step: 1,
                },
                default: 0,
                value: 0,
                flags: ControlFlags::SLIDER,
                group: ControlGroup::Image,
                is_software: true,
            });
        }
        sw
    }
}
