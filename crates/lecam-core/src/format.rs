use std::fmt;

use serde::{Deserialize, Serialize};

pub const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    u32::from_le_bytes([a, b, c, d])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PixelFormat {
    Mjpeg,
    Yuyv,
    Uyvy,
    Nv12,
    Yu12,
    Yv12,
    Rgb24,
    Bgr24,
    Rgba,
    Bgra,
    Grey,
    H264,
    Hevc,
    Other(u32),
}

impl PixelFormat {
    pub const fn to_fourcc(self) -> u32 {
        match self {
            Self::Mjpeg => fourcc(b'M', b'J', b'P', b'G'),
            Self::Yuyv => fourcc(b'Y', b'U', b'Y', b'V'),
            Self::Uyvy => fourcc(b'U', b'Y', b'V', b'Y'),
            Self::Nv12 => fourcc(b'N', b'V', b'1', b'2'),
            Self::Yu12 => fourcc(b'Y', b'U', b'1', b'2'),
            Self::Yv12 => fourcc(b'Y', b'V', b'1', b'2'),
            Self::Rgb24 => fourcc(b'R', b'G', b'B', b'3'),
            Self::Bgr24 => fourcc(b'B', b'G', b'R', b'3'),
            Self::Rgba => fourcc(b'A', b'B', b'2', b'4'),
            Self::Bgra => fourcc(b'B', b'G', b'R', b'4'),
            Self::Grey => fourcc(b'G', b'R', b'E', b'Y'),
            Self::H264 => fourcc(b'H', b'2', b'6', b'4'),
            Self::Hevc => fourcc(b'H', b'E', b'V', b'C'),
            Self::Other(code) => code,
        }
    }

    pub const fn from_fourcc(code: u32) -> Self {
        match &code.to_le_bytes() {
            b"MJPG" | b"JPEG" => Self::Mjpeg,
            b"YUYV" | b"YUY2" => Self::Yuyv,
            b"UYVY" => Self::Uyvy,
            b"NV12" => Self::Nv12,
            b"YU12" | b"I420" => Self::Yu12,
            b"YV12" => Self::Yv12,
            b"RGB3" => Self::Rgb24,
            b"BGR3" => Self::Bgr24,
            b"AB24" | b"RGBA" => Self::Rgba,
            b"BGR4" | b"AR24" | b"BGRA" | b"BGRX" => Self::Bgra,
            b"GREY" | b"Y800" => Self::Grey,
            b"H264" => Self::H264,
            b"HEVC" => Self::Hevc,
            _ => Self::Other(code),
        }
    }

    pub fn fourcc_str(self) -> String {
        let bytes = self.to_fourcc().to_le_bytes();
        bytes
            .iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                }
            })
            .collect()
    }

    pub const fn is_compressed(self) -> bool {
        matches!(self, Self::Mjpeg | Self::H264 | Self::Hevc)
    }

    pub const fn is_supported_by_pipeline(self) -> bool {
        matches!(
            self,
            Self::Mjpeg
                | Self::Yuyv
                | Self::Uyvy
                | Self::Nv12
                | Self::Yu12
                | Self::Yv12
                | Self::Rgb24
                | Self::Bgr24
                | Self::Rgba
                | Self::Bgra
                | Self::Grey
        )
    }

    pub const fn expected_frame_bytes(self, width: u32, height: u32) -> Option<usize> {
        let pixels = (width as usize).saturating_mul(height as usize);
        match self {
            Self::Mjpeg | Self::H264 | Self::Hevc | Self::Other(_) => None,
            Self::Yuyv | Self::Uyvy => Some(pixels * 2),
            Self::Nv12 | Self::Yu12 | Self::Yv12 => Some(pixels + (pixels / 2)),
            Self::Rgb24 | Self::Bgr24 => Some(pixels * 3),
            Self::Rgba | Self::Bgra => Some(pixels * 4),
            Self::Grey => Some(pixels),
        }
    }
}

impl fmt::Display for PixelFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.fourcc_str().trim())
    }
}

/// Frame interval in seconds (`num / den`), matching V4L2 `timeperframe` (`1/30` = 30 FPS).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Fraction {
    pub num: u32,
    pub den: u32,
}

impl Fraction {
    pub const fn new(num: u32, den: u32) -> Self {
        Self { num, den }
    }

    pub const fn from_fps(fps: u32) -> Self {
        if fps == 0 {
            Self { num: 1, den: 30 }
        } else {
            Self { num: 1, den: fps }
        }
    }

    pub fn fps(self) -> f64 {
        if self.num == 0 || self.den == 0 {
            0.0
        } else {
            f64::from(self.den) / f64::from(self.num)
        }
    }

    pub fn fps_rounded(self) -> u32 {
        self.fps().round() as u32
    }

    pub fn fps_label(self) -> String {
        let fps = self.fps();
        if (fps - fps.round()).abs() < 0.05 {
            format!("{:.0} fps", fps.round())
        } else {
            format!("{fps:.2} fps")
        }
    }
}

impl Default for Fraction {
    fn default() -> Self {
        Self::from_fps(30)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColorSpace {
    #[default]
    Default,
    Srgb,
    Bt601,
    Bt709,
    Bt2020,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColorRange {
    #[default]
    Default,
    Limited,
    Full,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColorInfo {
    pub space: ColorSpace,
    pub range: ColorRange,
}

impl ColorInfo {
    pub fn effective_is_bt709(self, height: u32) -> bool {
        match self.space {
            ColorSpace::Bt709 | ColorSpace::Bt2020 => true,
            ColorSpace::Bt601 | ColorSpace::Srgb => false,
            ColorSpace::Default => height >= 720,
        }
    }

    pub fn effective_is_full_range(self, fourcc: PixelFormat) -> bool {
        match self.range {
            ColorRange::Full => true,
            ColorRange::Limited => false,
            ColorRange::Default => matches!(
                fourcc,
                PixelFormat::Mjpeg
                    | PixelFormat::Rgb24
                    | PixelFormat::Bgr24
                    | PixelFormat::Rgba
                    | PixelFormat::Bgra
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameFormat {
    pub fourcc: PixelFormat,
    pub width: u32,
    pub height: u32,
    pub interval: Fraction,
    pub colorspace: ColorInfo,
}

impl FrameFormat {
    pub fn new(fourcc: PixelFormat, width: u32, height: u32, fps: u32) -> Self {
        Self {
            fourcc,
            width,
            height,
            interval: Fraction::from_fps(fps),
            colorspace: ColorInfo::default(),
        }
    }
}

impl fmt::Display for FrameFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}×{} {} @ {}",
            self.width,
            self.height,
            self.fourcc,
            self.interval.fps_label()
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeCaps {
    pub width: u32,
    pub height: u32,
    pub intervals: Vec<Fraction>,
    pub stepwise: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatCaps {
    pub fourcc: PixelFormat,
    pub description: String,
    pub sizes: Vec<SizeCaps>,
}

/// Picks a sensible default format from a device's capabilities (preferring 1280×720@30 MJPEG/NV12/YUYV).
pub fn choose_preferred_format(caps: &[FormatCaps]) -> Option<FrameFormat> {
    let mut best: Option<(i64, FrameFormat)> = None;
    for fmt in caps {
        if !fmt.fourcc.is_supported_by_pipeline() {
            continue;
        }
        let fmt_score: i64 = match fmt.fourcc {
            PixelFormat::Mjpeg => 300,
            PixelFormat::Nv12 | PixelFormat::Yu12 => 260,
            PixelFormat::Yuyv | PixelFormat::Uyvy => 220,
            PixelFormat::Bgra | PixelFormat::Rgba => 200,
            _ => 100,
        };
        for size in &fmt.sizes {
            let res_score: i64 = match (size.width, size.height) {
                (1280, 720) => 500,
                (1920, 1080) => 450,
                (640, 480) => 350,
                (640, 360) => 320,
                (w, h) if w <= 1920 && h <= 1080 => (w.min(1280) as i64) / 4,
                _ => 50,
            };
            let intervals = if size.intervals.is_empty() {
                vec![Fraction::from_fps(30)]
            } else {
                size.intervals.clone()
            };
            for &interval in &intervals {
                let fps = interval.fps();
                let fps_score: i64 = if (fps - 30.0).abs() < 1.5 {
                    300
                } else if (fps - 60.0).abs() < 1.5 {
                    280
                } else if fps >= 24.0 {
                    200
                } else {
                    (fps as i64) * 5
                };
                let total = fmt_score + res_score + fps_score;
                let candidate = FrameFormat {
                    fourcc: fmt.fourcc,
                    width: size.width,
                    height: size.height,
                    interval,
                    colorspace: ColorInfo::default(),
                };
                if best.as_ref().is_none_or(|(s, _)| total > *s) {
                    best = Some((total, candidate));
                }
            }
        }
    }
    best.map(|(_, f)| f)
}
