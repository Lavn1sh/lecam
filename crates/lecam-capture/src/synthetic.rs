use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};
use crossbeam_channel::Receiver;
use lecam_core::{
    BackendKind, ColorInfo, ColorRange, ColorSpace, ControlDesc, ControlFlags, ControlGroup,
    ControlKind, DeviceId, DeviceInfo, FormatCaps, Fraction, Frame, FrameFormat, FramePool,
    MenuItem, PixelFormat, SizeCaps,
};
use parking_lot::Mutex;

use crate::{
    CaptureBackend, CaptureDevice, CaptureEvent, FrameSink, HotplugEvent, StreamHandle,
    v4l2::monotonic_now,
};

pub const SYNTHETIC_DEVICE_ID: &str = "synthetic-test-pattern";

pub struct SyntheticBackend;

impl SyntheticBackend {
    pub fn device_info() -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::new(SYNTHETIC_DEVICE_ID),
            path: "synthetic://0".to_owned(),
            name: "LeCam Test Pattern Generator".to_owned(),
            driver: "lecam-synthetic".to_owned(),
            bus_info: "virtual:test0".to_owned(),
            driver_version: env!("CARGO_PKG_VERSION").to_owned(),
            capabilities: vec!["VIDEO_CAPTURE".to_owned(), "STREAMING".to_owned()],
            usb_vendor_id: None,
            usb_product_id: None,
            serial: Some("TEST0001".to_owned()),
            media_node: None,
            backend: BackendKind::Synthetic,
            is_loopback: false,
        }
    }
}

impl CaptureBackend for SyntheticBackend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>> {
        Ok(vec![Self::device_info()])
    }

    fn open(&self, id: &DeviceId) -> Result<Box<dyn CaptureDevice>> {
        if id.as_str() != SYNTHETIC_DEVICE_ID && id.as_str() != "synthetic://0" {
            bail!("unknown synthetic device id '{id}'");
        }
        Ok(Box::new(SyntheticDevice::new()))
    }

    fn hotplug(&self) -> Option<Receiver<HotplugEvent>> {
        None
    }
}

#[derive(Clone)]
struct SynthState {
    brightness: i64,
    auto_exposure: i64,
    exposure_time: i64,
}

pub struct SyntheticDevice {
    info: DeviceInfo,
    state: Arc<Mutex<SynthState>>,
}

impl SyntheticDevice {
    pub fn new() -> Self {
        Self {
            info: SyntheticBackend::device_info(),
            state: Arc::new(Mutex::new(SynthState {
                brightness: 128,
                auto_exposure: 3,
                exposure_time: 156,
            })),
        }
    }
}

impl Default for SyntheticDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureDevice for SyntheticDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        Ok(vec![
            FormatCaps {
                fourcc: PixelFormat::Yuyv,
                description: "YUYV 4:2:2 (Synthetic)".to_owned(),
                sizes: vec![
                    SizeCaps {
                        width: 640,
                        height: 480,
                        intervals: vec![Fraction::from_fps(30), Fraction::from_fps(60)],
                        stepwise: false,
                    },
                    SizeCaps {
                        width: 1280,
                        height: 720,
                        intervals: vec![Fraction::from_fps(30), Fraction::from_fps(60)],
                        stepwise: false,
                    },
                ],
            },
            FormatCaps {
                fourcc: PixelFormat::Nv12,
                description: "NV12 4:2:0 (Synthetic)".to_owned(),
                sizes: vec![SizeCaps {
                    width: 1280,
                    height: 720,
                    intervals: vec![Fraction::from_fps(30)],
                    stepwise: false,
                }],
            },
        ])
    }

    fn controls(&mut self) -> Result<Vec<ControlDesc>> {
        let st = self.state.lock().clone();
        let exp_flags = if st.auto_exposure == 3 {
            ControlFlags::INACTIVE | ControlFlags::SLIDER
        } else {
            ControlFlags::SLIDER
        };
        Ok(vec![
            ControlDesc {
                id: 1,
                slug: "brightness".to_owned(),
                name: "Brightness".to_owned(),
                kind: ControlKind::Integer {
                    min: 0,
                    max: 255,
                    step: 1,
                },
                default: 128,
                value: st.brightness,
                flags: ControlFlags::SLIDER,
                group: ControlGroup::Image,
                is_software: false,
            },
            ControlDesc {
                id: 2,
                slug: "auto_exposure".to_owned(),
                name: "Auto Exposure".to_owned(),
                kind: ControlKind::Menu(vec![
                    MenuItem {
                        index: 1,
                        label: "Manual Mode".to_owned(),
                    },
                    MenuItem {
                        index: 3,
                        label: "Aperture Priority Mode".to_owned(),
                    },
                ]),
                default: 3,
                value: st.auto_exposure,
                flags: ControlFlags::empty(),
                group: ControlGroup::Exposure,
                is_software: false,
            },
            ControlDesc {
                id: 3,
                slug: "exposure_time_absolute".to_owned(),
                name: "Exposure Time (Absolute)".to_owned(),
                kind: ControlKind::Integer {
                    min: 10,
                    max: 2500,
                    step: 1,
                },
                default: 156,
                value: st.exposure_time,
                flags: exp_flags,
                group: ControlGroup::Exposure,
                is_software: false,
            },
        ])
    }

    fn get_control(&self, id: u32) -> Result<i64> {
        let st = self.state.lock();
        match id {
            1 => Ok(st.brightness),
            2 => Ok(st.auto_exposure),
            3 => Ok(st.exposure_time),
            _ => bail!("unknown synthetic control {id}"),
        }
    }

    fn set_control(&self, id: u32, value: i64) -> Result<i64> {
        let mut st = self.state.lock();
        match id {
            1 => {
                st.brightness = value.clamp(0, 255);
                Ok(st.brightness)
            }
            2 => {
                st.auto_exposure = if value == 1 { 1 } else { 3 };
                Ok(st.auto_exposure)
            }
            3 => {
                st.exposure_time = value.clamp(10, 2500);
                Ok(st.exposure_time)
            }
            _ => bail!("unknown synthetic control {id}"),
        }
    }

    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        let negotiated = FrameFormat {
            fourcc: if matches!(fmt.fourcc, PixelFormat::Nv12) {
                PixelFormat::Nv12
            } else {
                PixelFormat::Yuyv
            },
            width: fmt.width.max(64),
            height: fmt.height.max(64),
            interval: fmt.interval,
            colorspace: ColorInfo {
                space: ColorSpace::Bt709,
                range: ColorRange::Limited,
            },
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let state = Arc::clone(&self.state);

        let join = thread::Builder::new()
            .name("lecam-synthetic-cam".to_owned())
            .spawn(move || {
                let pool = FramePool::new(8);
                let fps = negotiated.interval.fps().clamp(1.0, 240.0);
                let period = Duration::from_secs_f64(1.0 / fps);
                let mut next_tick = Instant::now();
                let mut seq = 0u64;

                while !stop_worker.load(Ordering::Relaxed) {
                    let brightness = state.lock().brightness;
                    let frame_buf = render_synthetic_frame(&pool, negotiated, seq, brightness);
                    (sink)(CaptureEvent::Frame(Frame {
                        format: negotiated,
                        data: frame_buf,
                        ts: monotonic_now(),
                        seq,
                    }));
                    seq += 1;
                    next_tick += period;
                    let now = Instant::now();
                    if next_tick > now {
                        thread::sleep(next_tick - now);
                    } else {
                        next_tick = now;
                    }
                }
            })?;

        Ok(StreamHandle::new(
            negotiated,
            move || stop.store(true, Ordering::Relaxed),
            join,
        ))
    }
}

fn render_synthetic_frame(
    pool: &FramePool,
    fmt: FrameFormat,
    seq: u64,
    brightness: i64,
) -> lecam_core::PooledBuf {
    let w = fmt.width as usize;
    let h = fmt.height as usize;
    let luma_offset = (brightness - 128).clamp(-100, 100) as i32;

    // SMPTE-inspired YCbCr bars (BT.709 limited range)
    const BARS: [(u8, u8, u8); 7] = [
        (215, 128, 128), // White
        (199, 32, 137),  // Yellow
        (168, 155, 32),  // Cyan
        (152, 59, 41),   // Green
        (79, 197, 215),  // Magenta
        (63, 101, 224),  // Red
        (32, 224, 119),  // Blue
    ];

    let cx = ((seq as usize * 6) % w.max(1)) as i32;
    let cy = (h / 2) as i32;
    let rad2 = ((h.min(w) / 8).max(8) as i32).pow(2);

    match fmt.fourcc {
        PixelFormat::Nv12 => {
            let mut buf = pool.acquire(w * h + (w * h / 2));
            let (y_plane, uv_plane) = buf.split_at_mut(w * h);
            for y in 0..h {
                for x in 0..w {
                    let bar = BARS[(x * BARS.len()) / w];
                    let dx = x as i32 - cx;
                    let dy = y as i32 - cy;
                    let in_dot = dx * dx + dy * dy <= rad2;
                    let raw_y = if in_dot { 235 } else { i32::from(bar.0) };
                    y_plane[y * w + x] = (raw_y + luma_offset).clamp(16, 235) as u8;
                    if (y & 1) == 0 && (x & 1) == 0 {
                        let uv_idx = (y / 2) * w + x;
                        uv_plane[uv_idx] = if in_dot { 90 } else { bar.1 };
                        uv_plane[uv_idx + 1] = if in_dot { 210 } else { bar.2 };
                    }
                }
            }
            buf
        }
        _ => {
            let mut buf = pool.acquire(w * h * 2);
            for y in 0..h {
                for mx in 0..(w / 2) {
                    let x0 = mx * 2;
                    let bar = BARS[(x0 * BARS.len()) / w];
                    let dx = x0 as i32 - cx;
                    let dy = y as i32 - cy;
                    let in_dot = dx * dx + dy * dy <= rad2;
                    let yv = ((if in_dot { 235 } else { i32::from(bar.0) }) + luma_offset)
                        .clamp(16, 235) as u8;
                    let u = if in_dot { 90 } else { bar.1 };
                    let v = if in_dot { 210 } else { bar.2 };
                    let base = (y * (w / 2) + mx) * 4;
                    buf[base] = yv;
                    buf[base + 1] = u;
                    buf[base + 2] = yv;
                    buf[base + 3] = v;
                }
            }
            buf
        }
    }
}
