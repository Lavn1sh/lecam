use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc::channel,
    thread,
    time::Duration,
};

use anyhow::Result;
use lecam_core::{EffectCategory, EffectMeta, ParamDesc, ParamKind};
use notify::{EventKind, RecursiveMode, Watcher};
use parking_lot::Mutex;
use std::sync::Arc;

const SAMPLE_SHADER_NAME: &str = "warm_halations.wgsl";
const SAMPLE_SHADER_SOURCE: &str = r#"// @name Warm Halation
// @param strength 0.0..1.0 = 0.35
// @param threshold 0.2..1.0 = 0.65

@fragment
fn fs_user(in: VsOut) -> @location(0) vec4<f32> {
    let strength = user.p0.x;
    let threshold = user.p0.y;
    let texel = vec2<f32>(1.0 / max(user.width, 1.0), 1.0 / max(user.height, 1.0));
    let base = textureSampleLevel(input_tex, linear_sampler, in.uv, 0.0).rgb;

    var glow = vec3<f32>(0.0);
    for (var dy = -2; dy <= 2; dy = dy + 1) {
        for (var dx = -2; dx <= 2; dx = dx + 1) {
            let c = textureSampleLevel(
                input_tex,
                linear_sampler,
                clamp(in.uv + vec2<f32>(f32(dx), f32(dy)) * 2.5 * texel, vec2<f32>(0.0), vec2<f32>(1.0)),
                0.0,
            ).rgb;
            let lum = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
            glow = glow + c * smoothstep(threshold, 1.0, lum);
        }
    }
    glow = (glow / 25.0) * vec3<f32>(1.25, 0.72, 0.42);
    return vec4<f32>(clamp(base + glow * strength, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

const USER_SHADER_PRELUDE: &str = r#"struct UserUniforms {
    width: f32,
    height: f32,
    time: f32,
    _pad: f32,
    p0: vec4<f32>,
    p1: vec4<f32>,
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var input_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var<uniform> user: UserUniforms;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    let p = pos[vi];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return out;
}
"#;

#[derive(Clone, Debug)]
pub struct ParsedUserShader {
    pub meta: EffectMeta,
    pub full_wgsl: String,
    pub path: PathBuf,
}

/// Parses `// @name ...` and `// @param key min..max = default` comments and validates the WGSL
/// using `naga` so syntax or type errors never panic `wgpu::Device`.
pub fn parse_and_validate_user_shader(
    stem: &str,
    raw_wgsl: &str,
    path: PathBuf,
) -> ParsedUserShader {
    let mut display_name = stem.replace('_', " ");
    let mut params = Vec::new();

    for line in raw_wgsl.lines() {
        let trimmed = line.trim();
        let Some(comment) = trimmed.strip_prefix("//") else {
            continue;
        };
        let directive = comment.trim();
        if let Some(rest) = directive.strip_prefix("@name ") {
            let n = rest.trim();
            if !n.is_empty() {
                display_name = n.to_owned();
            }
        } else if let Some(rest) = directive.strip_prefix("@param ")
            && params.len() < 8
            && let Some(param) = parse_param_directive(rest)
        {
            params.push(param);
        }
    }

    let full_wgsl = if raw_wgsl.contains("fn vs_main") {
        raw_wgsl.to_owned()
    } else {
        format!("{USER_SHADER_PRELUDE}\n{raw_wgsl}")
    };

    let compile_error = match naga::front::wgsl::parse_str(&full_wgsl) {
        Ok(module) => {
            if module
                .entry_points
                .iter()
                .any(|ep| ep.name == "fs_user" || ep.name == "fs_main")
            {
                None
            } else {
                Some("Missing `@fragment fn fs_user(in: VsOut) -> @location(0) vec4<f32>` entry point".to_owned())
            }
        }
        Err(err) => Some(err.emit_to_string(&full_wgsl)),
    };

    let meta = EffectMeta {
        id: format!("user:{stem}"),
        name: display_name,
        category: EffectCategory::Custom,
        params,
        compile_error,
    };

    ParsedUserShader {
        meta,
        full_wgsl,
        path,
    }
}

fn parse_param_directive(spec: &str) -> Option<ParamDesc> {
    // Format: `strength 0.0..1.0 = 0.5` or `strength f32 0.0..1.0 = 0.5`
    let (lhs, rhs) = spec.split_once('=')?;
    let default: f32 = rhs.trim().parse().ok()?;
    let tokens: Vec<&str> = lhs.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let key = tokens[0].trim();
    let range_tok = tokens.last()?.trim();
    let (min_s, max_s) = range_tok.split_once("..")?;
    let min: f32 = min_s.parse().ok()?;
    let max: f32 = max_s.parse().ok()?;
    if max <= min {
        return None;
    }
    let step = ((max - min) / 100.0).max(0.001);
    let mut label = key.replace('_', " ");
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    Some(ParamDesc {
        key: key.to_owned(),
        label,
        kind: ParamKind::Float {
            min,
            max,
            step,
            default: default.clamp(min, max),
        },
    })
}

pub struct UserShaderWatcher {
    dir: PathBuf,
    shaders: Arc<Mutex<(u64, Vec<ParsedUserShader>)>>,
    _watcher_thread: Option<thread::JoinHandle<()>>,
}

impl UserShaderWatcher {
    pub fn start(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        seed_sample_shader_if_empty(&dir);
        let initial = scan_shader_dir(&dir);
        let shaders = Arc::new(Mutex::new((1u64, initial)));
        let shaders_bg = Arc::clone(&shaders);
        let watch_dir = dir.clone();

        let handle = thread::Builder::new()
            .name("lecam-shader-hotreload".to_owned())
            .spawn(move || {
                let (tx, rx) = channel();
                let Ok(mut watcher) = notify::recommended_watcher(tx) else {
                    return;
                };
                if watcher
                    .watch(&watch_dir, RecursiveMode::NonRecursive)
                    .is_err()
                {
                    return;
                }
                while let Ok(res) = rx.recv() {
                    if let Ok(event) = res
                        && matches!(
                            event.kind,
                            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                        )
                    {
                        // Small debounce for atomic editor saves
                        thread::sleep(Duration::from_millis(40));
                        while rx.try_recv().is_ok() {}
                        let updated = scan_shader_dir(&watch_dir);
                        let mut guard = shaders_bg.lock();
                        guard.0 = guard.0.wrapping_add(1);
                        guard.1 = updated;
                    }
                }
            })
            .ok();

        Ok(Self {
            dir,
            shaders,
            _watcher_thread: handle,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn snapshot(&self) -> (u64, Vec<ParsedUserShader>) {
        self.shaders.lock().clone()
    }

    pub fn reload_now(&self) -> (u64, Vec<ParsedUserShader>) {
        let updated = scan_shader_dir(&self.dir);
        let mut guard = self.shaders.lock();
        guard.0 = guard.0.wrapping_add(1);
        guard.1 = updated.clone();
        (guard.0, updated)
    }
}

fn seed_sample_shader_if_empty(dir: &Path) {
    let has_wgsl = fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("wgsl"));
    if !has_wgsl {
        let _ = fs::write(dir.join(SAMPLE_SHADER_NAME), SAMPLE_SHADER_SOURCE);
    }
}

pub fn scan_shader_dir(dir: &Path) -> Vec<ParsedUserShader> {
    let mut list = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return list;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("wgsl") {
            continue;
        }
        let Some(stem) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        if let Ok(raw) = fs::read_to_string(&path) {
            list.push(parse_and_validate_user_shader(&stem, &raw, path));
        }
    }
    list.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
    list
}
