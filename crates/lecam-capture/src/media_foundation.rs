//! Native Windows camera capture and hardware UVC controls powered by Microsoft Media Foundation
//! (`MFEnumDeviceSources` + `IMFSourceReader`) and DirectShow property interfaces
//! (`IAMCameraControl` + `IAMVideoProcAmp`).

use std::{
    collections::BTreeMap,
    ffi::{OsStr, c_void},
    os::windows::ffi::OsStrExt,
    sync::{
        Arc, Once,
        atomic::{AtomicBool, Ordering},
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
use parking_lot::Mutex;
use windows::{
    Win32::{
        Media::{
            DirectShow::{
                CameraControl_Exposure, CameraControl_Flags_Auto, CameraControl_Flags_Manual,
                CameraControl_Focus, CameraControl_Iris, CameraControl_Pan, CameraControl_Roll,
                CameraControl_Tilt, CameraControl_Zoom, IAMCameraControl, IAMVideoProcAmp,
                VideoProcAmp_BacklightCompensation, VideoProcAmp_Brightness, VideoProcAmp_Contrast,
                VideoProcAmp_Flags_Auto, VideoProcAmp_Flags_Manual, VideoProcAmp_Gain,
                VideoProcAmp_Gamma, VideoProcAmp_Hue, VideoProcAmp_Saturation,
                VideoProcAmp_Sharpness, VideoProcAmp_WhiteBalance,
            },
            MediaFoundation::{
                IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample,
                IMFSourceReader, MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
                MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_DEFAULT_STRIDE,
                MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_SUBTYPE,
                MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
                MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFCreateAttributes,
                MFCreateDeviceSource, MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources,
                MFSTARTUP_LITE, MFStartup, MFVideoFormat_ARGB32, MFVideoFormat_I420,
                MFVideoFormat_MJPG, MFVideoFormat_NV12, MFVideoFormat_RGB32, MFVideoFormat_YUY2,
            },
        },
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree},
    },
    core::{GUID, Interface, PCWSTR, PWSTR},
};

use crate::{
    CaptureBackend, CaptureDevice, CaptureEvent, FrameSink, HotplugEvent, StreamHandle,
    monotonic_now,
};

// Control ID space for Windows hardware controls:
// - 1001..1049: IAMCameraControl manual properties
// - 1051..1099: Synthetic Auto toggles for IAMCameraControl properties
// - 2001..2049: IAMVideoProcAmp manual properties
// - 2051..2099: Synthetic Auto toggles for IAMVideoProcAmp properties
const CAM_CTRL_BASE: u32 = 1000;
const CAM_AUTO_OFFSET: u32 = 50;
const PROC_AMP_BASE: u32 = 2000;
const PROC_AUTO_OFFSET: u32 = 50;

const FIRST_VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

static MF_INIT: Once = Once::new();

fn ensure_mf_started() -> Result<()> {
    // COM is per-thread; initialize harmlessly on each calling thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut init_err: Option<String> = None;
    MF_INIT.call_once(|| {
        if let Err(err) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
            init_err = Some(format!("MFStartup failed: {err}"));
        }
    });
    if let Some(msg) = init_err {
        bail!("{msg}");
    }
    Ok(())
}

/// Parses USB VID/PID from a Windows Media Foundation symbolic link
/// (e.g. `\\?\usb#vid_046d&pid_085c&mi_00#...`).
pub fn parse_usb_vid_pid_from_symlink(symlink: &str) -> (Option<u16>, Option<u16>) {
    crate::parse_usb_vid_pid_from_symlink(symlink)
}

fn mf_subtype_to_pixel_format(subtype: GUID) -> Option<PixelFormat> {
    if subtype == MFVideoFormat_MJPG {
        Some(PixelFormat::Mjpeg)
    } else if subtype == MFVideoFormat_NV12 {
        Some(PixelFormat::Nv12)
    } else if subtype == MFVideoFormat_YUY2 {
        Some(PixelFormat::Yuyv)
    } else if subtype == MFVideoFormat_I420 {
        Some(PixelFormat::Yu12)
    } else if subtype == MFVideoFormat_RGB32 || subtype == MFVideoFormat_ARGB32 {
        Some(PixelFormat::Bgra)
    } else {
        None
    }
}

fn unpack_u64_pair(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, (packed & 0xFFFF_FFFF) as u32)
}

unsafe fn read_allocated_string(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
    let mut ptr = PWSTR::null();
    let mut len: u32 = 0;
    if unsafe { attrs.GetAllocatedString(key, &mut ptr, &mut len) }.is_err() || ptr.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr.0, len as usize) };
    let text = String::from_utf16_lossy(slice)
        .trim_end_matches('\0')
        .to_owned();
    unsafe {
        CoTaskMemFree(Some(ptr.0 as *const c_void));
    }
    Some(text)
}

fn enumerate_mf_activates() -> Result<Vec<(DeviceInfo, IMFActivate)>> {
    ensure_mf_started()?;
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).context("MFCreateAttributes failed")?;
        let attrs = attrs.ok_or_else(|| anyhow!("MFCreateAttributes returned null"))?;
        attrs
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .context("SetGUID(VIDCAP) failed")?;

        let mut raw_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        if let Err(err) = MFEnumDeviceSources(&attrs, &mut raw_ptr, &mut count) {
            tracing::debug!("MFEnumDeviceSources returned: {err}");
            return Ok(Vec::new());
        }
        if raw_ptr.is_null() || count == 0 {
            if !raw_ptr.is_null() {
                CoTaskMemFree(Some(raw_ptr as *const c_void));
            }
            return Ok(Vec::new());
        }

        let slice = std::slice::from_raw_parts(raw_ptr, count as usize);
        let mut out = Vec::with_capacity(count as usize);
        for (idx, maybe_act) in slice.iter().enumerate() {
            let Some(act) = maybe_act.clone() else {
                continue;
            };
            let act_attrs: IMFAttributes = match act.cast() {
                Ok(a) => a,
                Err(_) => continue,
            };
            let name = read_allocated_string(&act_attrs, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                .unwrap_or_else(|| format!("Windows Camera {idx}"));
            let symlink = read_allocated_string(
                &act_attrs,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            )
            .unwrap_or_else(|| format!("mf://camera-{idx}"));

            let (vid, pid) = parse_usb_vid_pid_from_symlink(&symlink);
            let vid_s = vid.map(|v| format!("{v:04x}"));
            let pid_s = pid.map(|p| format!("{p:04x}"));
            let id = derive_device_id(
                vid_s.as_deref(),
                pid_s.as_deref(),
                None,
                Some(&symlink),
                "MediaFoundation",
                &symlink,
            );
            let lower_name = name.to_ascii_lowercase();
            let is_loopback = lower_name.contains("lecam virtual camera");

            out.push((
                DeviceInfo {
                    id,
                    path: symlink,
                    name,
                    driver: "media-foundation".to_owned(),
                    bus_info: "Windows Media Foundation".to_owned(),
                    driver_version: "Win32".to_owned(),
                    capabilities: vec!["VIDEO_CAPTURE".to_owned(), "STREAMING".to_owned()],
                    usb_vendor_id: vid,
                    usb_product_id: pid,
                    serial: None,
                    media_node: None,
                    backend: BackendKind::MediaFoundation,
                    is_loopback,
                },
                act,
            ));
        }

        // Release each COM pointer slot before freeing the outer CoTaskMem array.
        let mut_slice = std::slice::from_raw_parts_mut(raw_ptr, count as usize);
        for slot in mut_slice.iter_mut() {
            let _ = slot.take();
        }
        CoTaskMemFree(Some(raw_ptr as *const c_void));

        Ok(out)
    }
}

pub struct MediaFoundationBackend;

impl MediaFoundationBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for MediaFoundationBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for MediaFoundationBackend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>> {
        Ok(enumerate_mf_activates()?
            .into_iter()
            .map(|(info, _)| info)
            .collect())
    }

    fn open(&self, id: &DeviceId) -> Result<Box<dyn CaptureDevice>> {
        let found = enumerate_mf_activates()?
            .into_iter()
            .find(|(info, _)| &info.id == id || info.path == id.as_str())
            .ok_or_else(|| anyhow!("Windows Media Foundation device not found: {id}"))?;
        let dev = MediaFoundationDevice::from_activate(found.0, &found.1)?;
        Ok(Box::new(dev))
    }

    fn hotplug(&self) -> Option<Receiver<HotplugEvent>> {
        let (tx, rx) = bounded(4);
        let _ = thread::Builder::new()
            .name("lecam-win-hotplug".to_owned())
            .spawn(move || {
                let mut prev_ids: Vec<String> = enumerate_mf_activates()
                    .map(|v| v.into_iter().map(|(d, _)| d.path).collect())
                    .unwrap_or_default();
                prev_ids.sort();
                loop {
                    thread::sleep(Duration::from_millis(1500));
                    let mut cur: Vec<String> = enumerate_mf_activates()
                        .map(|v| v.into_iter().map(|(d, _)| d.path).collect())
                        .unwrap_or_default();
                    cur.sort();
                    if cur != prev_ids {
                        prev_ids = cur;
                        if tx.send(HotplugEvent::Changed).is_err() {
                            break;
                        }
                    }
                }
            });
        Some(rx)
    }
}

struct CamCtrlSpec {
    offset: u32,
    prop: i32,
    name: &'static str,
    group: ControlGroup,
    has_auto: bool,
}

const CAM_CTRL_SPECS: &[CamCtrlSpec] = &[
    CamCtrlSpec {
        offset: 1,
        prop: CameraControl_Exposure.0,
        name: "Exposure",
        group: ControlGroup::Exposure,
        has_auto: true,
    },
    CamCtrlSpec {
        offset: 2,
        prop: CameraControl_Focus.0,
        name: "Focus",
        group: ControlGroup::Focus,
        has_auto: true,
    },
    CamCtrlSpec {
        offset: 3,
        prop: CameraControl_Zoom.0,
        name: "Zoom",
        group: ControlGroup::Zoom,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 4,
        prop: CameraControl_Pan.0,
        name: "Pan",
        group: ControlGroup::PanTilt,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 5,
        prop: CameraControl_Tilt.0,
        name: "Tilt",
        group: ControlGroup::PanTilt,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 6,
        prop: CameraControl_Roll.0,
        name: "Roll",
        group: ControlGroup::PanTilt,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 7,
        prop: CameraControl_Iris.0,
        name: "Iris",
        group: ControlGroup::Exposure,
        has_auto: false,
    },
];

const PROC_AMP_SPECS: &[CamCtrlSpec] = &[
    CamCtrlSpec {
        offset: 1,
        prop: VideoProcAmp_Brightness.0,
        name: "Brightness",
        group: ControlGroup::Image,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 2,
        prop: VideoProcAmp_Contrast.0,
        name: "Contrast",
        group: ControlGroup::Image,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 3,
        prop: VideoProcAmp_Hue.0,
        name: "Hue",
        group: ControlGroup::Image,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 4,
        prop: VideoProcAmp_Saturation.0,
        name: "Saturation",
        group: ControlGroup::Image,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 5,
        prop: VideoProcAmp_Sharpness.0,
        name: "Sharpness",
        group: ControlGroup::Image,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 6,
        prop: VideoProcAmp_Gamma.0,
        name: "Gamma",
        group: ControlGroup::Image,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 7,
        prop: VideoProcAmp_WhiteBalance.0,
        name: "White Balance Temperature",
        group: ControlGroup::WhiteBalance,
        has_auto: true,
    },
    CamCtrlSpec {
        offset: 8,
        prop: VideoProcAmp_BacklightCompensation.0,
        name: "Backlight Compensation",
        group: ControlGroup::Exposure,
        has_auto: false,
    },
    CamCtrlSpec {
        offset: 9,
        prop: VideoProcAmp_Gain.0,
        name: "Gain",
        group: ControlGroup::Gain,
        has_auto: false,
    },
];

/// Wrapper storing COM interfaces accessed strictly from the engine worker thread
/// (COM MTA initialized via `COINIT_MULTITHREADED`).
pub struct MediaFoundationDevice {
    info: DeviceInfo,
    symlink: String,
    source: IMFMediaSource,
    cached_formats: Mutex<Option<Vec<FormatCaps>>>,
    pool: FramePool,
}

// SAFETY: `COINIT_MULTITHREADED` (MTA) allows COM proxies/interfaces to be sent between MTA threads.
unsafe impl Send for MediaFoundationDevice {}

/// Activates a brand-new `IMFMediaSource` by its Media Foundation symbolic link (falling back to
/// re-enumeration if direct symbolic-link activation fails).
///
/// NOTE: In Microsoft Media Foundation, releasing an `IMFSourceReader` shuts down its underlying
/// `IMFMediaSource`. Always activate a fresh `IMFMediaSource` before creating a new
/// `IMFSourceReader` so format probing and mode switches never hit `MF_E_SHUTDOWN`.
fn activate_mf_source_by_symlink(info: &DeviceInfo, symlink: &str) -> Result<IMFMediaSource> {
    ensure_mf_started()?;
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        if MFCreateAttributes(&mut attrs, 2).is_ok()
            && let Some(attrs) = attrs
            && attrs
                .SetGUID(
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                )
                .is_ok()
        {
            let wide: Vec<u16> = OsStr::new(symlink)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            if attrs
                .SetString(
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                    PCWSTR(wide.as_ptr()),
                )
                .is_ok()
                && let Ok(src) = MFCreateDeviceSource(&attrs)
            {
                return Ok(src);
            }
        }
    }

    // Fallback: re-enumerate and activate matching IMFActivate
    let found = enumerate_mf_activates()?
        .into_iter()
        .find(|(d, _)| d.path == symlink || d.id == info.id)
        .ok_or_else(|| anyhow!("Windows camera '{}' is no longer available", info.name))?;
    unsafe { found.1.ActivateObject() }
        .context("IMFActivate::ActivateObject(IMFMediaSource) failed")
}

fn create_source_reader(
    source: &IMFMediaSource,
    video_processing: bool,
) -> Result<IMFSourceReader> {
    unsafe {
        if video_processing {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1).context("MFCreateAttributes failed")?;
            if let Some(attrs) = attrs {
                let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
                return MFCreateSourceReaderFromMediaSource(source, &attrs)
                    .map_err(|e| anyhow!("MFCreateSourceReaderFromMediaSource(VP) failed: {e}"));
            }
        }
        MFCreateSourceReaderFromMediaSource(source, None)
            .map_err(|e| anyhow!("MFCreateSourceReaderFromMediaSource failed: {e}"))
    }
}

fn unpack_strided_frame<'a>(
    src: &'a [u8],
    pf: PixelFormat,
    width: u32,
    height: u32,
    default_stride: i32,
    scratch: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    if pf == PixelFormat::Mjpeg || default_stride == 0 {
        return Some(src);
    }
    let w = width as usize;
    let h = height as usize;
    let abs_stride = default_stride.unsigned_abs() as usize;
    let flip = default_stride < 0;

    match pf {
        PixelFormat::Bgra => {
            let row_bytes = w * 4;
            if !flip && abs_stride == row_bytes && src.len() >= row_bytes * h {
                return Some(&src[..row_bytes * h]);
            }
            if abs_stride < row_bytes || src.len() < abs_stride * h {
                return Some(src);
            }
            scratch.resize(row_bytes * h, 0);
            for y in 0..h {
                let sy = if flip { h - 1 - y } else { y };
                let s_off = sy * abs_stride;
                let d_off = y * row_bytes;
                scratch[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
            }
            Some(scratch.as_slice())
        }
        PixelFormat::Yuyv => {
            let row_bytes = w * 2;
            if !flip && abs_stride == row_bytes && src.len() >= row_bytes * h {
                return Some(&src[..row_bytes * h]);
            }
            if abs_stride < row_bytes || src.len() < abs_stride * h {
                return Some(src);
            }
            scratch.resize(row_bytes * h, 0);
            for y in 0..h {
                let sy = if flip { h - 1 - y } else { y };
                let s_off = sy * abs_stride;
                let d_off = y * row_bytes;
                scratch[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
            }
            Some(scratch.as_slice())
        }
        PixelFormat::Nv12 => {
            let y_total = w * h;
            let uv_h = h / 2;
            if !flip && abs_stride == w && src.len() >= y_total + w * uv_h {
                return Some(&src[..y_total + w * uv_h]);
            }
            if abs_stride < w || src.len() < abs_stride * (h + uv_h) {
                return Some(src);
            }
            scratch.resize(y_total + w * uv_h, 0);
            for y in 0..h {
                scratch[y * w..(y + 1) * w]
                    .copy_from_slice(&src[y * abs_stride..y * abs_stride + w]);
            }
            let uv_src_base = abs_stride * h;
            for y in 0..uv_h {
                let s_off = uv_src_base + y * abs_stride;
                let d_off = y_total + y * w;
                scratch[d_off..d_off + w].copy_from_slice(&src[s_off..s_off + w]);
            }
            Some(scratch.as_slice())
        }
        _ => Some(src),
    }
}

impl MediaFoundationDevice {
    fn from_activate(info: DeviceInfo, activate: &IMFActivate) -> Result<Self> {
        ensure_mf_started()?;
        let source: IMFMediaSource = unsafe { activate.ActivateObject() }
            .context("IMFActivate::ActivateObject(IMFMediaSource) failed")?;
        Ok(Self {
            symlink: info.path.clone(),
            info,
            source,
            cached_formats: Mutex::new(None),
            pool: FramePool::new(4),
        })
    }

    fn query_native_media_types(
        reader: &IMFSourceReader,
    ) -> Vec<(u32, PixelFormat, u32, u32, Fraction, IMFMediaType)> {
        let mut out = Vec::new();
        let mut idx = 0u32;
        loop {
            let Ok(mt) = (unsafe { reader.GetNativeMediaType(FIRST_VIDEO_STREAM, idx) }) else {
                break;
            };
            if let Ok(subtype) = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }
                && let Some(pf) = mf_subtype_to_pixel_format(subtype)
                && let Ok(sz_packed) = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }
            {
                let (w, h) = unpack_u64_pair(sz_packed);
                let interval = unsafe { mt.GetUINT64(&MF_MT_FRAME_RATE) }
                    .ok()
                    .map(|p| {
                        let (num, den) = unpack_u64_pair(p);
                        if num > 0 && den > 0 {
                            Fraction::new(den, num)
                        } else {
                            Fraction::from_fps(30)
                        }
                    })
                    .unwrap_or_else(|| Fraction::from_fps(30));
                if w >= 16 && h >= 16 {
                    out.push((idx, pf, w, h, interval, mt));
                }
            }
            idx += 1;
            if idx > 512 {
                break;
            }
        }
        out
    }
}

impl Drop for MediaFoundationDevice {
    fn drop(&mut self) {
        unsafe {
            let _ = self.source.Shutdown();
        }
    }
}

impl CaptureDevice for MediaFoundationDevice {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        if let Some(cached) = self.cached_formats.lock().clone() {
            return Ok(cached);
        }
        ensure_mf_started()?;
        // IMPORTANT: Activate a separate temporary IMFMediaSource for format probing so dropping
        // the temporary IMFSourceReader never shuts down `self.source`!
        let probe_src = activate_mf_source_by_symlink(&self.info, &self.symlink)?;
        let reader = create_source_reader(&probe_src, false)
            .or_else(|_| create_source_reader(&probe_src, true))?;
        let types = Self::query_native_media_types(&reader);
        drop(reader);
        unsafe {
            let _ = probe_src.Shutdown();
        }

        let mut by_fmt: BTreeMap<PixelFormat, BTreeMap<(u32, u32), Vec<Fraction>>> =
            BTreeMap::new();
        for (_, pf, w, h, interval, _) in types {
            let ivs = by_fmt.entry(pf).or_default().entry((w, h)).or_default();
            if !ivs.contains(&interval) {
                ivs.push(interval);
            }
        }

        let mut caps = Vec::new();
        for (fourcc, size_map) in by_fmt {
            let sizes = size_map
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
            caps.push(FormatCaps {
                fourcc,
                description: format!("{fourcc} (Media Foundation)"),
                sizes,
            });
        }
        *self.cached_formats.lock() = Some(caps.clone());
        Ok(caps)
    }

    fn controls(&mut self) -> Result<Vec<ControlDesc>> {
        ensure_mf_started()?;
        let mut out = Vec::new();

        if let Ok(cam) = self.source.cast::<IAMCameraControl>() {
            for spec in CAM_CTRL_SPECS {
                let (mut min, mut max, mut step, mut def, mut caps_flags) = (0i32, 0, 1, 0, 0i32);
                if unsafe {
                    cam.GetRange(
                        spec.prop,
                        &mut min,
                        &mut max,
                        &mut step,
                        &mut def,
                        &mut caps_flags,
                    )
                }
                .is_err()
                {
                    continue;
                }
                let (mut cur, mut cur_flags) = (def, caps_flags);
                let _ = unsafe { cam.Get(spec.prop, &mut cur, &mut cur_flags) };

                let supports_auto = spec.has_auto && (caps_flags & CameraControl_Flags_Auto.0) != 0;
                let is_auto = supports_auto && (cur_flags & CameraControl_Flags_Auto.0) != 0;

                if supports_auto {
                    let auto_name = format!("Auto {}", spec.name);
                    out.push(ControlDesc {
                        id: CAM_CTRL_BASE + CAM_AUTO_OFFSET + spec.offset,
                        slug: slugify_control_name(&auto_name),
                        name: auto_name,
                        group: spec.group,
                        kind: ControlKind::Boolean,
                        value: i64::from(is_auto),
                        default: i64::from((caps_flags & CameraControl_Flags_Auto.0) != 0),
                        flags: ControlFlags::empty(),
                        is_software: false,
                    });
                }

                let mut flags = ControlFlags::empty();
                if is_auto {
                    flags.insert(ControlFlags::INACTIVE);
                }
                out.push(ControlDesc {
                    id: CAM_CTRL_BASE + spec.offset,
                    slug: slugify_control_name(spec.name),
                    name: spec.name.to_owned(),
                    group: spec.group,
                    kind: ControlKind::Integer {
                        min: i64::from(min),
                        max: i64::from(max),
                        step: i64::from(step.max(1)),
                    },
                    value: i64::from(cur),
                    default: i64::from(def),
                    flags,
                    is_software: false,
                });
            }
        }

        if let Ok(proc_amp) = self.source.cast::<IAMVideoProcAmp>() {
            for spec in PROC_AMP_SPECS {
                let (mut min, mut max, mut step, mut def, mut caps_flags) = (0i32, 0, 1, 0, 0i32);
                if unsafe {
                    proc_amp.GetRange(
                        spec.prop,
                        &mut min,
                        &mut max,
                        &mut step,
                        &mut def,
                        &mut caps_flags,
                    )
                }
                .is_err()
                {
                    continue;
                }
                let (mut cur, mut cur_flags) = (def, caps_flags);
                let _ = unsafe { proc_amp.Get(spec.prop, &mut cur, &mut cur_flags) };

                let supports_auto = spec.has_auto && (caps_flags & VideoProcAmp_Flags_Auto.0) != 0;
                let is_auto = supports_auto && (cur_flags & VideoProcAmp_Flags_Auto.0) != 0;

                if supports_auto {
                    let auto_name = format!("Auto {}", spec.name);
                    out.push(ControlDesc {
                        id: PROC_AMP_BASE + PROC_AUTO_OFFSET + spec.offset,
                        slug: slugify_control_name(&auto_name),
                        name: auto_name,
                        group: spec.group,
                        kind: ControlKind::Boolean,
                        value: i64::from(is_auto),
                        default: i64::from((caps_flags & VideoProcAmp_Flags_Auto.0) != 0),
                        flags: ControlFlags::empty(),
                        is_software: false,
                    });
                }

                let mut flags = ControlFlags::empty();
                if is_auto {
                    flags.insert(ControlFlags::INACTIVE);
                }
                out.push(ControlDesc {
                    id: PROC_AMP_BASE + spec.offset,
                    slug: slugify_control_name(spec.name),
                    name: spec.name.to_owned(),
                    group: spec.group,
                    kind: ControlKind::Integer {
                        min: i64::from(min),
                        max: i64::from(max),
                        step: i64::from(step.max(1)),
                    },
                    value: i64::from(cur),
                    default: i64::from(def),
                    flags,
                    is_software: false,
                });
            }
        }

        Ok(out)
    }

    fn get_control(&self, id: u32) -> Result<i64> {
        ensure_mf_started()?;
        if (CAM_CTRL_BASE..PROC_AMP_BASE).contains(&id) {
            let cam = self
                .source
                .cast::<IAMCameraControl>()
                .context("IAMCameraControl unavailable")?;
            let is_auto_id = id >= CAM_CTRL_BASE + CAM_AUTO_OFFSET;
            let offset = if is_auto_id {
                id - CAM_CTRL_BASE - CAM_AUTO_OFFSET
            } else {
                id - CAM_CTRL_BASE
            };
            let spec = CAM_CTRL_SPECS
                .iter()
                .find(|s| s.offset == offset)
                .ok_or_else(|| anyhow!("unknown camera control id {id}"))?;
            let (mut val, mut flags) = (0i32, 0i32);
            unsafe { cam.Get(spec.prop, &mut val, &mut flags) }
                .context("IAMCameraControl::Get failed")?;
            return Ok(if is_auto_id {
                i64::from((flags & CameraControl_Flags_Auto.0) != 0)
            } else {
                i64::from(val)
            });
        }
        if id >= PROC_AMP_BASE {
            let pa = self
                .source
                .cast::<IAMVideoProcAmp>()
                .context("IAMVideoProcAmp unavailable")?;
            let is_auto_id = id >= PROC_AMP_BASE + PROC_AUTO_OFFSET;
            let offset = if is_auto_id {
                id - PROC_AMP_BASE - PROC_AUTO_OFFSET
            } else {
                id - PROC_AMP_BASE
            };
            let spec = PROC_AMP_SPECS
                .iter()
                .find(|s| s.offset == offset)
                .ok_or_else(|| anyhow!("unknown video proc amp control id {id}"))?;
            let (mut val, mut flags) = (0i32, 0i32);
            unsafe { pa.Get(spec.prop, &mut val, &mut flags) }
                .context("IAMVideoProcAmp::Get failed")?;
            return Ok(if is_auto_id {
                i64::from((flags & VideoProcAmp_Flags_Auto.0) != 0)
            } else {
                i64::from(val)
            });
        }
        bail!("unknown Windows control id {id}")
    }

    fn set_control(&self, id: u32, value: i64) -> Result<i64> {
        ensure_mf_started()?;
        if (CAM_CTRL_BASE..PROC_AMP_BASE).contains(&id) {
            let cam = self
                .source
                .cast::<IAMCameraControl>()
                .context("IAMCameraControl unavailable")?;
            let is_auto_id = id >= CAM_CTRL_BASE + CAM_AUTO_OFFSET;
            let offset = if is_auto_id {
                id - CAM_CTRL_BASE - CAM_AUTO_OFFSET
            } else {
                id - CAM_CTRL_BASE
            };
            let spec = CAM_CTRL_SPECS
                .iter()
                .find(|s| s.offset == offset)
                .ok_or_else(|| anyhow!("unknown camera control id {id}"))?;
            if is_auto_id {
                let (mut cur, mut _f) = (0i32, 0i32);
                let _ = unsafe { cam.Get(spec.prop, &mut cur, &mut _f) };
                let flag = if value != 0 {
                    CameraControl_Flags_Auto.0
                } else {
                    CameraControl_Flags_Manual.0
                };
                unsafe { cam.Set(spec.prop, cur, flag) }.context("IAMCameraControl::Set failed")?;
            } else {
                unsafe { cam.Set(spec.prop, value as i32, CameraControl_Flags_Manual.0) }
                    .context("IAMCameraControl::Set failed")?;
            }
            return self.get_control(id);
        }
        if id >= PROC_AMP_BASE {
            let pa = self
                .source
                .cast::<IAMVideoProcAmp>()
                .context("IAMVideoProcAmp unavailable")?;
            let is_auto_id = id >= PROC_AMP_BASE + PROC_AUTO_OFFSET;
            let offset = if is_auto_id {
                id - PROC_AMP_BASE - PROC_AUTO_OFFSET
            } else {
                id - PROC_AMP_BASE
            };
            let spec = PROC_AMP_SPECS
                .iter()
                .find(|s| s.offset == offset)
                .ok_or_else(|| anyhow!("unknown video proc amp control id {id}"))?;
            if is_auto_id {
                let (mut cur, mut _f) = (0i32, 0i32);
                let _ = unsafe { pa.Get(spec.prop, &mut cur, &mut _f) };
                let flag = if value != 0 {
                    VideoProcAmp_Flags_Auto.0
                } else {
                    VideoProcAmp_Flags_Manual.0
                };
                unsafe { pa.Set(spec.prop, cur, flag) }.context("IAMVideoProcAmp::Set failed")?;
            } else {
                unsafe { pa.Set(spec.prop, value as i32, VideoProcAmp_Flags_Manual.0) }
                    .context("IAMVideoProcAmp::Set failed")?;
            }
            return self.get_control(id);
        }
        bail!("unknown Windows control id {id}")
    }

    fn start(&mut self, fmt: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        ensure_mf_started()?;
        // Release any prior source cleanly and activate a brand-new live IMFMediaSource so
        // earlier format probes or resolution switches never hit MF_E_SHUTDOWN.
        unsafe {
            let _ = self.source.Shutdown();
        }
        let fresh_source = activate_mf_source_by_symlink(&self.info, &self.symlink)?;
        self.source = fresh_source;

        let reader = create_source_reader(&self.source, false)
            .or_else(|_| create_source_reader(&self.source, true))?;
        let native_types = Self::query_native_media_types(&reader);
        if native_types.is_empty() {
            bail!(
                "Camera '{}' exposed no supported Media Foundation video formats",
                self.info.name
            );
        }

        // Select closest matching native media type (exact fourcc + size + fps preferred)
        let best = native_types
            .iter()
            .min_by_key(|(_, pf, w, h, iv, _)| {
                let fmt_pen = if *pf == fmt.fourcc { 0i64 } else { 10_000 };
                let sz_pen =
                    (*w as i64 - fmt.width as i64).abs() + (*h as i64 - fmt.height as i64).abs();
                let fps_pen = (iv.fps() - fmt.interval.fps()).abs().round() as i64;
                fmt_pen + sz_pen * 4 + fps_pen
            })
            .expect("non-empty native_types");

        if let Err(err) = unsafe { reader.SetCurrentMediaType(FIRST_VIDEO_STREAM, None, &best.5) } {
            tracing::warn!(
                "SetCurrentMediaType failed on '{}' ({err}); falling back to camera default format",
                self.info.name
            );
        }

        // Read back the actual active media type + default stride so padded/bottom-up strides are
        // unpacked accurately without shearing or upside-down output.
        let active_mt = unsafe { reader.GetCurrentMediaType(FIRST_VIDEO_STREAM) }.ok();
        let (negotiated, default_stride) = if let Some(ref mt) = active_mt {
            let pf = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }
                .ok()
                .and_then(mf_subtype_to_pixel_format)
                .unwrap_or(best.1);
            let (w, h) = unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }
                .ok()
                .map(unpack_u64_pair)
                .unwrap_or((best.2, best.3));
            let iv = unsafe { mt.GetUINT64(&MF_MT_FRAME_RATE) }
                .ok()
                .map(|p| {
                    let (num, den) = unpack_u64_pair(p);
                    if num > 0 && den > 0 {
                        Fraction::new(den, num)
                    } else {
                        best.4
                    }
                })
                .unwrap_or(best.4);
            let stride = unsafe { mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
                .ok()
                .map_or(0i32, |v| v as i32);
            (
                FrameFormat {
                    fourcc: pf,
                    width: w.max(16),
                    height: h.max(16),
                    interval: iv,
                    colorspace: ColorInfo::default(),
                },
                stride,
            )
        } else {
            (
                FrameFormat {
                    fourcc: best.1,
                    width: best.2,
                    height: best.3,
                    interval: best.4,
                    colorspace: ColorInfo::default(),
                },
                0,
            )
        };

        // Move the IMFSourceReader into the capture worker thread.
        struct SendReader(IMFSourceReader);
        unsafe impl Send for SendReader {}
        impl SendReader {
            fn into_inner(self) -> IMFSourceReader {
                self.0
            }
        }
        let send_reader = SendReader(reader);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let pool = self.pool.clone();
        let cam_name = self.info.name.clone();

        let join = thread::Builder::new()
            .name("lecam-mf-capture".to_owned())
            .spawn(move || {
                let _ = ensure_mf_started();
                let reader = send_reader.into_inner();
                let mut seq = 0u64;
                let mut stride_scratch = Vec::<u8>::new();
                while !stop_bg.load(Ordering::Acquire) {
                    let mut actual_idx = 0u32;
                    let mut stream_flags = 0u32;
                    let mut ts_100ns = 0i64;
                    let mut sample: Option<IMFSample> = None;

                    let hr = unsafe {
                        reader.ReadSample(
                            FIRST_VIDEO_STREAM,
                            0,
                            Some(&mut actual_idx),
                            Some(&mut stream_flags),
                            Some(&mut ts_100ns),
                            Some(&mut sample),
                        )
                    };
                    if let Err(err) = hr {
                        if !stop_bg.load(Ordering::Acquire) {
                            sink(CaptureEvent::Error(format!(
                                "Media Foundation read error on {cam_name}: {err}"
                            )));
                        }
                        break;
                    }
                    if (stream_flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                        break;
                    }
                    let Some(sample) = sample else {
                        continue;
                    };
                    if let Ok(buf) = unsafe { sample.ConvertToContiguousBuffer() } {
                        let mut ptr: *mut u8 = std::ptr::null_mut();
                        let mut cur_len: u32 = 0;
                        if unsafe { buf.Lock(&mut ptr, None, Some(&mut cur_len)) }.is_ok() {
                            if !ptr.is_null() && cur_len > 0 {
                                let raw =
                                    unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
                                if let Some(bytes) = unpack_strided_frame(
                                    raw,
                                    negotiated.fourcc,
                                    negotiated.width,
                                    negotiated.height,
                                    default_stride,
                                    &mut stride_scratch,
                                ) {
                                    let data = pool.acquire_from_slice(bytes);
                                    seq = seq.wrapping_add(1);
                                    sink(CaptureEvent::Frame(Frame {
                                        data,
                                        format: negotiated,
                                        ts: monotonic_now(),
                                        seq,
                                    }));
                                }
                            }
                            let _ = unsafe { buf.Unlock() };
                        }
                    }
                }
            })
            .context("failed spawning Media Foundation capture thread")?;

        Ok(StreamHandle::new(
            negotiated,
            move || stop.store(true, Ordering::Release),
            join,
        ))
    }
}
