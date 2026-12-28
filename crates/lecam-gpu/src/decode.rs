use anyhow::{Context, Result, bail};
use lecam_core::{Frame, PixelFormat};

pub struct DecodedYuv<'a> {
    pub width: u32,
    pub height: u32,
    pub y_plane: &'a [u8],
    pub y_stride: u32,
    pub y_height: u32,
    pub u_plane: &'a [u8],
    pub v_plane: &'a [u8],
    pub uv_stride: u32,
    pub uv_height: u32,
    pub is_gray: bool,
}

pub struct MjpegDecoder {
    #[cfg(feature = "turbojpeg")]
    tj: Option<turbojpeg::Decompressor>,
    scratch_yuv: Vec<u8>,
    scratch_rgb: Vec<u8>,
}

impl MjpegDecoder {
    pub fn new() -> Self {
        #[cfg(feature = "turbojpeg")]
        let tj = turbojpeg::Decompressor::new().ok().map(|mut d| {
            d.set_accept_warnings(true);
            d
        });

        Self {
            #[cfg(feature = "turbojpeg")]
            tj,
            scratch_yuv: Vec::new(),
            scratch_rgb: Vec::new(),
        }
    }

    #[cfg(feature = "turbojpeg")]
    pub fn decode_to_yuv_planes(&mut self, jpeg: &[u8]) -> Result<DecodedYuv<'_>> {
        let Some(tj) = self.tj.as_mut() else {
            bail!("turbojpeg decompressor unavailable");
        };
        let header = tj
            .read_header(jpeg)
            .context("turbojpeg read_header failed")?;
        let align = 4usize;
        let len = turbojpeg::yuv_pixels_len(header.width, align, header.height, header.subsamp)
            .context("turbojpeg yuv_pixels_len failed")?;
        self.scratch_yuv.resize(len, 128);

        let yuv_img = turbojpeg::YuvImage {
            pixels: self.scratch_yuv.as_mut_slice(),
            width: header.width,
            align,
            height: header.height,
            subsamp: header.subsamp,
        };
        let (y_stride, y_h) = yuv_img.y_size();
        let is_gray = header.subsamp == turbojpeg::Subsamp::Gray;
        let (uv_stride, uv_h) = if is_gray {
            (1usize, 1usize)
        } else {
            yuv_img.uv_size()
        };

        tj.decompress_to_yuv(jpeg, yuv_img)
            .context("turbojpeg decompress_to_yuv failed")?;

        let y_bytes = y_stride * y_h;
        let uv_bytes = if is_gray { 0 } else { uv_stride * uv_h };
        let y_plane = &self.scratch_yuv[..y_bytes];
        let (u_plane, v_plane) = if is_gray {
            (&[128u8][..], &[128u8][..])
        } else {
            let u = &self.scratch_yuv[y_bytes..y_bytes + uv_bytes];
            let v = &self.scratch_yuv[y_bytes + uv_bytes..y_bytes + uv_bytes * 2];
            (u, v)
        };

        Ok(DecodedYuv {
            width: header.width as u32,
            height: header.height as u32,
            y_plane,
            y_stride: y_stride as u32,
            y_height: y_h as u32,
            u_plane,
            v_plane,
            uv_stride: uv_stride as u32,
            uv_height: uv_h as u32,
            is_gray,
        })
    }

    pub fn decode_to_bgra(&mut self, jpeg: &[u8], out: &mut Vec<u8>) -> Result<(u32, u32)> {
        #[cfg(feature = "turbojpeg")]
        if let Some(tj) = self.tj.as_mut()
            && let Ok(header) = tj.read_header(jpeg)
        {
            let pitch = header.width * 4;
            out.resize(pitch * header.height, 0);
            let img = turbojpeg::Image {
                pixels: out.as_mut_slice(),
                width: header.width,
                pitch,
                height: header.height,
                format: turbojpeg::PixelFormat::BGRA,
            };
            if tj.decompress(jpeg, img).is_ok() {
                return Ok((header.width as u32, header.height as u32));
            }
        }

        // Pure-Rust fallback via zune-jpeg
        let mut decoder = zune_jpeg::JpegDecoder::new(std::io::Cursor::new(jpeg));
        decoder
            .decode_headers()
            .context("zune-jpeg decode_headers failed")?;
        let (w, h) = decoder.dimensions().context("missing JPEG dimensions")?;
        self.scratch_rgb = decoder.decode().context("zune-jpeg decode failed")?;
        out.resize(w * h * 4, 255);
        if self.scratch_rgb.len() >= w * h * 3 {
            for (rgb, bgra) in self
                .scratch_rgb
                .as_chunks::<3>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<4>().0)
            {
                *bgra = [rgb[2], rgb[1], rgb[0], 255];
            }
        } else {
            for (&g, bgra) in self.scratch_rgb.iter().zip(out.as_chunks_mut::<4>().0) {
                *bgra = [g, g, g, 255];
            }
        }
        Ok((w as u32, h as u32))
    }
}

impl Default for MjpegDecoder {
    fn default() -> Self {
        Self::new()
    }
}

/// CPU fallback converter producing tight BGRA8 pixels from any supported `Frame`.
pub fn cpu_frame_to_bgra(
    decoder: &mut MjpegDecoder,
    frame: &Frame,
    out: &mut Vec<u8>,
) -> Result<(u32, u32)> {
    let w = frame.format.width as usize;
    let h = frame.format.height as usize;
    match frame.format.fourcc {
        PixelFormat::Mjpeg => decoder.decode_to_bgra(&frame.data, out),
        PixelFormat::Bgra => {
            let needed = w * h * 4;
            if frame.data.len() < needed {
                bail!("truncated BGRA frame");
            }
            out.clear();
            out.extend_from_slice(&frame.data[..needed]);
            Ok((w as u32, h as u32))
        }
        PixelFormat::Rgba => {
            let needed = w * h * 4;
            if frame.data.len() < needed {
                bail!("truncated RGBA frame");
            }
            out.resize(needed, 255);
            for (src, dst) in frame.data[..needed]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<4>().0)
            {
                *dst = [src[2], src[1], src[0], src[3]];
            }
            Ok((w as u32, h as u32))
        }
        PixelFormat::Rgb24 | PixelFormat::Bgr24 => {
            let needed = w * h * 3;
            if frame.data.len() < needed {
                bail!("truncated RGB24/BGR24 frame");
            }
            let is_bgr = frame.format.fourcc == PixelFormat::Bgr24;
            out.resize(w * h * 4, 255);
            for (src, dst) in frame.data[..needed]
                .as_chunks::<3>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<4>().0)
            {
                *dst = if is_bgr {
                    [src[0], src[1], src[2], 255]
                } else {
                    [src[2], src[1], src[0], 255]
                };
            }
            Ok((w as u32, h as u32))
        }
        PixelFormat::Yuyv | PixelFormat::Uyvy => {
            let needed = w * h * 2;
            if frame.data.len() < needed {
                bail!("truncated YUYV/UYVY frame");
            }
            let is_yuyv = frame.format.fourcc == PixelFormat::Yuyv;
            out.resize(w * h * 4, 255);
            for (m, dst_pair) in frame.data[..needed]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<8>().0)
            {
                let (y0, u, y1, v) = if is_yuyv {
                    (m[0], m[1], m[2], m[3])
                } else {
                    (m[1], m[0], m[3], m[2])
                };
                let [b0, g0, r0] = yuv_to_bgr_bt601(y0, u, v);
                let [b1, g1, r1] = yuv_to_bgr_bt601(y1, u, v);
                *dst_pair = [b0, g0, r0, 255, b1, g1, r1, 255];
            }
            Ok((w as u32, h as u32))
        }
        PixelFormat::Nv12 => {
            let y_len = w * h;
            let needed = y_len + (y_len / 2);
            if frame.data.len() < needed {
                bail!("truncated NV12 frame");
            }
            let (y_plane, uv_plane) = frame.data.split_at(y_len);
            out.resize(w * h * 4, 255);
            for y in 0..h {
                for x in 0..w {
                    let yv = y_plane[y * w + x];
                    let uv_idx = (y / 2) * w + (x & !1);
                    let u = uv_plane[uv_idx];
                    let v = uv_plane[uv_idx + 1];
                    let [b, g, r] = yuv_to_bgr_bt601(yv, u, v);
                    let dst_idx = (y * w + x) * 4;
                    out[dst_idx..dst_idx + 4].copy_from_slice(&[b, g, r, 255]);
                }
            }
            Ok((w as u32, h as u32))
        }
        PixelFormat::Yu12 | PixelFormat::Yv12 => {
            let y_len = w * h;
            let c_len = (w / 2) * (h / 2);
            if frame.data.len() < y_len + c_len * 2 {
                bail!("truncated I420/YV12 frame");
            }
            let y_plane = &frame.data[..y_len];
            let p1 = &frame.data[y_len..y_len + c_len];
            let p2 = &frame.data[y_len + c_len..y_len + c_len * 2];
            let (u_plane, v_plane) = if frame.format.fourcc == PixelFormat::Yu12 {
                (p1, p2)
            } else {
                (p2, p1)
            };
            out.resize(w * h * 4, 255);
            let cw = w / 2;
            for y in 0..h {
                for x in 0..w {
                    let yv = y_plane[y * w + x];
                    let c_idx = (y / 2) * cw + (x / 2);
                    let [b, g, r] = yuv_to_bgr_bt601(yv, u_plane[c_idx], v_plane[c_idx]);
                    let dst_idx = (y * w + x) * 4;
                    out[dst_idx..dst_idx + 4].copy_from_slice(&[b, g, r, 255]);
                }
            }
            Ok((w as u32, h as u32))
        }
        PixelFormat::Grey => {
            let needed = w * h;
            if frame.data.len() < needed {
                bail!("truncated GREY frame");
            }
            out.resize(w * h * 4, 255);
            for (&yv, dst) in frame.data[..needed].iter().zip(out.as_chunks_mut::<4>().0) {
                *dst = [yv, yv, yv, 255];
            }
            Ok((w as u32, h as u32))
        }
        other => bail!("unsupported CPU conversion format {other}"),
    }
}

#[inline]
fn yuv_to_bgr_bt601(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c = (i32::from(y) - 16).max(0);
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    let r = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
    let g = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
    let b = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
    [b, g, r]
}

/// Converts BGRA8 bytes into NV12 (`width * height * 3 / 2`) for recorder/virtual-cam sinks.
pub fn bgra_to_nv12(bgra: &[u8], width: u32, height: u32, out: &mut Vec<u8>) {
    let w = (width & !1) as usize;
    let h = (height & !1) as usize;
    let src_w = width as usize;
    let y_size = w * h;
    out.resize(y_size + (y_size / 2), 128);
    let (y_plane, uv_plane) = out.split_at_mut(y_size);

    for y in 0..h {
        for x in 0..w {
            let s = (y * src_w + x) * 4;
            let b = i32::from(bgra[s]);
            let g = i32::from(bgra[s + 1]);
            let r = i32::from(bgra[s + 2]);
            let yv = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8;
            y_plane[y * w + x] = yv;
            if (y & 1) == 0 && (x & 1) == 0 {
                let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
                let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
                let uv_idx = (y / 2) * w + x;
                uv_plane[uv_idx] = u;
                uv_plane[uv_idx + 1] = v;
            }
        }
    }
}

/// Converts BGRA8 bytes into YUYV (`width * height * 2`) for `v4l2loopback` / PipeWire sinks.
pub fn bgra_to_yuyv(bgra: &[u8], width: u32, height: u32, out: &mut Vec<u8>) {
    let w = (width & !1) as usize;
    let h = height as usize;
    let src_w = width as usize;
    out.resize(w * h * 2, 128);

    for y in 0..h {
        for mx in 0..(w / 2) {
            let x0 = mx * 2;
            let s0 = (y * src_w + x0) * 4;
            let s1 = s0 + 4;
            let (b0, g0, r0) = (
                i32::from(bgra[s0]),
                i32::from(bgra[s0 + 1]),
                i32::from(bgra[s0 + 2]),
            );
            let (b1, g1, r1) = (
                i32::from(bgra[s1]),
                i32::from(bgra[s1 + 1]),
                i32::from(bgra[s1 + 2]),
            );
            let y0 = (((66 * r0 + 129 * g0 + 25 * b0 + 128) >> 8) + 16).clamp(16, 235) as u8;
            let y1 = (((66 * r1 + 129 * g1 + 25 * b1 + 128) >> 8) + 16).clamp(16, 235) as u8;
            let ra = (r0 + r1) >> 1;
            let ga = (g0 + g1) >> 1;
            let ba = (b0 + b1) >> 1;
            let u = (((-38 * ra - 74 * ga + 112 * ba + 128) >> 8) + 128).clamp(16, 240) as u8;
            let v = (((112 * ra - 94 * ga - 18 * ba + 128) >> 8) + 128).clamp(16, 240) as u8;
            let d = (y * (w / 2) + mx) * 4;
            out[d..d + 4].copy_from_slice(&[y0, u, y1, v]);
        }
    }
}
