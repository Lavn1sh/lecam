use anyhow::{Context, Result, bail};

#[derive(Clone, Debug)]
pub struct CubeLut {
    pub size: u32,
    /// Packed `RGBA8` texels (`size * size * size * 4`, R fastest, then G, then B).
    pub rgba: Vec<u8>,
}

impl CubeLut {
    pub fn identity(size: u32) -> Self {
        let sz = size.max(2);
        let mut rgba = Vec::with_capacity((sz * sz * sz * 4) as usize);
        let denom = (sz - 1) as f32;
        for b in 0..sz {
            for g in 0..sz {
                for r in 0..sz {
                    rgba.push(((r as f32 / denom) * 255.0).round() as u8);
                    rgba.push(((g as f32 / denom) * 255.0).round() as u8);
                    rgba.push(((b as f32 / denom) * 255.0).round() as u8);
                    rgba.push(255);
                }
            }
        }
        Self { size: sz, rgba }
    }

    pub fn preset_teal_orange(size: u32) -> Self {
        let sz = size.max(2);
        let mut rgba = Vec::with_capacity((sz * sz * sz * 4) as usize);
        let denom = (sz - 1) as f32;
        for b in 0..sz {
            for g in 0..sz {
                for r in 0..sz {
                    let rf = r as f32 / denom;
                    let gf = g as f32 / denom;
                    let bf = b as f32 / denom;
                    let lum = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
                    // Cool shadows, warm skin/highlights
                    let shadow = (1.0 - lum).powi(2);
                    let high = lum.powi(2);
                    let nr = (rf + high * 0.10 - shadow * 0.06).clamp(0.0, 1.0);
                    let ng = (gf + shadow * 0.02).clamp(0.0, 1.0);
                    let nb = (bf + shadow * 0.11 - high * 0.07).clamp(0.0, 1.0);
                    rgba.push((nr * 255.0).round() as u8);
                    rgba.push((ng * 255.0).round() as u8);
                    rgba.push((nb * 255.0).round() as u8);
                    rgba.push(255);
                }
            }
        }
        Self { size: sz, rgba }
    }

    pub fn preset_warm_film(size: u32) -> Self {
        let sz = size.max(2);
        let mut rgba = Vec::with_capacity((sz * sz * sz * 4) as usize);
        let denom = (sz - 1) as f32;
        for b in 0..sz {
            for g in 0..sz {
                for r in 0..sz {
                    let rf = (r as f32 / denom).powf(0.92);
                    let gf = (g as f32 / denom).powf(0.97);
                    let bf = ((b as f32 / denom) * 0.90 + 0.03).clamp(0.0, 1.0);
                    rgba.push((rf * 255.0).round() as u8);
                    rgba.push((gf * 255.0).round() as u8);
                    rgba.push((bf * 255.0).round() as u8);
                    rgba.push(255);
                }
            }
        }
        Self { size: sz, rgba }
    }
}

/// Parses an Adobe/Resolve `.cube` 3D LUT file.
pub fn parse_cube_lut(content: &str) -> Result<CubeLut> {
    let mut size: Option<u32> = None;
    let mut domain_min = [0.0f32; 3];
    let mut domain_max = [1.0f32; 3];
    let mut entries: Vec<[f32; 3]> = Vec::new();

    for (lineno, raw_line) in content.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        match first {
            "TITLE" => continue,
            "LUT_1D_SIZE" => bail!("1D .cube LUTs are not supported (line {})", lineno + 1),
            "LUT_3D_SIZE" => {
                let n: u32 = parts
                    .next()
                    .context("missing LUT_3D_SIZE value")?
                    .parse()
                    .context("invalid LUT_3D_SIZE")?;
                if !(2..=128).contains(&n) {
                    bail!("LUT_3D_SIZE {n} out of range 2..=128");
                }
                size = Some(n);
                entries.reserve((n * n * n) as usize);
            }
            "DOMAIN_MIN" => {
                for d in &mut domain_min {
                    *d = parts
                        .next()
                        .context("incomplete DOMAIN_MIN")?
                        .parse()
                        .context("invalid DOMAIN_MIN float")?;
                }
            }
            "DOMAIN_MAX" => {
                for d in &mut domain_max {
                    *d = parts
                        .next()
                        .context("incomplete DOMAIN_MAX")?
                        .parse()
                        .context("invalid DOMAIN_MAX float")?;
                }
            }
            _ => {
                if let Ok(r) = first.parse::<f32>() {
                    let g: f32 = parts
                        .next()
                        .with_context(|| format!("missing G on line {}", lineno + 1))?
                        .parse()?;
                    let b: f32 = parts
                        .next()
                        .with_context(|| format!("missing B on line {}", lineno + 1))?
                        .parse()?;
                    entries.push([r, g, b]);
                }
            }
        }
    }

    let sz = size.context("missing LUT_3D_SIZE header in .cube file")?;
    let expected = (sz * sz * sz) as usize;
    if entries.len() != expected {
        bail!(
            ".cube expected {expected} RGB entries for size {sz}, found {}",
            entries.len()
        );
    }

    let span = [
        (domain_max[0] - domain_min[0]).max(1e-6),
        (domain_max[1] - domain_min[1]).max(1e-6),
        (domain_max[2] - domain_min[2]).max(1e-6),
    ];
    let mut rgba = Vec::with_capacity(expected * 4);
    for rgb in entries {
        for c in 0..3 {
            let norm = ((rgb[c] - domain_min[c]) / span[c]).clamp(0.0, 1.0);
            rgba.push((norm * 255.0).round() as u8);
        }
        rgba.push(255);
    }

    Ok(CubeLut { size: sz, rgba })
}
