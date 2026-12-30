//! Native macOS AVFoundation camera capture, hardware controls, and ScreenCaptureKit desktop
//! capture backend (backed by `src/macos_avf.m` via C ABI).

use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char, c_void},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Receiver, bounded};
use lecam_core::{
    BackendKind, ColorInfo, ControlDesc, ControlFlags, ControlGroup, ControlKind, DeviceId,
    DeviceInfo, FormatCaps, Fraction, Frame, FrameFormat, FramePool, PixelFormat, SizeCaps,
    derive_device_id, slugify_control_name,
};

use crate::{
    CaptureBackend, CaptureDevice, CaptureEvent, FrameSink, HotplugEvent, StreamHandle,
    monotonic_now, parse_macos_usb_vid_pid,
};

type LeCamDeviceCb = extern "C" fn(
    ctx: *mut c_void,
    unique_id: *const c_char,
    name: *const c_char,
    model_id: *const c_char,
    manufacturer: *const c_char,
);

type LeCamFormatCb = extern "C" fn(
    ctx: *mut c_void,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    fourcc: u32,
);

type LeCamCtrlCb = extern "C" fn(
    ctx: *mut c_void,
    id: u32,
    name: *const c_char,
    is_bool: i32,
    min_val: i64,
    max_val: i64,
    step_val: i64,
    cur_val: i64,
    def_val: i64,
    inactive: i32,
);

type LeCamFrameCb = extern "C" fn(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    width: u32,
    height: u32,
    fmt_code: u32,
);

type LeCamErrCb = extern "C" fn(ctx: *mut c_void, msg: *const c_char);

unsafe extern "C" {
    fn lecam_avf_enumerate_devices(cb: LeCamDeviceCb, ctx: *mut c_void);
    fn lecam_avf_enumerate_formats(uid: *const c_char, cb: LeCamFormatCb, ctx: *mut c_void);
    fn lecam_avf_enumerate_controls(uid: *const c_char, cb: LeCamCtrlCb, ctx: *mut c_void);
    fn lecam_avf_set_control(
        uid: *const c_char,
        ctrl_id: u32,
        value: i64,
        out_value: *mut i64,
    ) -> i32;
    fn lecam_avf_start_stream(
        uid: *const c_char,
        req_w: u32,
        req_h: u32,
        req_fps: u32,
        out_w: *mut u32,
        out_h: *mut u32,
        out_fps: *mut u32,
        frame_cb: LeCamFrameCb,
        err_cb: LeCamErrCb,
        ctx: *mut c_void,
    ) -> *mut c_void;
    fn lecam_avf_stop_stream(handle: *mut c_void);
    fn lecam_sck_start_stream(
        frame_cb: LeCamFrameCb,
        err_cb: LeCamErrCb,
        ctx: *mut c_void,
    ) -> *mut c_void;
    fn lecam_sck_stop_stream(handle: *mut c_void);
}

unsafe fn cstr_lossy(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

extern "C" fn on_device_enumerated(
    ctx: *mut c_void,
    unique_id: *const c_char,
    name: *const c_char,
    model_id: *const c_char,
    manufacturer: *const c_char,
) {
    let out = unsafe { &mut *(ctx as *mut Vec<DeviceInfo>) };
    let uid = unsafe { cstr_lossy(unique_id) };
    if uid.is_empty() {
        return;
    }
    let name_s = unsafe { cstr_lossy(name) };
    let model_s = unsafe { cstr_lossy(model_id) };
    let mfg_s = unsafe { cstr_lossy(manufacturer) };
    let (vid, pid) = parse_macos_usb_vid_pid(&model_s);
    let vid_s = vid.map(|v| format!("{v:04x}"));
    let pid_s = pid.map(|p| format!("{p:04x}"));
    let id = derive_device_id(
        vid_s.as_deref(),
        pid_s.as_deref(),
        Some(&uid),
        Some(&uid),
        "AVFoundation",
        &uid,
    );
    let is_loopback = name_s.to_ascii_lowercase().contains("lecam virtual camera");

    out.push(DeviceInfo {
        id,
        path: uid,
        name: if name_s.is_empty() {
            "macOS Camera".to_owned()
        } else {
            name_s
        },
        driver: "avfoundation".to_owned(),
        bus_info: if mfg_s.is_empty() {
            "macOS AVFoundation".to_owned()
        } else {
            mfg_s
        },
        driver_version: "AVFoundation".to_owned(),
        capabilities: vec!["VIDEO_CAPTURE".to_owned(), "STREAMING".to_owned()],
        usb_vendor_id: vid,
        usb_product_id: pid,
        serial: None,
        media_node: None,
        backend: BackendKind::AvFoundation,
        is_loopback,
    });
}

pub struct AvFoundationBackend;

impl AvFoundationBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for AvFoundationBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for AvFoundationBackend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>> {
        let mut out: Vec<DeviceInfo> = Vec::new();
        unsafe {
            lecam_avf_enumerate_devices(on_device_enumerated, (&raw mut out).cast::<c_void>());
        }
        Ok(out)
    }

    fn open(&self, id: &DeviceId) -> Result<Box<dyn CaptureDevice>> {
        let info = self
            .enumerate()?
            .into_iter()
            .find(|d| &d.id == id || d.path == id.as_str())
            .ok_or_else(|| anyhow!("macOS AVFoundation device not found: {id}"))?;
        Ok(Box::new(AvFoundationDevice::new(info)))
    }

    fn hotplug(&self) -> Option<Receiver<HotplugEvent>> {
        let (tx, rx) = bounded(4);
        let _ = thread::Builder::new()
            .name("lecam-macos-hotplug".to_owned())
            .spawn(move || {
                let mut prev: Vec<String> = AvFoundationBackend::new()
                    .enumerate()
                    .map(|v| v.into_iter().map(|d| d.path).collect())
                    .unwrap_or_default();
                prev.sort();
                loop {
                    thread::sleep(Duration::from_millis(1500));
                    let mut cur: Vec<String> = AvFoundationBackend::new()
                        .enumerate()
                        .map(|v| v.into_iter().map(|d| d.path).collect())
                        .unwrap_or_default();
                    cur.sort();
                    if cur != prev {
                        prev = cur;
                        if tx.send(HotplugEvent::Changed).is_err() {
                            break;
                        }
                    }
                }
            });
        Some(rx)
    }
}

struct StreamCallbackState {
    pool: FramePool,
    sink: FrameSink,
    fps: u32,
    seq: AtomicU64,
}

extern "C" fn on_native_frame(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    width: u32,
    height: u32,
    fmt_code: u32,
) {
    if ctx.is_null() || data.is_null() || len == 0 {
        return;
    }
    let state = unsafe { &*(ctx as *const StreamCallbackState) };
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    let fourcc = if fmt_code == 2 {
        PixelFormat::Bgra
    } else {
        PixelFormat::Nv12
    };
    let pooled = state.pool.acquire_from_slice(bytes);
    let seq = state.seq.fetch_add(1, Ordering::Relaxed) + 1;
    (state.sink)(CaptureEvent::Frame(Frame {
        format: FrameFormat {
            fourcc,
            width,
            height,
            interval: Fraction::from_fps(state.fps.max(1)),
            colorspace: ColorInfo::default(),
        },
        data: pooled,
        ts: monotonic_now(),
        seq,
    }));
}

extern "C" fn on_native_error(ctx: *mut c_void, msg: *const c_char) {
    if ctx.is_null() {
        return;
    }
    let state = unsafe { &*(ctx as *const StreamCallbackState) };
    let text = unsafe { cstr_lossy(msg) };
    (state.sink)(CaptureEvent::Error(if text.is_empty() {
        "macOS capture error".to_owned()
    } else {
        text
    }));
}

extern "C" fn on_format_enumerated(
    ctx: *mut c_void,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    _fourcc: u32,
) {
    let map = unsafe { &mut *(ctx as *mut BTreeMap<(u32, u32), Vec<Fraction>>) };
    let iv = if fps_num > 0 && fps_den > 0 {
        Fraction::new(fps_den, fps_num)
    } else {
        Fraction::from_fps(30)
    };
    let list = map.entry((width & !1, height & !1)).or_default();
    if !list.contains(&iv) {
        list.push(iv);
    }
}

extern "C" fn on_control_enumerated(
    ctx: *mut c_void,
    id: u32,
    name: *const c_char,
    is_bool: i32,
    min_val: i64,
    max_val: i64,
    step_val: i64,
    cur_val: i64,
    def_val: i64,
    inactive: i32,
) {
    let out = unsafe { &mut *(ctx as *mut Vec<ControlDesc>) };
    let label = unsafe { cstr_lossy(name) };
    let group = match id {
        1001 => ControlGroup::Exposure,
        1002 => ControlGroup::Focus,
        1003 => ControlGroup::WhiteBalance,
        _ => ControlGroup::Other,
    };
    let kind = if is_bool != 0 {
        ControlKind::Boolean
    } else {
        ControlKind::Integer {
            min: min_val,
            max: max_val,
            step: step_val.max(1),
        }
    };
    let mut flags = ControlFlags::empty();
    if inactive != 0 {
        flags.insert(ControlFlags::INACTIVE);
    }
    out.push(ControlDesc {
        id,
        slug: slugify_control_name(&label),
        name: label,
        group,
        kind,
        value: cur_val,
        default: def_val,
        flags,
        is_software: false,
    });
}

pub struct AvFoundationDevice {
    info: DeviceInfo,
    pool: FramePool,
}

impl AvFoundationDevice {
    pub fn new(info: DeviceInfo) -> Self {
        Self {
            info,
            pool: FramePool::new(4),
        }
    }
}

impl CaptureDevice for AvFoundationDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        let uid_c = CString::new(self.info.path.as_str()).context("invalid device UID")?;
        let mut by_size: BTreeMap<(u32, u32), Vec<Fraction>> = BTreeMap::new();
        unsafe {
            lecam_avf_enumerate_formats(
                uid_c.as_ptr(),
                on_format_enumerated,
                (&raw mut by_size).cast::<c_void>(),
            );
        }
        let sizes = by_size
            .into_iter()
            .map(|((width, height), mut intervals)| {
                intervals.sort_by(|a, b| {
                    b.fps()
                        .partial_cmp(&a.fps())
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                SizeCaps {
                    width,
                    height,
                    intervals,
                    stepwise: false,
                }
            })
            .collect();
        Ok(vec![FormatCaps {
            fourcc: PixelFormat::Nv12,
            description: "NV12 (AVFoundation)".to_owned(),
            sizes,
        }])
    }

    fn controls(&mut self) -> Result<Vec<ControlDesc>> {
        let uid_c = CString::new(self.info.path.as_str()).context("invalid device UID")?;
        let mut out = Vec::new();
        unsafe {
            lecam_avf_enumerate_controls(
                uid_c.as_ptr(),
                on_control_enumerated,
                (&raw mut out).cast::<c_void>(),
            );
        }
        Ok(out)
    }

    fn get_control(&self, id: u32) -> Result<i64> {
        let uid_c = CString::new(self.info.path.as_str()).context("invalid device UID")?;
        let mut out: Vec<ControlDesc> = Vec::new();
        unsafe {
            lecam_avf_enumerate_controls(
                uid_c.as_ptr(),
                on_control_enumerated,
                (&raw mut out).cast::<c_void>(),
            );
        }
        out.into_iter()
            .find(|c| c.id == id)
            .map(|c| c.value)
            .ok_or_else(|| anyhow!("unknown macOS AVFoundation control id {id}"))
    }

    fn set_control(&self, id: u32, value: i64) -> Result<i64> {
        let uid_c = CString::new(self.info.path.as_str()).context("invalid device UID")?;
        let mut out_val = value;
        let rc = unsafe { lecam_avf_set_control(uid_c.as_ptr(), id, value, &mut out_val) };
        if rc != 0 {
            bail!("AVFoundation set_control({id}) failed with code {rc}");
        }
        Ok(out_val)
    }

    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        let uid_c = CString::new(self.info.path.as_str()).context("invalid device UID")?;
        let req_fps = fmt.interval.fps_rounded().max(1);
        let state = Box::new(StreamCallbackState {
            pool: self.pool.clone(),
            sink,
            fps: req_fps,
            seq: AtomicU64::new(0),
        });
        let state_ptr = Box::into_raw(state);

        let mut out_w = fmt.width;
        let mut out_h = fmt.height;
        let mut out_fps = req_fps;
        let handle = unsafe {
            lecam_avf_start_stream(
                uid_c.as_ptr(),
                fmt.width,
                fmt.height,
                req_fps,
                &mut out_w,
                &mut out_h,
                &mut out_fps,
                on_native_frame,
                on_native_error,
                state_ptr.cast::<c_void>(),
            )
        };
        if handle.is_null() {
            unsafe {
                drop(Box::from_raw(state_ptr));
            }
            bail!(
                "Failed starting macOS AVFoundation stream on {}",
                self.info.name
            );
        }

        let negotiated = FrameFormat {
            fourcc: PixelFormat::Nv12,
            width: out_w.max(16),
            height: out_h.max(16),
            interval: Fraction::from_fps(out_fps.max(1)),
            colorspace: ColorInfo::default(),
        };

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle_raw = handle as usize;
        let state_raw = state_ptr as usize;

        let join = thread::Builder::new()
            .name("lecam-avf-guard".to_owned())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(40));
                }
                unsafe {
                    lecam_avf_stop_stream(handle_raw as *mut c_void);
                    drop(Box::from_raw(state_raw as *mut StreamCallbackState));
                }
            })
            .context("failed spawning macOS AVFoundation stream guard")?;

        Ok(StreamHandle::new(
            negotiated,
            move || stop.store(true, Ordering::Release),
            join,
        ))
    }
}

/// Starts native macOS ScreenCaptureKit desktop capture emitting 30 fps BGRA frames into `pool`.
pub fn start_macos_screencast(
    fmt: &FrameFormat,
    pool: FramePool,
    sink: FrameSink,
) -> Result<StreamHandle> {
    let state = Box::new(StreamCallbackState {
        pool,
        sink,
        fps: 30,
        seq: AtomicU64::new(0),
    });
    let state_ptr = Box::into_raw(state);
    let handle = unsafe {
        lecam_sck_start_stream(on_native_frame, on_native_error, state_ptr.cast::<c_void>())
    };
    if handle.is_null() {
        unsafe {
            drop(Box::from_raw(state_ptr));
        }
        bail!(
            "Failed starting macOS ScreenCaptureKit stream (grant Screen Recording permission in System Settings)"
        );
    }

    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handle_raw = handle as usize;
    let state_raw = state_ptr as usize;
    let negotiated = FrameFormat {
        fourcc: PixelFormat::Bgra,
        width: fmt.width.max(16),
        height: fmt.height.max(16),
        interval: Fraction::from_fps(30),
        colorspace: ColorInfo::default(),
    };

    let join = thread::Builder::new()
        .name("lecam-sck-guard".to_owned())
        .spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(40));
            }
            unsafe {
                lecam_sck_stop_stream(handle_raw as *mut c_void);
                drop(Box::from_raw(state_raw as *mut StreamCallbackState));
            }
        })
        .context("failed spawning macOS ScreenCaptureKit stream guard")?;

    Ok(StreamHandle::new(
        negotiated,
        move || stop.store(true, Ordering::Release),
        join,
    ))
}
