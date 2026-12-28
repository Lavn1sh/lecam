use std::{
    collections::HashMap,
    ffi::CString,
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::Path,
    sync::Arc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use crossbeam_channel::Receiver;
use lecam_core::{
    BackendKind, ColorInfo, ColorRange, ColorSpace, ControlDesc, ControlFlags, ControlGroup,
    ControlKind, DeviceId, DeviceInfo, FormatCaps, Fraction, Frame, FrameFormat, FramePool,
    MenuItem, PixelFormat, SizeCaps, derive_device_id, slugify_control_name,
};

use crate::{
    CaptureBackend, CaptureDevice, CaptureEvent, FrameSink, HotplugEvent, StreamHandle, v4l2_sys::*,
};

pub struct V4l2Backend;

impl V4l2Backend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for V4l2Backend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for V4l2Backend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>> {
        let mut nodes: Vec<(u32, String)> = Vec::new();
        let Ok(entries) = fs::read_dir("/dev") else {
            return Ok(Vec::new());
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if let Some(num_str) = name_str.strip_prefix("video")
                && let Ok(num) = num_str.parse::<u32>()
            {
                nodes.push((num, format!("/dev/{name_str}")));
            }
        }
        nodes.sort_by_key(|(n, _)| *n);

        #[cfg(feature = "udev")]
        let udev_map = collect_udev_video_props();
        #[cfg(not(feature = "udev"))]
        let udev_map: HashMap<String, UdevProps> = HashMap::new();

        let pw_nodes = crate::pipewire::discover_pipewire_v4l2_nodes();

        let mut devices = Vec::new();
        for (_, path) in nodes {
            if let Some(mut info) = probe_v4l2_node(&path, udev_map.get(&path)) {
                if !info.is_loopback && pw_nodes.contains_key(&info.path) {
                    info.backend = BackendKind::PipeWire;
                }
                devices.push(info);
            }
        }
        Ok(devices)
    }

    fn open(&self, id: &DeviceId) -> Result<Box<dyn CaptureDevice>> {
        let devices = self.enumerate()?;
        let info = devices
            .into_iter()
            .find(|d| &d.id == id || d.path == id.as_str())
            .with_context(|| format!("V4L2 device '{id}' not found"))?;
        let fd = open_v4l2_fd(&info.path)
            .with_context(|| format!("failed opening V4L2 device {}", info.path))?;
        Ok(Box::new(V4l2Device {
            fd: Arc::new(fd),
            info,
            ctrl_types: HashMap::new(),
        }))
    }

    fn hotplug(&self) -> Option<Receiver<HotplugEvent>> {
        #[cfg(feature = "udev")]
        {
            spawn_udev_hotplug_monitor().ok()
        }
        #[cfg(not(feature = "udev"))]
        {
            None
        }
    }
}

#[derive(Default)]
struct UdevProps {
    vendor_id: Option<String>,
    model_id: Option<String>,
    serial_short: Option<String>,
    id_path: Option<String>,
}

#[cfg(feature = "udev")]
fn collect_udev_video_props() -> HashMap<String, UdevProps> {
    let mut map = HashMap::new();
    let Ok(mut enumerator) = udev::Enumerator::new() else {
        return map;
    };
    if enumerator.match_subsystem("video4linux").is_err() {
        return map;
    }
    let Ok(devices) = enumerator.scan_devices() else {
        return map;
    };
    for dev in devices {
        let Some(node) = dev.devnode().and_then(|p| p.to_str()) else {
            continue;
        };
        let prop = |key: &str| {
            dev.property_value(key)
                .and_then(|v| v.to_str())
                .map(ToOwned::to_owned)
        };
        map.insert(
            node.to_owned(),
            UdevProps {
                vendor_id: prop("ID_VENDOR_ID"),
                model_id: prop("ID_MODEL_ID"),
                serial_short: prop("ID_SERIAL_SHORT"),
                id_path: prop("ID_PATH"),
            },
        );
    }
    map
}

#[cfg(feature = "udev")]
fn spawn_udev_hotplug_monitor() -> Result<Receiver<HotplugEvent>> {
    use std::os::unix::io::AsRawFd;

    let (tx, rx) = crossbeam_channel::bounded(16);

    thread::Builder::new()
        .name("lecam-udev-hotplug".to_owned())
        .spawn(move || {
            let socket = match udev::MonitorBuilder::new()
                .and_then(|b| b.match_subsystem("video4linux"))
                .and_then(|b| b.listen())
            {
                Ok(sock) => sock,
                Err(err) => {
                    tracing::warn!("udev hotplug monitor unavailable: {err}");
                    return;
                }
            };
            let raw_fd = socket.as_raw_fd();
            loop {
                let mut pfd = libc::pollfd {
                    fd: raw_fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let rc = unsafe { libc::poll(&mut pfd, 1, -1) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if (pfd.revents & libc::POLLIN) != 0 {
                    let mut saw_change = false;
                    for event in socket.iter() {
                        if matches!(
                            event.event_type(),
                            udev::EventType::Add
                                | udev::EventType::Remove
                                | udev::EventType::Change
                        ) {
                            saw_change = true;
                        }
                    }
                    if saw_change && tx.try_send(HotplugEvent::Changed).is_err() && tx.is_empty() {
                        break;
                    }
                }
            }
        })?;
    Ok(rx)
}

fn open_v4l2_fd(path: &str) -> io::Result<OwnedFd> {
    let c_path = CString::new(path).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let raw = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn probe_v4l2_node(path: &str, udev_props: Option<&UdevProps>) -> Option<DeviceInfo> {
    let fd = open_v4l2_fd(path).ok()?;
    let mut cap: v4l2_capability = unsafe { std::mem::zeroed() };
    unsafe { ioctl_with_ptr(fd.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap) }.ok()?;

    let effective_caps = if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };

    let driver = c_bytes_to_string(&cap.driver);
    let is_loopback = driver == "v4l2 loopback";

    // Filter out metadata-only nodes (e.g. /dev/video1 UVC metadata device)
    let has_video_capture = (effective_caps & V4L2_CAP_VIDEO_CAPTURE) != 0;
    let has_streaming = (effective_caps & V4L2_CAP_STREAMING) != 0;
    if !has_video_capture || (!has_streaming && !is_loopback) {
        return None;
    }

    // For non-loopback devices, verify at least one video capture format exists.
    if !is_loopback {
        let mut fmtdesc: v4l2_fmtdesc = unsafe { std::mem::zeroed() };
        fmtdesc.index = 0;
        fmtdesc.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        if unsafe { ioctl_with_ptr(fd.as_raw_fd(), VIDIOC_ENUM_FMT, &mut fmtdesc) }.is_err() {
            return None;
        }
    }

    let name = {
        let card = c_bytes_to_string(&cap.card);
        if card.is_empty() {
            path.to_owned()
        } else {
            card
        }
    };
    let bus_info = c_bytes_to_string(&cap.bus_info);
    let driver_version = format!(
        "{}.{}.{}",
        (cap.version >> 16) & 0xff,
        (cap.version >> 8) & 0xff,
        cap.version & 0xff
    );

    let mut capabilities = Vec::new();
    for (bit, label) in [
        (V4L2_CAP_VIDEO_CAPTURE, "VIDEO_CAPTURE"),
        (V4L2_CAP_VIDEO_OUTPUT, "VIDEO_OUTPUT"),
        (V4L2_CAP_META_CAPTURE, "META_CAPTURE"),
        (V4L2_CAP_READWRITE, "READWRITE"),
        (V4L2_CAP_STREAMING, "STREAMING"),
        (V4L2_CAP_EXT_PIX_FORMAT, "EXT_PIX_FORMAT"),
    ] {
        if (effective_caps & bit) != 0 {
            capabilities.push(label.to_owned());
        }
    }

    let vid_str = udev_props.and_then(|p| p.vendor_id.as_deref());
    let pid_str = udev_props.and_then(|p| p.model_id.as_deref());
    let serial_str = udev_props.and_then(|p| p.serial_short.as_deref());
    let id_path_str = udev_props.and_then(|p| p.id_path.as_deref());

    let usb_vendor_id = vid_str.and_then(|s| u16::from_str_radix(s, 16).ok());
    let usb_product_id = pid_str.and_then(|s| u16::from_str_radix(s, 16).ok());

    let id = derive_device_id(vid_str, pid_str, serial_str, id_path_str, &bus_info, path);
    let media_node = find_associated_media_node(path);

    Some(DeviceInfo {
        id,
        path: path.to_owned(),
        name,
        driver,
        bus_info,
        driver_version,
        capabilities,
        usb_vendor_id,
        usb_product_id,
        serial: serial_str.map(ToOwned::to_owned),
        media_node,
        backend: BackendKind::V4l2,
        is_loopback,
    })
}

fn find_associated_media_node(video_path: &str) -> Option<String> {
    let base = Path::new(video_path).file_name()?.to_str()?;
    let sys_dev_dir = Path::new("/sys/class/video4linux")
        .join(base)
        .join("device");
    let entries = fs::read_dir(sys_dev_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with("media") {
            let candidate = format!("/dev/{name_str}");
            if Path::new(&candidate).exists() {
                return Some(candidate);
            }
        }
    }
    None
}

pub struct V4l2Device {
    fd: Arc<OwnedFd>,
    info: DeviceInfo,
    ctrl_types: HashMap<u32, u32>,
}

impl V4l2Device {
    fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl CaptureDevice for V4l2Device {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn formats(&self) -> Result<Vec<FormatCaps>> {
        let fd = self.raw_fd();
        let mut out = Vec::new();
        let mut idx = 0u32;
        loop {
            let mut fmtdesc: v4l2_fmtdesc = unsafe { std::mem::zeroed() };
            fmtdesc.index = idx;
            fmtdesc.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            if unsafe { ioctl_with_ptr(fd, VIDIOC_ENUM_FMT, &mut fmtdesc) }.is_err() {
                break;
            }
            let fourcc = PixelFormat::from_fourcc(fmtdesc.pixelformat);
            let description = c_bytes_to_string(&fmtdesc.description);
            let sizes = enumerate_frame_sizes(fd, fmtdesc.pixelformat);
            out.push(FormatCaps {
                fourcc,
                description,
                sizes,
            });
            idx += 1;
        }
        Ok(out)
    }

    fn controls(&mut self) -> Result<Vec<ControlDesc>> {
        let fd = self.raw_fd();
        let mut out = Vec::new();
        self.ctrl_types.clear();

        let mut next_id = V4L2_CTRL_FLAG_NEXT_CTRL;
        loop {
            let mut q: v4l2_query_ext_ctrl = unsafe { std::mem::zeroed() };
            q.id = next_id;
            if unsafe { ioctl_with_ptr(fd, VIDIOC_QUERY_EXT_CTRL, &mut q) }.is_err() {
                break;
            }
            next_id = q.id | V4L2_CTRL_FLAG_NEXT_CTRL;

            if q.type_ == V4L2_CTRL_TYPE_CTRL_CLASS
                || q.type_ == V4L2_CTRL_TYPE_STRING
                || (q.flags & ControlFlags::DISABLED.bits()) != 0
                || q.elems > 1
            {
                continue;
            }

            let kind = match q.type_ {
                V4L2_CTRL_TYPE_INTEGER | V4L2_CTRL_TYPE_INTEGER64 => ControlKind::Integer {
                    min: q.minimum,
                    max: q.maximum,
                    step: (q.step as i64).max(1),
                },
                V4L2_CTRL_TYPE_BOOLEAN => ControlKind::Boolean,
                V4L2_CTRL_TYPE_BUTTON => ControlKind::Button,
                V4L2_CTRL_TYPE_BITMASK => ControlKind::Bitmask {
                    max: q.maximum as u64,
                },
                V4L2_CTRL_TYPE_MENU => {
                    let items = enumerate_menu_items(fd, q.id, q.minimum as u32, q.maximum as u32);
                    if items.is_empty() {
                        continue;
                    }
                    ControlKind::Menu(items)
                }
                V4L2_CTRL_TYPE_INTEGER_MENU => {
                    let items =
                        enumerate_int_menu_items(fd, q.id, q.minimum as u32, q.maximum as u32);
                    if items.is_empty() {
                        continue;
                    }
                    ControlKind::IntegerMenu(items)
                }
                _ => continue,
            };

            self.ctrl_types.insert(q.id, q.type_);
            let name = c_bytes_to_string(&q.name);
            let slug = slugify_control_name(&name);
            let flags = ControlFlags::from_bits_retain(q.flags);
            let value =
                if flags.contains(ControlFlags::WRITE_ONLY) || q.type_ == V4L2_CTRL_TYPE_BUTTON {
                    q.default_value
                } else {
                    read_control_value(fd, q.id, q.type_).unwrap_or(q.default_value)
                };

            out.push(ControlDesc {
                id: q.id,
                group: ControlGroup::classify(&slug),
                slug,
                name,
                kind,
                default: q.default_value,
                value,
                flags,
                is_software: false,
            });
        }

        Ok(out)
    }

    fn get_control(&self, id: u32) -> Result<i64> {
        let ty = self
            .ctrl_types
            .get(&id)
            .copied()
            .unwrap_or(V4L2_CTRL_TYPE_INTEGER);
        read_control_value(self.raw_fd(), id, ty)
            .with_context(|| format!("failed reading V4L2 control 0x{id:08x}"))
    }

    fn set_control(&self, id: u32, value: i64) -> Result<i64> {
        let ty = self
            .ctrl_types
            .get(&id)
            .copied()
            .unwrap_or(V4L2_CTRL_TYPE_INTEGER);
        write_control_value(self.raw_fd(), id, ty, value)
            .with_context(|| format!("failed setting V4L2 control 0x{id:08x} = {value}"))?;
        if ty == V4L2_CTRL_TYPE_BUTTON {
            return Ok(0);
        }
        Ok(read_control_value(self.raw_fd(), id, ty).unwrap_or(value))
    }

    fn start(&mut self, requested: &FrameFormat, sink: FrameSink) -> Result<StreamHandle> {
        // Prefer multi-app PipeWire streaming whenever WirePlumber exposes this physical camera,
        // keeping `/dev/videoN` unlocked so OBS/browsers can share the camera simultaneously while
        // direct V4L2 `VIDIOC_G_CTRL`/`VIDIOC_S_CTRL` hardware controls keep working live.
        #[cfg(feature = "pipewire")]
        let sink: FrameSink = if !self.info.is_loopback
            && let Some(pw_node) = crate::pipewire::find_pipewire_node_for_v4l2(&self.info.path)
        {
            let shared_sink = Arc::new(parking_lot::Mutex::new(sink));
            match crate::pipewire::start_pipewire_stream(
                &pw_node,
                requested,
                Arc::clone(&shared_sink),
            ) {
                Ok(handle) => {
                    tracing::info!(
                        device = %self.info.name,
                        path = %self.info.path,
                        node_id = pw_node.node_id,
                        format = %handle.negotiated_format(),
                        "Streaming camera via PipeWire (multi-app shared)"
                    );
                    self.info.backend = BackendKind::PipeWire;
                    return Ok(handle);
                }
                Err(err) => {
                    tracing::warn!(
                        device = %self.info.name,
                        path = %self.info.path,
                        "PipeWire capture unavailable ({err}); falling back to direct V4L2"
                    );
                    self.info.backend = BackendKind::V4l2;
                    Box::new(move |ev| (shared_sink.lock())(ev))
                }
            }
        } else {
            sink
        };

        let fd = self.raw_fd();

        // 1. Negotiate pixel format & resolution
        let mut fmt: v4l2_format = unsafe { std::mem::zeroed() };
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        fmt.fmt.pix = v4l2_pix_format {
            width: requested.width,
            height: requested.height,
            pixelformat: requested.fourcc.to_fourcc(),
            field: V4L2_FIELD_ANY,
            bytesperline: 0,
            sizeimage: 0,
            colorspace: 0,
            priv_: 0,
            flags: 0,
            ycbcr_enc: 0,
            quantization: 0,
            xfer_func: 0,
        };
        unsafe { ioctl_with_ptr(fd, VIDIOC_S_FMT, &mut fmt) }
            .with_context(|| format!("VIDIOC_S_FMT failed for {requested}"))?;

        let pix = unsafe { fmt.fmt.pix };

        // 2. Negotiate frame interval (FPS)
        let mut parm: v4l2_streamparm = unsafe { std::mem::zeroed() };
        parm.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        if unsafe { ioctl_with_ptr(fd, VIDIOC_G_PARM, &mut parm) }.is_ok() {
            parm.parm.capture.timeperframe = v4l2_fract {
                numerator: requested.interval.num.max(1),
                denominator: requested.interval.den.max(1),
            };
            let _ = unsafe { ioctl_with_ptr(fd, VIDIOC_S_PARM, &mut parm) };
        }
        let negotiated_interval = unsafe {
            let tpf = parm.parm.capture.timeperframe;
            if tpf.numerator > 0 && tpf.denominator > 0 {
                Fraction::new(tpf.numerator, tpf.denominator)
            } else {
                requested.interval
            }
        };

        let negotiated_format = FrameFormat {
            fourcc: PixelFormat::from_fourcc(pix.pixelformat),
            width: pix.width,
            height: pix.height,
            interval: negotiated_interval,
            colorspace: decode_v4l2_color_info(pix.colorspace, pix.ycbcr_enc, pix.quantization),
        };

        // 3. Subscribe to control change events so auto-exposure/WB flag updates stream live
        for &ctrl_id in self.ctrl_types.keys() {
            let mut sub: v4l2_event_subscription = unsafe { std::mem::zeroed() };
            sub.type_ = V4L2_EVENT_CTRL;
            sub.id = ctrl_id;
            sub.flags = V4L2_EVENT_SUB_FL_ALLOW_FEEDBACK;
            let _ = unsafe { ioctl_with_ptr(fd, VIDIOC_SUBSCRIBE_EVENT, &mut sub) };
        }

        // 4. Request & mmap 4 kernel buffers
        let mut req: v4l2_requestbuffers = unsafe { std::mem::zeroed() };
        req.count = 4;
        req.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        req.memory = V4L2_MEMORY_MMAP;
        unsafe { ioctl_with_ptr(fd, VIDIOC_REQBUFS, &mut req) }.context("VIDIOC_REQBUFS failed")?;
        if req.count < 2 {
            bail!(
                "V4L2 driver allocated fewer than 2 mmap buffers ({})",
                req.count
            );
        }

        let mut mapped: Vec<MmapRegion> = Vec::with_capacity(req.count as usize);
        for index in 0..req.count {
            let mut buf: v4l2_buffer = unsafe { std::mem::zeroed() };
            buf.index = index;
            buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            unsafe { ioctl_with_ptr(fd, VIDIOC_QUERYBUF, &mut buf) }
                .context("VIDIOC_QUERYBUF failed")?;

            let offset = unsafe { buf.m.offset } as libc::off_t;
            let len = buf.length as usize;
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    offset,
                )
            };
            if ptr == libc::MAP_FAILED {
                bail!(
                    "mmap failed for V4L2 buffer {index}: {}",
                    io::Error::last_os_error()
                );
            }
            mapped.push(MmapRegion {
                ptr: ptr.cast::<u8>(),
                len,
            });
        }

        for index in 0..req.count {
            let mut buf: v4l2_buffer = unsafe { std::mem::zeroed() };
            buf.index = index;
            buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            unsafe { ioctl_with_ptr(fd, VIDIOC_QBUF, &mut buf) }.context("VIDIOC_QBUF failed")?;
        }

        let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE as libc::c_int;
        unsafe { ioctl_with_ptr(fd, VIDIOC_STREAMON, &mut buf_type) }
            .context("VIDIOC_STREAMON failed")?;

        // 5. Create eventfd for non-blocking shutdown wake
        let efd_raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if efd_raw < 0 {
            let _ = unsafe { ioctl_with_ptr(fd, VIDIOC_STREAMOFF, &mut buf_type) };
            bail!("eventfd failed: {}", io::Error::last_os_error());
        }
        let stop_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(efd_raw) });
        let worker_stop_fd = Arc::clone(&stop_fd);
        let worker_video_fd = Arc::clone(&self.fd);

        let join = thread::Builder::new()
            .name(format!("lecam-v4l2-{}", self.info.path))
            .spawn(move || {
                v4l2_stream_loop(
                    worker_video_fd,
                    worker_stop_fd,
                    mapped,
                    negotiated_format,
                    sink,
                );
            })?;

        Ok(StreamHandle::new(
            negotiated_format,
            move || {
                let one: u64 = 1;
                unsafe {
                    let _ = libc::write(
                        stop_fd.as_raw_fd(),
                        (&raw const one).cast::<libc::c_void>(),
                        std::mem::size_of::<u64>(),
                    );
                }
            },
            join,
        ))
    }
}

struct MmapRegion {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for MmapRegion {}

impl Drop for MmapRegion {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                let _ = libc::munmap(self.ptr.cast::<libc::c_void>(), self.len);
            }
        }
    }
}

fn v4l2_stream_loop(
    video_fd: Arc<OwnedFd>,
    stop_fd: Arc<OwnedFd>,
    mapped: Vec<MmapRegion>,
    format: FrameFormat,
    sink: FrameSink,
) {
    let vfd = video_fd.as_raw_fd();
    let sfd = stop_fd.as_raw_fd();
    let pool = FramePool::new(12);

    loop {
        let mut pfds = [
            libc::pollfd {
                fd: vfd,
                events: libc::POLLIN | libc::POLLPRI,
                revents: 0,
            },
            libc::pollfd {
                fd: sfd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 1000) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            (sink)(CaptureEvent::Error(format!("V4L2 poll failed: {err}")));
            break;
        }

        if (pfds[1].revents & libc::POLLIN) != 0 {
            break;
        }

        if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            (sink)(CaptureEvent::Error(
                "Camera disconnected or stream error".to_owned(),
            ));
            break;
        }

        if (pfds[0].revents & libc::POLLPRI) != 0 {
            while let Ok(ev) = dequeue_ctrl_event(vfd) {
                (sink)(ev);
            }
        }

        if (pfds[0].revents & libc::POLLIN) != 0 {
            let mut buf: v4l2_buffer = unsafe { std::mem::zeroed() };
            buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            if let Err(err) = unsafe { ioctl_with_ptr(vfd, VIDIOC_DQBUF, &mut buf) } {
                if err.kind() == io::ErrorKind::WouldBlock {
                    continue;
                }
                (sink)(CaptureEvent::Error(format!("VIDIOC_DQBUF failed: {err}")));
                break;
            }

            let idx = buf.index as usize;
            let used = (buf.bytesused as usize).min(mapped.get(idx).map_or(0, |m| m.len));
            let pooled = if used > 0 {
                let slice = unsafe { std::slice::from_raw_parts(mapped[idx].ptr, used) };
                Some(pool.acquire_from_slice(slice))
            } else {
                None
            };

            let ts = timeval_to_duration(buf.timestamp);
            let seq = u64::from(buf.sequence);

            // Re-queue buffer immediately before downstream work
            if let Err(err) = unsafe { ioctl_with_ptr(vfd, VIDIOC_QBUF, &mut buf) } {
                (sink)(CaptureEvent::Error(format!("VIDIOC_QBUF failed: {err}")));
                break;
            }

            if let Some(data) = pooled {
                (sink)(CaptureEvent::Frame(Frame {
                    format,
                    data,
                    ts,
                    seq,
                }));
            }
        }
    }

    // Teardown: STREAMOFF -> munmap -> REQBUFS(0)
    let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE as libc::c_int;
    let _ = unsafe { ioctl_with_ptr(vfd, VIDIOC_STREAMOFF, &mut buf_type) };
    drop(mapped);
    let mut req: v4l2_requestbuffers = unsafe { std::mem::zeroed() };
    req.count = 0;
    req.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    req.memory = V4L2_MEMORY_MMAP;
    let _ = unsafe { ioctl_with_ptr(vfd, VIDIOC_REQBUFS, &mut req) };
}

fn dequeue_ctrl_event(fd: RawFd) -> io::Result<CaptureEvent> {
    let mut ev: v4l2_event = unsafe { std::mem::zeroed() };
    unsafe { ioctl_with_ptr(fd, VIDIOC_DQEVENT, &mut ev) }?;
    if ev.type_ == V4L2_EVENT_CTRL {
        let ctrl = unsafe { ev.u.ctrl };
        let value = if ctrl.type_ == V4L2_CTRL_TYPE_INTEGER64 {
            ctrl.value64
        } else {
            i64::from(ctrl.value64 as i32)
        };
        Ok(CaptureEvent::ControlChanged {
            id: ev.id,
            value,
            flags: ControlFlags::from_bits_retain(ctrl.flags),
        })
    } else {
        Err(io::Error::from(io::ErrorKind::WouldBlock))
    }
}

fn timeval_to_duration(tv: libc::timeval) -> Duration {
    if tv.tv_sec < 0 || tv.tv_usec < 0 {
        return monotonic_now();
    }
    Duration::new(tv.tv_sec as u64, (tv.tv_usec as u32).saturating_mul(1000))
}

pub(crate) fn monotonic_now() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 && ts.tv_sec >= 0 {
        Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
    } else {
        Duration::ZERO
    }
}

fn enumerate_frame_sizes(fd: RawFd, pixfmt: u32) -> Vec<SizeCaps> {
    let mut sizes = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut fse: v4l2_frmsizeenum = unsafe { std::mem::zeroed() };
        fse.index = idx;
        fse.pixel_format = pixfmt;
        if unsafe { ioctl_with_ptr(fd, VIDIOC_ENUM_FRAMESIZES, &mut fse) }.is_err() {
            break;
        }
        match fse.type_ {
            V4L2_FRMSIZE_TYPE_DISCRETE => {
                let d = unsafe { fse.u.discrete };
                let intervals = enumerate_frame_intervals(fd, pixfmt, d.width, d.height);
                sizes.push(SizeCaps {
                    width: d.width,
                    height: d.height,
                    intervals,
                    stepwise: false,
                });
            }
            V4L2_FRMSIZE_TYPE_STEPWISE | V4L2_FRMSIZE_TYPE_CONTINUOUS => {
                let sw = unsafe { fse.u.stepwise };
                for (w, h) in [
                    (640, 480),
                    (1280, 720),
                    (1920, 1080),
                    (2560, 1440),
                    (3840, 2160),
                ] {
                    if w >= sw.min_width
                        && w <= sw.max_width
                        && h >= sw.min_height
                        && h <= sw.max_height
                    {
                        let intervals = enumerate_frame_intervals(fd, pixfmt, w, h);
                        sizes.push(SizeCaps {
                            width: w,
                            height: h,
                            intervals,
                            stepwise: true,
                        });
                    }
                }
                if sizes.is_empty() {
                    let intervals =
                        enumerate_frame_intervals(fd, pixfmt, sw.max_width, sw.max_height);
                    sizes.push(SizeCaps {
                        width: sw.max_width,
                        height: sw.max_height,
                        intervals,
                        stepwise: true,
                    });
                }
                break;
            }
            _ => break,
        }
        idx += 1;
    }
    sizes.sort_by_key(|s| (s.width, s.height));
    sizes.dedup_by_key(|s| (s.width, s.height));
    sizes
}

fn enumerate_frame_intervals(fd: RawFd, pixfmt: u32, width: u32, height: u32) -> Vec<Fraction> {
    let mut intervals = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut fie: v4l2_frmivalenum = unsafe { std::mem::zeroed() };
        fie.index = idx;
        fie.pixel_format = pixfmt;
        fie.width = width;
        fie.height = height;
        if unsafe { ioctl_with_ptr(fd, VIDIOC_ENUM_FRAMEINTERVALS, &mut fie) }.is_err() {
            break;
        }
        match fie.type_ {
            V4L2_FRMIVAL_TYPE_DISCRETE => {
                let d = unsafe { fie.u.discrete };
                if d.numerator > 0 && d.denominator > 0 {
                    intervals.push(Fraction::new(d.numerator, d.denominator));
                }
            }
            V4L2_FRMIVAL_TYPE_STEPWISE | V4L2_FRMIVAL_TYPE_CONTINUOUS => {
                let sw = unsafe { fie.u.stepwise };
                let min_fps =
                    Fraction::new(sw.max.numerator.max(1), sw.max.denominator.max(1)).fps();
                let max_fps =
                    Fraction::new(sw.min.numerator.max(1), sw.min.denominator.max(1)).fps();
                for candidate_fps in [15u32, 24, 30, 60, 120] {
                    let f = f64::from(candidate_fps);
                    if f + 0.1 >= min_fps && f - 0.1 <= max_fps {
                        intervals.push(Fraction::from_fps(candidate_fps));
                    }
                }
                if intervals.is_empty() && sw.min.numerator > 0 && sw.min.denominator > 0 {
                    intervals.push(Fraction::new(sw.min.numerator, sw.min.denominator));
                }
                break;
            }
            _ => break,
        }
        idx += 1;
    }
    if intervals.is_empty() {
        intervals.push(Fraction::from_fps(30));
    }
    intervals
}

fn enumerate_menu_items(fd: RawFd, id: u32, min: u32, max: u32) -> Vec<MenuItem> {
    let mut items = Vec::new();
    for index in min..=max {
        let mut qm: v4l2_querymenu = unsafe { std::mem::zeroed() };
        qm.id = id;
        qm.index = index;
        if unsafe { ioctl_with_ptr(fd, VIDIOC_QUERYMENU, &mut qm) }.is_ok() {
            let name_bytes = unsafe { qm.u.name };
            items.push(MenuItem {
                index,
                label: c_bytes_to_string(&name_bytes),
            });
        }
    }
    items
}

fn enumerate_int_menu_items(fd: RawFd, id: u32, min: u32, max: u32) -> Vec<(u32, i64)> {
    let mut items = Vec::new();
    for index in min..=max {
        let mut qm: v4l2_querymenu = unsafe { std::mem::zeroed() };
        qm.id = id;
        qm.index = index;
        if unsafe { ioctl_with_ptr(fd, VIDIOC_QUERYMENU, &mut qm) }.is_ok() {
            let val = unsafe { qm.u.value };
            items.push((index, val));
        }
    }
    items
}

fn read_control_value(fd: RawFd, id: u32, ty: u32) -> io::Result<i64> {
    if ty == V4L2_CTRL_TYPE_INTEGER64 {
        let mut ec: v4l2_ext_control = unsafe { std::mem::zeroed() };
        ec.id = id;
        let mut ecs = v4l2_ext_controls {
            which: V4L2_CTRL_WHICH_CUR_VAL,
            count: 1,
            error_idx: 0,
            request_fd: 0,
            reserved: [0],
            controls: &mut ec,
        };
        unsafe { ioctl_with_ptr(fd, VIDIOC_G_EXT_CTRLS, &mut ecs) }?;
        return Ok(unsafe { ec.u.value64 });
    }
    let mut c = v4l2_control { id, value: 0 };
    if unsafe { ioctl_with_ptr(fd, VIDIOC_G_CTRL, &mut c) }.is_ok() {
        return Ok(i64::from(c.value));
    }
    let mut ec: v4l2_ext_control = unsafe { std::mem::zeroed() };
    ec.id = id;
    let mut ecs = v4l2_ext_controls {
        which: V4L2_CTRL_WHICH_CUR_VAL,
        count: 1,
        error_idx: 0,
        request_fd: 0,
        reserved: [0],
        controls: &mut ec,
    };
    unsafe { ioctl_with_ptr(fd, VIDIOC_G_EXT_CTRLS, &mut ecs) }?;
    Ok(i64::from(unsafe { ec.u.value }))
}

fn write_control_value(fd: RawFd, id: u32, ty: u32, value: i64) -> io::Result<()> {
    if ty == V4L2_CTRL_TYPE_INTEGER64 {
        let mut ec: v4l2_ext_control = unsafe { std::mem::zeroed() };
        ec.id = id;
        ec.u.value64 = value;
        let mut ecs = v4l2_ext_controls {
            which: V4L2_CTRL_WHICH_CUR_VAL,
            count: 1,
            error_idx: 0,
            request_fd: 0,
            reserved: [0],
            controls: &mut ec,
        };
        return unsafe { ioctl_with_ptr(fd, VIDIOC_S_EXT_CTRLS, &mut ecs) };
    }
    let mut c = v4l2_control {
        id,
        value: value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    };
    if unsafe { ioctl_with_ptr(fd, VIDIOC_S_CTRL, &mut c) }.is_ok() {
        return Ok(());
    }
    let mut ec: v4l2_ext_control = unsafe { std::mem::zeroed() };
    ec.id = id;
    ec.u.value = c.value;
    let mut ecs = v4l2_ext_controls {
        which: V4L2_CTRL_WHICH_CUR_VAL,
        count: 1,
        error_idx: 0,
        request_fd: 0,
        reserved: [0],
        controls: &mut ec,
    };
    unsafe { ioctl_with_ptr(fd, VIDIOC_S_EXT_CTRLS, &mut ecs) }
}

fn decode_v4l2_color_info(colorspace: u32, ycbcr_enc: u32, quantization: u32) -> ColorInfo {
    let space = match ycbcr_enc {
        V4L2_YCBCR_ENC_709 => ColorSpace::Bt709,
        V4L2_YCBCR_ENC_601 => ColorSpace::Bt601,
        V4L2_YCBCR_ENC_BT2020 => ColorSpace::Bt2020,
        _ => match colorspace {
            V4L2_COLORSPACE_REC709 => ColorSpace::Bt709,
            V4L2_COLORSPACE_SMPTE170M => ColorSpace::Bt601,
            V4L2_COLORSPACE_SRGB => ColorSpace::Srgb,
            V4L2_COLORSPACE_BT2020 => ColorSpace::Bt2020,
            _ => ColorSpace::Default,
        },
    };
    let range = match quantization {
        V4L2_QUANTIZATION_FULL_RANGE => ColorRange::Full,
        V4L2_QUANTIZATION_LIM_RANGE => ColorRange::Limited,
        _ => ColorRange::Default,
    };
    ColorInfo { space, range }
}
