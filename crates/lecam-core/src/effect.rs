use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EffectCategory {
    Color,
    Detail,
    Geometry,
    Fun,
    Custom,
}

impl EffectCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Color => "Colour",
            Self::Detail => "Detail",
            Self::Geometry => "Geometry",
            Self::Fun => "Fun & Stylized",
            Self::Custom => "Custom WGSL",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ParamKind {
    Float {
        min: f32,
        max: f32,
        step: f32,
        default: f32,
    },
    Bool {
        default: bool,
    },
    Choice {
        options: Vec<String>,
        default: usize,
    },
    Path {
        extension: String,
    },
}

impl ParamKind {
    pub fn default_value(&self) -> ParamValue {
        match self {
            Self::Float { default, .. } => ParamValue::Float(*default),
            Self::Bool { default } => ParamValue::Bool(*default),
            Self::Choice { default, .. } => ParamValue::Choice(*default),
            Self::Path { .. } => ParamValue::Path(String::new()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamDesc {
    pub key: String,
    pub label: String,
    pub kind: ParamKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ParamValue {
    Float(f32),
    Bool(bool),
    Choice(usize),
    Path(String),
}

impl ParamValue {
    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Float(v) => Some(*v),
            Self::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Self::Choice(i) => Some(*i as f32),
            Self::Path(_) => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Float(v) => Some(*v > 0.5),
            _ => None,
        }
    }

    pub fn as_choice(&self) -> Option<usize> {
        match self {
            Self::Choice(i) => Some(*i),
            Self::Float(v) if *v >= 0.0 => Some(*v as usize),
            _ => None,
        }
    }

    pub fn as_path(&self) -> Option<&str> {
        match self {
            Self::Path(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectMeta {
    pub id: String,
    pub name: String,
    pub category: EffectCategory,
    pub params: Vec<ParamDesc>,
    pub compile_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectNodeSpec {
    pub instance_id: u64,
    pub effect_id: String,
    pub enabled: bool,
    #[serde(default)]
    pub params: BTreeMap<String, ParamValue>,
}

impl EffectNodeSpec {
    pub fn new(instance_id: u64, meta: &EffectMeta) -> Self {
        let params = meta
            .params
            .iter()
            .map(|p| (p.key.clone(), p.kind.default_value()))
            .collect();
        Self {
            instance_id,
            effect_id: meta.id.clone(),
            enabled: true,
            params,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EffectChainSpec {
    #[serde(default)]
    pub nodes: Vec<EffectNodeSpec>,
    #[serde(default)]
    pub mirror_horizontal: bool,
    #[serde(default)]
    pub split_compare: bool,
    #[serde(default = "default_split_pos")]
    pub split_pos: f32,
}

fn default_split_pos() -> f32 {
    0.5
}
