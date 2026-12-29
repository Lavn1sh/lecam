//! Configuration, per-device presets, and global profiles for LeCam.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use directories::{ProjectDirs, UserDirs};
use lecam_core::{
    AutoFrameConfig, DeviceId, EffectChainSpec, EffectNodeSpec, FrameFormat, NetworkCameraSpec,
    ParamValue, RecordSpec, SnapshotSpec, VcamSpec, VirtualSourceSpec, slugify_control_name,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemePreference {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompositionGuide {
    #[default]
    Off,
    RuleOfThirds,
    Crosshair,
    Portrait9x16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PanelSide {
    #[default]
    Right,
    Left,
}

fn default_true() -> bool {
    true
}

fn default_panel_width() -> f32 {
    396.0
}

fn default_ui_font_scale() -> f32 {
    1.0
}

/// Target action invoked by a user-defined custom keyboard shortcut.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CustomShortcutTarget {
    /// Toggle an effect in the active shader chain (adds and enables it if not present).
    ToggleEffect { effect_id: String },
    /// Apply a saved camera preset by ID.
    ApplyPreset { preset_id: String },
    /// Toggle Smart Auto-Framing (Center Stage face tracking).
    ToggleAutoFrame,
    /// Toggle Virtual Camera privacy slate (pause / resume feed).
    ToggleVcamPause,
    /// Trigger one-click Gray-World Auto White Balance.
    AutoWhiteBalance,
    /// Toggle microphone RNNoise / gate noise filter.
    ToggleMicDenoise,
    /// Toggle preview overexposure zebra stripes.
    ToggleZebras,
    /// Toggle preview luminance histogram.
    ToggleHistogram,
}

/// A user-defined custom shortcut binding (single key or modifier combo) for an effect,
/// preset, or studio toggle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomShortcut {
    pub id: String,
    pub key: String,
    pub target: CustomShortcutTarget,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    pub last_device_id: Option<DeviceId>,
    pub active_profile: Option<String>,
    #[serde(default)]
    pub theme: ThemePreference,
    #[serde(default)]
    pub compact_mode: bool,
    #[serde(default)]
    pub show_hud: bool,
    #[serde(default)]
    pub show_zebras: bool,
    #[serde(default)]
    pub show_histogram: bool,
    #[serde(default)]
    pub composition_guide: CompositionGuide,
    #[serde(default = "default_true")]
    pub panel_open: bool,
    #[serde(default)]
    pub panel_side: PanelSide,
    #[serde(default = "default_panel_width")]
    pub panel_width: f32,
    #[serde(default = "default_ui_font_scale")]
    pub ui_font_scale: f32,
    #[serde(default = "default_true")]
    pub keep_running_when_vcam_active: bool,
    #[serde(default)]
    pub window_width: Option<f32>,
    #[serde(default)]
    pub window_height: Option<f32>,
    #[serde(default)]
    pub snapshot: SnapshotSpec,
    #[serde(default)]
    pub record: RecordSpec,
    #[serde(default)]
    pub vcam: VcamSpec,
    #[serde(default)]
    pub network_cameras: Vec<NetworkCameraSpec>,
    #[serde(default)]
    pub virtual_sources: Vec<VirtualSourceSpec>,
    /// User-customized keyboard shortcuts (`action_id` -> GPUI keystroke string, e.g. `"ctrl-shift-s"`).
    /// Entries absent from this map fall back to [`default_keybindings`].
    #[serde(default)]
    pub keybindings: BTreeMap<String, String>,
    /// User-added custom shortcuts for toggling specific effects, presets, or studio tools.
    #[serde(default)]
    pub custom_shortcuts: Vec<CustomShortcut>,
    #[serde(default)]
    pub auto_frame: AutoFrameConfig,
}

/// Canonical default keyboard shortcuts for LeCam studio actions.
pub fn default_keybindings() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("snapshot".to_owned(), "space".to_owned()),
        ("record".to_owned(), "r".to_owned()),
        ("vcam".to_owned(), "v".to_owned()),
        ("mirror".to_owned(), "m".to_owned()),
        ("split_compare".to_owned(), "b".to_owned()),
        ("compact".to_owned(), "f".to_owned()),
        ("hud".to_owned(), "h".to_owned()),
        ("gallery".to_owned(), "g".to_owned()),
        ("search".to_owned(), "ctrl-k".to_owned()),
        ("settings".to_owned(), "ctrl-,".to_owned()),
        ("gallery_prev".to_owned(), "left".to_owned()),
        ("gallery_next".to_owned(), "right".to_owned()),
        ("quit".to_owned(), "ctrl-q".to_owned()),
    ])
}

impl AppSettings {
    /// Returns the effective keybinding map: [`default_keybindings`] merged with user overrides.
    pub fn resolved_keybindings(&self) -> BTreeMap<String, String> {
        let mut map = default_keybindings();
        for (k, v) in &self.keybindings {
            map.insert(k.clone(), v.clone());
        }
        map
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            last_device_id: None,
            active_profile: None,
            theme: ThemePreference::Dark,
            compact_mode: false,
            show_hud: false,
            show_zebras: false,
            show_histogram: false,
            composition_guide: CompositionGuide::Off,
            panel_open: true,
            panel_side: PanelSide::Right,
            panel_width: default_panel_width(),
            ui_font_scale: default_ui_font_scale(),
            keep_running_when_vcam_active: true,
            window_width: None,
            window_height: None,
            snapshot: SnapshotSpec::default(),
            record: RecordSpec::default(),
            vcam: VcamSpec::default(),
            network_cameras: Vec::new(),
            virtual_sources: Vec::new(),
            keybindings: BTreeMap::new(),
            custom_shortcuts: Vec::new(),
            auto_frame: AutoFrameConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevicePreset {
    pub id: String,
    pub name: String,
    pub format: Option<FrameFormat>,
    #[serde(default)]
    pub controls: BTreeMap<String, i64>,
    #[serde(default)]
    pub effects: EffectChainSpec,
    pub vcam: Option<VcamSpec>,
    pub record: Option<RecordSpec>,
}

impl DevicePreset {
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        let mut id = slugify_control_name(&name);
        if id.is_empty() {
            id = "preset".to_owned();
        }
        Self {
            id,
            name,
            format: None,
            controls: BTreeMap::new(),
            effects: EffectChainSpec::default(),
            vcam: None,
            record: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub device_id: DeviceId,
    pub device_name: String,
    pub last_format: Option<FrameFormat>,
    #[serde(default)]
    pub last_controls: BTreeMap<String, i64>,
    #[serde(default)]
    pub last_effects: EffectChainSpec,
    pub active_preset: Option<String>,
    #[serde(default)]
    pub presets: BTreeMap<String, DevicePreset>,
}

/// Builds LeCam's 5 distinct built-in camera presets so every camera has immediately useful
/// looks out of the box (`Natural`, `Studio Crisp`, `Warm Cinema`, `Low Light Boost`, `Classic B&W`).
pub fn default_device_presets() -> BTreeMap<String, DevicePreset> {
    let make_node = |instance_id: u64, effect_id: &str, params: &[(&str, ParamValue)]| {
        let mut map = BTreeMap::new();
        for (k, v) in params {
            map.insert((*k).to_owned(), v.clone());
        }
        EffectNodeSpec {
            instance_id,
            effect_id: effect_id.to_owned(),
            enabled: true,
            params: map,
        }
    };

    let mut presets = BTreeMap::new();

    // 1. Natural (clean baseline)
    let natural = DevicePreset::new("Natural");
    presets.insert(natural.id.clone(), natural);

    // 2. Studio Crisp (clean bright look for calls & presentations)
    let mut studio = DevicePreset::new("Studio Crisp");
    studio.effects = EffectChainSpec {
        nodes: vec![
            make_node(
                10,
                "color_grade",
                &[
                    ("exposure", ParamValue::Float(0.10)),
                    ("contrast", ParamValue::Float(1.12)),
                    ("saturation", ParamValue::Float(1.08)),
                    ("temperature", ParamValue::Float(0.05)),
                ],
            ),
            make_node(
                11,
                "sharpen",
                &[
                    ("amount", ParamValue::Float(0.45)),
                    ("radius", ParamValue::Float(1.0)),
                ],
            ),
            make_node(
                12,
                "vignette",
                &[
                    ("intensity", ParamValue::Float(0.20)),
                    ("softness", ParamValue::Float(0.65)),
                ],
            ),
        ],
        ..Default::default()
    };
    presets.insert(studio.id.clone(), studio);

    // 3. Warm Cinema (golden-hour filmic look for streaming)
    let mut cinema = DevicePreset::new("Warm Cinema");
    cinema.effects = EffectChainSpec {
        nodes: vec![
            make_node(
                20,
                "lut_3d",
                &[
                    ("preset", ParamValue::Choice(1)), // Warm Film
                    ("strength", ParamValue::Float(0.55)),
                ],
            ),
            make_node(
                21,
                "tone_curves",
                &[
                    ("shadows", ParamValue::Float(0.08)),
                    ("s_contrast", ParamValue::Float(0.35)),
                ],
            ),
            make_node(
                22,
                "vignette",
                &[
                    ("intensity", ParamValue::Float(0.38)),
                    ("softness", ParamValue::Float(0.55)),
                ],
            ),
            make_node(23, "film_grain", &[("amount", ParamValue::Float(0.08))]),
        ],
        ..Default::default()
    };
    presets.insert(cinema.id.clone(), cinema);

    // 4. Low Light Boost (lifted exposure + shadows + bilateral denoise)
    let mut low_light = DevicePreset::new("Low Light Boost");
    low_light.effects = EffectChainSpec {
        nodes: vec![
            make_node(
                30,
                "color_grade",
                &[
                    ("exposure", ParamValue::Float(0.42)),
                    ("brightness", ParamValue::Float(0.04)),
                    ("contrast", ParamValue::Float(1.05)),
                    ("saturation", ParamValue::Float(1.06)),
                    ("gamma", ParamValue::Float(1.12)),
                ],
            ),
            make_node(
                31,
                "tone_curves",
                &[
                    ("shadows", ParamValue::Float(0.28)),
                    ("midtones", ParamValue::Float(0.12)),
                    ("s_contrast", ParamValue::Float(0.15)),
                ],
            ),
            make_node(
                32,
                "denoise",
                &[
                    ("strength", ParamValue::Float(0.60)),
                    ("edge_threshold", ParamValue::Float(0.12)),
                ],
            ),
        ],
        ..Default::default()
    };
    presets.insert(low_light.id.clone(), low_light);

    // 5. Classic B&W (editorial high-contrast monochrome)
    let mut bw = DevicePreset::new("Classic B&W");
    bw.effects = EffectChainSpec {
        nodes: vec![
            make_node(
                40,
                "monochrome",
                &[
                    ("style", ParamValue::Choice(0)), // Grayscale
                    ("strength", ParamValue::Float(1.0)),
                ],
            ),
            make_node(
                41,
                "color_grade",
                &[
                    ("exposure", ParamValue::Float(0.06)),
                    ("contrast", ParamValue::Float(1.28)),
                ],
            ),
            make_node(
                42,
                "vignette",
                &[
                    ("intensity", ParamValue::Float(0.35)),
                    ("softness", ParamValue::Float(0.55)),
                ],
            ),
            make_node(43, "film_grain", &[("amount", ParamValue::Float(0.12))]),
        ],
        ..Default::default()
    };
    presets.insert(bw.id.clone(), bw);

    presets
}

/// Default preset ID associated with each built-in global scene profile when the user hasn't
/// explicitly bound a custom preset for a camera yet.
pub fn default_preset_id_for_profile(profile_id: &str) -> Option<&'static str> {
    match profile_id {
        "meeting" => Some("studio_crisp"),
        "streaming" => Some("warm_cinema"),
        "low_light" => Some("low_light_boost"),
        _ => None,
    }
}

impl DeviceConfig {
    pub fn new(device_id: DeviceId, device_name: impl Into<String>) -> Self {
        Self {
            device_id,
            device_name: device_name.into(),
            last_format: None,
            last_controls: BTreeMap::new(),
            last_effects: EffectChainSpec::default(),
            active_preset: None,
            presets: default_device_presets(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub auto_apply_on_connect: bool,
    /// Maps `DeviceId` string -> `preset_id`.
    #[serde(default)]
    pub device_presets: BTreeMap<String, String>,
}

impl Profile {
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        let mut id = slugify_control_name(&name);
        if id.is_empty() {
            id = "profile".to_owned();
        }
        Self {
            id,
            name,
            auto_apply_on_connect: false,
            device_presets: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConfigStore {
    root: PathBuf,
}

impl ConfigStore {
    pub fn open() -> Result<Self> {
        let root = if let Some(proj) = ProjectDirs::from("org", "lecam", "lecam") {
            proj.config_dir().to_path_buf()
        } else {
            PathBuf::from(".lecam-config")
        };
        Self::at_dir(root)
    }

    pub fn at_dir(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join("devices"))
            .with_context(|| format!("failed to create {}/devices", root.display()))?;
        fs::create_dir_all(root.join("profiles"))
            .with_context(|| format!("failed to create {}/profiles", root.display()))?;
        fs::create_dir_all(root.join("shaders"))
            .with_context(|| format!("failed to create {}/shaders", root.display()))?;

        let store = Self { root };
        store.seed_default_profiles_if_empty()?;
        Ok(store)
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn shaders_dir(&self) -> PathBuf {
        self.root.join("shaders")
    }

    pub fn default_pictures_dir() -> PathBuf {
        if let Some(user_dirs) = UserDirs::new() {
            if let Some(pic) = user_dirs.picture_dir() {
                return pic.join("LeCam");
            }
            return user_dirs.home_dir().join("Pictures").join("LeCam");
        }
        PathBuf::from("Pictures/LeCam")
    }

    pub fn default_videos_dir() -> PathBuf {
        if let Some(user_dirs) = UserDirs::new() {
            if let Some(vid) = user_dirs.video_dir() {
                return vid.join("LeCam");
            }
            return user_dirs.home_dir().join("Videos").join("LeCam");
        }
        PathBuf::from("Videos/LeCam")
    }

    /// Rolling application log path (`~/.local/state/lecam/lecam.log` on Linux).
    pub fn state_log_path() -> PathBuf {
        if let Some(proj) = ProjectDirs::from("org", "lecam", "lecam") {
            let dir = proj
                .state_dir()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| proj.data_local_dir().join("logs"));
            return dir.join("lecam.log");
        }
        PathBuf::from("lecam.log")
    }

    /// Disk cache directory for downscaled gallery photo thumbnails (`~/.cache/lecam/thumbs`).
    pub fn thumbs_cache_dir() -> PathBuf {
        if let Some(proj) = ProjectDirs::from("org", "lecam", "lecam") {
            return proj.cache_dir().join("thumbs");
        }
        PathBuf::from(".lecam-cache/thumbs")
    }

    /// Persistent directory for Phone Link's self-signed local TLS certificate (`~/.local/share/lecam/tls`).
    pub fn tls_dir() -> PathBuf {
        if let Some(proj) = ProjectDirs::from("org", "lecam", "lecam") {
            return proj.data_local_dir().join("tls");
        }
        PathBuf::from(".lecam-data/tls")
    }

    /// On-demand local cache for SHA-256 verified AI ONNX models (`~/.local/share/lecam/models`).
    pub fn models_dir() -> PathBuf {
        if let Some(proj) = ProjectDirs::from("org", "lecam", "lecam") {
            return proj.data_local_dir().join("models");
        }
        PathBuf::from(".lecam-data/models")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.root.join("settings.toml")
    }

    pub fn load_settings(&self) -> Result<AppSettings> {
        let path = self.settings_path();
        if !path.exists() {
            return Ok(AppSettings::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed reading {}", path.display()))?;
        toml::from_str(&raw).with_context(|| format!("failed parsing {}", path.display()))
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let path = self.settings_path();
        let serialized = toml::to_string_pretty(settings).context("failed serializing settings")?;
        atomic_write(&path, serialized.as_bytes())
    }

    pub fn device_path(&self, id: &DeviceId) -> PathBuf {
        self.root
            .join("devices")
            .join(format!("{}.toml", id.sanitized_filename()))
    }

    pub fn load_device(&self, id: &DeviceId, fallback_name: &str) -> Result<DeviceConfig> {
        let path = self.device_path(id);
        if !path.exists() {
            return Ok(DeviceConfig::new(id.clone(), fallback_name));
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed reading {}", path.display()))?;
        let mut cfg: DeviceConfig =
            toml::from_str(&raw).with_context(|| format!("failed parsing {}", path.display()))?;
        if cfg.presets.is_empty() {
            cfg.presets = default_device_presets();
        }
        Ok(cfg)
    }

    pub fn save_device(&self, cfg: &DeviceConfig) -> Result<()> {
        let path = self.device_path(&cfg.device_id);
        let serialized = toml::to_string_pretty(cfg).context("failed serializing device config")?;
        atomic_write(&path, serialized.as_bytes())
    }

    pub fn profile_path(&self, profile_id: &str) -> PathBuf {
        let safe = DeviceId::new(profile_id).sanitized_filename();
        self.root.join("profiles").join(format!("{safe}.toml"))
    }

    pub fn list_profiles(&self) -> Result<Vec<Profile>> {
        let mut out = Vec::new();
        let dir = self.root.join("profiles");
        if !dir.exists() {
            return Ok(out);
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("toml") {
                continue;
            }
            match fs::read_to_string(&path)
                .and_then(|s| toml::from_str::<Profile>(&s).map_err(std::io::Error::other))
            {
                Ok(p) => out.push(p),
                Err(err) => {
                    tracing::warn!("Skipping malformed profile {}: {err}", path.display());
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn save_profile(&self, profile: &Profile) -> Result<()> {
        let path = self.profile_path(&profile.id);
        let serialized = toml::to_string_pretty(profile).context("failed serializing profile")?;
        atomic_write(&path, serialized.as_bytes())
    }

    pub fn delete_profile(&self, profile_id: &str) -> Result<()> {
        let path = self.profile_path(profile_id);
        if path.exists() {
            fs::remove_file(&path)?;
        }
        Ok(())
    }

    pub fn export_preset_toml(preset: &DevicePreset) -> Result<String> {
        toml::to_string_pretty(preset).context("failed exporting preset")
    }

    pub fn import_preset_toml(raw: &str) -> Result<DevicePreset> {
        toml::from_str(raw).context("failed importing preset")
    }

    pub fn export_profile_toml(profile: &Profile) -> Result<String> {
        toml::to_string_pretty(profile).context("failed exporting profile")
    }

    pub fn import_profile_toml(&self, raw: &str) -> Result<Profile> {
        let profile: Profile = toml::from_str(raw).context("failed importing profile")?;
        self.save_profile(&profile)?;
        Ok(profile)
    }

    fn seed_default_profiles_if_empty(&self) -> Result<()> {
        if !self.list_profiles()?.is_empty() {
            return Ok(());
        }
        for name in ["Meeting", "Streaming", "Low Light"] {
            let profile = Profile::new(name);
            self.save_profile(&profile)?;
        }
        Ok(())
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp = path.with_extension(format!("toml.{pid}.{n}.tmp"));
    fs::write(&tmp, bytes).with_context(|| format!("failed writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("failed renaming to {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use lecam_core::{EffectMeta, EffectNodeSpec, PixelFormat};

    use super::*;

    fn temp_config_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lecam-config-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn settings_and_presets_round_trip() {
        let dir = temp_config_dir("roundtrip");
        let store = ConfigStore::at_dir(&dir).expect("open store");

        // Default profiles seeded
        let profiles = store.list_profiles().expect("list profiles");
        assert_eq!(profiles.len(), 3);

        let dev_id = DeviceId::new("usb-0bda:58c2-12345");
        let mut dev_cfg = store.load_device(&dev_id, "HP TrueVision").expect("load");
        let mut preset = DevicePreset::new("Studio Warm");
        preset.format = Some(FrameFormat::new(PixelFormat::Mjpeg, 1280, 720, 30));
        preset.controls.insert("auto_exposure".to_owned(), 1);
        preset
            .controls
            .insert("exposure_time_absolute".to_owned(), 200);
        let meta = EffectMeta {
            id: "color_grade".to_owned(),
            name: "Colour Grade".to_owned(),
            category: lecam_core::EffectCategory::Color,
            params: vec![],
            compile_error: None,
        };
        preset.effects.nodes.push(EffectNodeSpec::new(1, &meta));

        let exported = ConfigStore::export_preset_toml(&preset).expect("export");
        let imported = ConfigStore::import_preset_toml(&exported).expect("import");
        assert_eq!(imported, preset);

        dev_cfg.presets.insert(preset.id.clone(), preset.clone());
        dev_cfg.active_preset = Some(preset.id.clone());
        store.save_device(&dev_cfg).expect("save device");

        let reloaded = store.load_device(&dev_id, "Fallback").expect("reload");
        assert_eq!(reloaded, dev_cfg);

        let mut settings = store.load_settings().expect("load settings");
        settings.last_device_id = Some(dev_id);
        settings.active_profile = Some("meeting".to_owned());
        store.save_settings(&settings).expect("save settings");
        assert_eq!(store.load_settings().expect("reload settings"), settings);

        let _ = fs::remove_dir_all(&dir);
    }
}
