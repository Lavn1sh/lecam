//! Multi-app PipeWire video capture backend.
//!
//! When WirePlumber exposes a physical V4L2 webcam as a PipeWire `Video/Source` node
//! (`api.v4l2.path == "/dev/videoN"`), streaming through PipeWire lets LeCam, OBS Studio,
//! Firefox, and Chromium share the exact same physical camera simultaneously—while direct
//! V4L2 `VIDIOC_G_CTRL` / `VIDIOC_S_CTRL` calls continue controlling hardware Exposure,
//! Focus, Gain, White Balance, and Zoom in real time.

use std::collections::HashMap;

#[cfg(feature = "pipewire")]
use std::{cell::RefCell, rc::Rc, sync::Arc, thread, time::Duration};

#[cfg(feature = "pipewire")]
use anyhow::{Result, bail};
#[cfg(feature = "pipewire")]
use lecam_core::{
    ColorInfo, ColorRange, ColorSpace, Fraction, Frame, FrameFormat, FramePool, PixelFormat,
};

#[cfg(feature = "pipewire")]
use crate::{CaptureEvent, FrameSink, StreamHandle};

/// PipeWire `Video/Source` node corresponding to a physical V4L2 camera path.
#[derive(Clone, Debug)]
pub struct PipeWireNodeMatch {
    pub node_id: u32,
    pub object_serial: Option<String>,
    pub node_name: Option<String>,
    pub v4l2_path: String,
}

/// Discovers PipeWire `Video/Source` nodes backed by V4L2 devices (`api.v4l2.path -> node`).
/// Returns an empty map cleanly when PipeWire is unavailable or running outside a user session.
pub fn discover_pipewire_v4l2_nodes() -> HashMap<String, PipeWireNodeMatch> {
    #[cfg(feature = "pipewire")]
    {
        discover_pipewire_v4l2_nodes_impl().unwrap_or_default()
    }
    #[cfg(not(feature = "pipewire"))]
    {
        HashMap::new()
    }
}

/// Finds the active PipeWire camera node backing `v4l2_path` (e.g. `"/dev/video0"`).
pub fn find_pipewire_node_for_v4l2(v4l2_path: &str) -> Option<PipeWireNodeMatch> {
    discover_pipewire_v4l2_nodes().remove(v4l2_path)
}

#[cfg(feature = "pipewire")]
fn extract_v4l2_path(props: &pipewire::spa::utils::dict::DictRef) -> Option<String> {
    if let Some(p) = props.get("api.v4l2.path").filter(|p| !p.is_empty()) {
        return Some(p.to_owned());
    }
    if let Some(p) = props
        .get("object.path")
        .and_then(|p| p.strip_prefix("v4l2:"))
        .filter(|p| !p.is_empty())
    {
        return Some(p.to_owned());
    }
    None
}

#[cfg(feature = "pipewire")]
fn discover_pipewire_v4l2_nodes_impl() -> Result<HashMap<String, PipeWireNodeMatch>> {
    use pipewire as pw;
    use std::cell::Cell;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;

    let found: Rc<RefCell<HashMap<String, PipeWireNodeMatch>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let bound_nodes: Rc<RefCell<Vec<(pw::node::Node, pw::node::NodeListener)>>> =
        Rc::new(RefCell::new(Vec::new()));

    let pending_sync = Rc::new(Cell::new(core.sync(0)?));

    let found_cb = Rc::clone(&found);
    let bound_cb = Rc::clone(&bound_nodes);
    let reg_cb = registry.clone();
    let core_cb = core.clone();
    let sync_cb = Rc::clone(&pending_sync);

    let _reg_listener = registry
        .add_listener_local()
        .global(move |global| {
            if global.type_ != pw::types::ObjectType::Node {
                return;
            }
            let Some(props) = global.props else {
                return;
            };
            let Some(media_class) = props.get("media.class") else {
                return;
            };
            if !media_class.contains("Video/Source") {
                return;
            }
            // Never capture our own PipeWire virtual camera node.
            if props.get("node.name") == Some("lecam_virtual_camera") {
                return;
            }

            let node_id = global.id;
            let global_serial = props.get("object.serial").map(ToOwned::to_owned);
            let global_name = props.get("node.name").map(ToOwned::to_owned);

            if let Some(v4l2_path) = extract_v4l2_path(props) {
                found_cb.borrow_mut().insert(
                    v4l2_path.clone(),
                    PipeWireNodeMatch {
                        node_id,
                        object_serial: global_serial,
                        node_name: global_name,
                        v4l2_path,
                    },
                );
                return;
            }

            // PipeWire's registry global dict often omits `api.v4l2.path`; bind the Video/Source
            // node to inspect its full `Node::info` property dictionary before our sync barrier.
            if let Ok(node) = reg_cb.bind::<pw::node::Node, _>(global) {
                let found_info = Rc::clone(&found_cb);
                let listener = node
                    .add_listener_local()
                    .info(move |info| {
                        let Some(info_props) = info.props() else {
                            return;
                        };
                        if info_props.get("node.name") == Some("lecam_virtual_camera") {
                            return;
                        }
                        if let Some(v4l2_path) = extract_v4l2_path(info_props) {
                            found_info.borrow_mut().insert(
                                v4l2_path.clone(),
                                PipeWireNodeMatch {
                                    node_id,
                                    object_serial: info_props
                                        .get("object.serial")
                                        .map(ToOwned::to_owned)
                                        .or_else(|| global_serial.clone()),
                                    node_name: info_props
                                        .get("node.name")
                                        .map(ToOwned::to_owned)
                                        .or_else(|| global_name.clone()),
                                    v4l2_path,
                                },
                            );
                        }
                    })
                    .register();
                bound_cb.borrow_mut().push((node, listener));
                if let Ok(next_seq) = core_cb.sync(0) {
                    sync_cb.set(next_seq);
                }
            }
        })
        .register();

    let mainloop_done = mainloop.clone();
    let sync_done = Rc::clone(&pending_sync);
    let _core_listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == sync_done.get() {
                mainloop_done.quit();
            }
        })
        .error({
            let ml = mainloop.clone();
            move |_, _, _, _| ml.quit()
        })
        .register();

    // Safety timeout so discovery never blocks if the daemon is unresponsive.
    let mainloop_timer = mainloop.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        mainloop_timer.quit();
    });
    let _ = timer.update_timer(Some(Duration::from_millis(450)), None);

    mainloop.run();

    let result = found.borrow().clone();
    Ok(result)
}

#[cfg(feature = "pipewire")]
pub fn start_pipewire_stream(
    node: &PipeWireNodeMatch,
    requested: &FrameFormat,
    sink: Arc<parking_lot::Mutex<FrameSink>>,
) -> Result<StreamHandle> {
    let node_clone = node.clone();
    let req = *requested;
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<FrameFormat, String>>();
    let (quit_tx, quit_rx) = pipewire::channel::channel::<()>();

    let join = thread::Builder::new()
        .name("lecam-pw-capture".to_owned())
        .spawn(move || {
            if let Err(err) = run_pw_capture_loop(&node_clone, req, sink, quit_rx, &ready_tx) {
                let _ = ready_tx.send(Err(err));
            }
        })?;

    match ready_rx.recv_timeout(Duration::from_millis(2500)) {
        Ok(Ok(negotiated)) => Ok(StreamHandle::new(
            negotiated,
            move || {
                let _ = quit_tx.send(());
            },
            join,
        )),
        Ok(Err(err)) => {
            let _ = quit_tx.send(());
            let _ = join.join();
            bail!("PipeWire capture failed: {err}");
        }
        Err(_) => {
            let _ = quit_tx.send(());
            let _ = join.join();
            bail!("Timed out negotiating PipeWire video stream");
        }
    }
}

#[cfg(feature = "pipewire")]
fn monotonic_now() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid mutable pointer to `libc::timespec`.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    Duration::new(ts.tv_sec.max(0) as u64, ts.tv_nsec.max(0) as u32)
}

#[cfg(feature = "pipewire")]
struct CaptureStreamState {
    format: FrameFormat,
    format_negotiated: bool,
    streaming_signaled: bool,
    sequence: u64,
    pool: FramePool,
}

#[cfg(feature = "pipewire")]
fn run_pw_capture_loop(
    node: &PipeWireNodeMatch,
    requested: FrameFormat,
    sink: Arc<parking_lot::Mutex<FrameSink>>,
    quit_rx: pipewire::channel::Receiver<()>,
    ready_tx: &std::sync::mpsc::Sender<Result<FrameFormat, String>>,
) -> Result<(), String> {
    use pipewire as pw;
    use pw::{properties::properties, spa};

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| e.to_string())?;

    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Camera",
        *pw::keys::APP_NAME => "LeCam",
        "node.name" => "lecam_capture",
    };
    if let Some(serial) = &node.object_serial {
        props.insert("target.object", serial.as_str());
    } else if let Some(name) = &node.node_name {
        props.insert("target.object", name.as_str());
    }

    let stream = pw::stream::StreamRc::new(core, "lecam-camera-capture", props)
        .map_err(|e| e.to_string())?;

    let state = CaptureStreamState {
        format: requested,
        format_negotiated: false,
        streaming_signaled: false,
        sequence: 0,
        pool: FramePool::new(6),
    };

    let ready_state = ready_tx.clone();
    let ready_param = ready_tx.clone();
    let ready_proc = ready_tx.clone();
    let sink_state = Arc::clone(&sink);
    let sink_proc = Arc::clone(&sink);
    let mainloop_err = mainloop.clone();

    let _listener = stream
        .add_local_listener_with_user_data(state)
        .state_changed(move |_stream, st, _old, new| match new {
            pw::stream::StreamState::Streaming => {
                if st.format_negotiated && !st.streaming_signaled {
                    st.streaming_signaled = true;
                    let _ = ready_state.send(Ok(st.format));
                }
            }
            pw::stream::StreamState::Error(msg) => {
                if !st.streaming_signaled {
                    st.streaming_signaled = true;
                    let _ = ready_state.send(Err(msg.clone()));
                } else {
                    (sink_state.lock())(CaptureEvent::Error(format!(
                        "PipeWire capture stream error: {msg}"
                    )));
                }
                mainloop_err.quit();
            }
            _ => {}
        })
        .param_changed(move |stream, st, id, param| {
            let Some(param) = param else {
                return;
            };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            if let Some(parsed) = parse_negotiated_video_format(param, st.format) {
                st.format = parsed;
                st.format_negotiated = true;

                // Ensure PipeWire maps buffers in CPU-readable memory (MemFd or MemPtr).
                let buffers_bytes = serialize_capture_buffers_pod();
                if let Some(buffers_pod) = spa::pod::Pod::from_bytes(&buffers_bytes) {
                    let mut params = [buffers_pod];
                    let _ = stream.update_params(&mut params);
                }

                if !st.streaming_signaled
                    && matches!(stream.state(), pw::stream::StreamState::Streaming)
                {
                    st.streaming_signaled = true;
                    let _ = ready_param.send(Ok(st.format));
                }
            }
        })
        .process(move |stream, st| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            if !st.streaming_signaled && st.format_negotiated {
                st.streaming_signaled = true;
                let _ = ready_proc.send(Ok(st.format));
            }
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else {
                return;
            };
            let chunk = d.chunk();
            let offset = chunk.offset() as usize;
            let size = chunk.size() as usize;
            if size == 0 {
                return;
            }
            let Some(slice) = d.data() else {
                return;
            };
            if offset.saturating_add(size) > slice.len() {
                return;
            }

            let pooled = st.pool.acquire_from_slice(&slice[offset..offset + size]);

            st.sequence = st.sequence.wrapping_add(1);
            (sink_proc.lock())(CaptureEvent::Frame(Frame {
                format: st.format,
                data: pooled,
                ts: monotonic_now(),
                seq: st.sequence,
            }));
        })
        .register()
        .map_err(|e| e.to_string())?;

    let pod_buffers = build_capture_enum_format_pods(requested);
    let mut pods: Vec<&spa::pod::Pod> = pod_buffers
        .iter()
        .filter_map(|buf| spa::pod::Pod::from_bytes(buf))
        .collect();

    let target_id = if node.object_serial.is_none() && node.node_name.is_none() {
        Some(node.node_id)
    } else {
        None
    };

    stream
        .connect(
            spa::utils::Direction::Input,
            target_id,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut pods,
        )
        .map_err(|e| e.to_string())?;

    let mainloop_quit = mainloop.clone();
    let _quit_attach = quit_rx.attach(mainloop.loop_(), move |_| {
        mainloop_quit.quit();
    });

    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}

#[cfg(feature = "pipewire")]
fn serialize_pod(obj: &pipewire::spa::pod::Object) -> Vec<u8> {
    use pipewire::spa;
    let mut buf = Vec::with_capacity(256);
    let _ = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(&mut buf),
        &spa::pod::Value::Object(obj.clone()),
    );
    buf
}

#[cfg(feature = "pipewire")]
fn serialize_capture_buffers_pod() -> Vec<u8> {
    use pipewire::spa;
    let data_types: i32 = (1 << spa::buffer::DataType::MemFd.as_raw())
        | (1 << spa::buffer::DataType::MemPtr.as_raw());
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![
            spa::pod::Property {
                key: spa::sys::SPA_PARAM_BUFFERS_buffers,
                flags: spa::pod::PropertyFlags::empty(),
                value: spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(spa::utils::Choice(
                    spa::utils::ChoiceFlags::empty(),
                    spa::utils::ChoiceEnum::Range {
                        default: 4,
                        min: 2,
                        max: 16,
                    },
                ))),
            },
            spa::pod::Property {
                key: spa::sys::SPA_PARAM_BUFFERS_dataType,
                flags: spa::pod::PropertyFlags::empty(),
                value: spa::pod::Value::Int(data_types),
            },
        ],
    };
    serialize_pod(&obj)
}

#[cfg(feature = "pipewire")]
fn build_capture_enum_format_pods(requested: FrameFormat) -> Vec<Vec<u8>> {
    use pipewire::spa;

    let req_w = requested.width.clamp(160, 3840);
    let req_h = requested.height.clamp(120, 2160);
    let req_fps = requested.interval.fps_rounded().clamp(1, 120);

    let size_exact = spa::pod::Value::Rectangle(spa::utils::Rectangle {
        width: req_w,
        height: req_h,
    });
    let size_range = spa::pod::Value::Choice(spa::pod::ChoiceValue::Rectangle(spa::utils::Choice(
        spa::utils::ChoiceFlags::empty(),
        spa::utils::ChoiceEnum::Range {
            default: spa::utils::Rectangle {
                width: req_w,
                height: req_h,
            },
            min: spa::utils::Rectangle {
                width: 160,
                height: 120,
            },
            max: spa::utils::Rectangle {
                width: 3840,
                height: 2160,
            },
        },
    )));
    let fps_range = spa::pod::Value::Choice(spa::pod::ChoiceValue::Fraction(spa::utils::Choice(
        spa::utils::ChoiceFlags::empty(),
        spa::utils::ChoiceEnum::Range {
            default: spa::utils::Fraction {
                num: req_fps,
                denom: 1,
            },
            min: spa::utils::Fraction { num: 1, denom: 1 },
            max: spa::utils::Fraction { num: 120, denom: 1 },
        },
    )));

    let make_mjpg_pod = |size_val: spa::pod::Value| {
        serialize_pod(&spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(),
            properties: vec![
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::MediaType.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: spa::pod::Value::Id(spa::utils::Id(
                        spa::param::format::MediaType::Video.as_raw(),
                    )),
                },
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::MediaSubtype.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: spa::pod::Value::Id(spa::utils::Id(
                        spa::param::format::MediaSubtype::Mjpg.as_raw(),
                    )),
                },
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::VideoSize.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: size_val,
                },
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::VideoFramerate.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: fps_range.clone(),
                },
            ],
        })
    };

    let make_raw_pod = |fmt_val: spa::pod::Value, size_val: spa::pod::Value| {
        serialize_pod(&spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(),
            properties: vec![
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::MediaType.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: spa::pod::Value::Id(spa::utils::Id(
                        spa::param::format::MediaType::Video.as_raw(),
                    )),
                },
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::MediaSubtype.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: spa::pod::Value::Id(spa::utils::Id(
                        spa::param::format::MediaSubtype::Raw.as_raw(),
                    )),
                },
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::VideoFormat.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: fmt_val,
                },
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::VideoSize.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: size_val,
                },
                spa::pod::Property {
                    key: spa::param::format::FormatProperties::VideoFramerate.as_raw(),
                    flags: spa::pod::PropertyFlags::empty(),
                    value: fps_range.clone(),
                },
            ],
        })
    };

    let all_raw_formats = vec![
        spa::utils::Id(spa::param::video::VideoFormat::YUY2.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::NV12.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::I420.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::BGRx.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::BGRA.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::RGBx.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::RGBA.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::RGB.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::BGR.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::UYVY.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::YV12.as_raw()),
        spa::utils::Id(spa::param::video::VideoFormat::GRAY8.as_raw()),
    ];
    let raw_choice = |default_fmt: spa::param::video::VideoFormat| {
        spa::pod::Value::Choice(spa::pod::ChoiceValue::Id(spa::utils::Choice(
            spa::utils::ChoiceFlags::empty(),
            spa::utils::ChoiceEnum::Enum {
                default: spa::utils::Id(default_fmt.as_raw()),
                alternatives: all_raw_formats.clone(),
            },
        )))
    };

    let mut pods = Vec::with_capacity(4);
    if requested.fourcc == PixelFormat::Mjpeg {
        // 1. Exact MJPEG size requested by user
        pods.push(make_mjpg_pod(size_exact));
        // 2. Any MJPEG size (for sharing with another app at a different resolution)
        pods.push(make_mjpg_pod(size_range.clone()));
        // 3. Any raw format (for sharing when another app opened the camera in YUY2/NV12)
        pods.push(make_raw_pod(
            raw_choice(spa::param::video::VideoFormat::YUY2),
            size_range,
        ));
    } else if let Some(spa_fmt) = pixel_format_to_spa_video_format(requested.fourcc) {
        // 1. Exact raw format & resolution requested by user
        pods.push(make_raw_pod(
            spa::pod::Value::Id(spa::utils::Id(spa_fmt.as_raw())),
            size_exact,
        ));
        // 2. Flexible raw formats & sizes
        pods.push(make_raw_pod(raw_choice(spa_fmt), size_range.clone()));
        // 3. MJPEG fallback if another app already opened the camera in MJPEG
        pods.push(make_mjpg_pod(size_range));
    } else {
        pods.push(make_mjpg_pod(size_range.clone()));
        pods.push(make_raw_pod(
            raw_choice(spa::param::video::VideoFormat::YUY2),
            size_range,
        ));
    }

    pods
}

#[cfg(feature = "pipewire")]
fn parse_negotiated_video_format(
    param: &pipewire::spa::pod::Pod,
    fallback: FrameFormat,
) -> Option<FrameFormat> {
    use pipewire::spa;
    let (media_type, media_subtype) = spa::param::format_utils::parse_format(param).ok()?;
    if media_type != spa::param::format::MediaType::Video {
        return None;
    }

    if media_subtype == spa::param::format::MediaSubtype::Raw {
        let mut info = spa::param::video::VideoInfoRaw::default();
        info.parse(param).ok()?;
        let fourcc = spa_video_format_to_pixel_format(info.format())?;
        let sz = info.size();
        let fr = info.framerate();
        let interval = if fr.num > 0 && fr.denom > 0 {
            Fraction::new(fr.denom, fr.num)
        } else {
            fallback.interval
        };
        return Some(FrameFormat {
            fourcc,
            width: sz.width.max(16),
            height: sz.height.max(16),
            interval,
            colorspace: ColorInfo {
                space: ColorSpace::Default,
                range: ColorRange::Default,
            },
        });
    }

    if media_subtype == spa::param::format::MediaSubtype::Mjpg
        || media_subtype == spa::param::format::MediaSubtype::Jpeg
    {
        let mut width = fallback.width;
        let mut height = fallback.height;
        let mut interval = fallback.interval;

        if let Ok((_, spa::pod::Value::Object(obj))) =
            spa::pod::deserialize::PodDeserializer::deserialize_from::<spa::pod::Value>(
                param.as_bytes(),
            )
        {
            for prop in obj.properties {
                if prop.key == spa::param::format::FormatProperties::VideoSize.as_raw()
                    && let spa::pod::Value::Rectangle(r) = prop.value
                    && r.width >= 16
                    && r.height >= 16
                {
                    width = r.width;
                    height = r.height;
                } else if prop.key == spa::param::format::FormatProperties::VideoFramerate.as_raw()
                    && let spa::pod::Value::Fraction(fr) = prop.value
                    && fr.num > 0
                    && fr.denom > 0
                {
                    interval = Fraction::new(fr.denom, fr.num);
                }
            }
        }

        return Some(FrameFormat {
            fourcc: PixelFormat::Mjpeg,
            width,
            height,
            interval,
            colorspace: ColorInfo::default(),
        });
    }

    None
}

#[cfg(feature = "pipewire")]
pub(crate) fn pixel_format_to_spa_video_format(
    fmt: PixelFormat,
) -> Option<pipewire::spa::param::video::VideoFormat> {
    use pipewire::spa::param::video::VideoFormat;
    match fmt {
        PixelFormat::Yuyv => Some(VideoFormat::YUY2),
        PixelFormat::Uyvy => Some(VideoFormat::UYVY),
        PixelFormat::Nv12 => Some(VideoFormat::NV12),
        PixelFormat::Yu12 => Some(VideoFormat::I420),
        PixelFormat::Yv12 => Some(VideoFormat::YV12),
        PixelFormat::Rgb24 => Some(VideoFormat::RGB),
        PixelFormat::Bgr24 => Some(VideoFormat::BGR),
        PixelFormat::Rgba => Some(VideoFormat::RGBA),
        PixelFormat::Bgra => Some(VideoFormat::BGRA),
        PixelFormat::Grey => Some(VideoFormat::GRAY8),
        _ => None,
    }
}

#[cfg(feature = "pipewire")]
pub(crate) fn spa_video_format_to_pixel_format(
    fmt: pipewire::spa::param::video::VideoFormat,
) -> Option<PixelFormat> {
    use pipewire::spa::param::video::VideoFormat;
    match fmt {
        VideoFormat::YUY2 => Some(PixelFormat::Yuyv),
        VideoFormat::UYVY => Some(PixelFormat::Uyvy),
        VideoFormat::NV12 => Some(PixelFormat::Nv12),
        VideoFormat::I420 => Some(PixelFormat::Yu12),
        VideoFormat::YV12 => Some(PixelFormat::Yv12),
        VideoFormat::RGB => Some(PixelFormat::Rgb24),
        VideoFormat::BGR => Some(PixelFormat::Bgr24),
        VideoFormat::RGBA | VideoFormat::RGBx => Some(PixelFormat::Rgba),
        VideoFormat::BGRA | VideoFormat::BGRx => Some(PixelFormat::Bgra),
        VideoFormat::GRAY8 => Some(PixelFormat::Grey),
        _ => None,
    }
}

#[cfg(all(test, feature = "pipewire"))]
mod tests {
    use super::*;
    use pipewire::spa::param::video::VideoFormat;

    #[test]
    fn pixel_format_spa_mapping_round_trips() {
        let pairs = [
            (PixelFormat::Yuyv, VideoFormat::YUY2),
            (PixelFormat::Nv12, VideoFormat::NV12),
            (PixelFormat::Yu12, VideoFormat::I420),
            (PixelFormat::Bgra, VideoFormat::BGRA),
            (PixelFormat::Rgba, VideoFormat::RGBA),
            (PixelFormat::Rgb24, VideoFormat::RGB),
            (PixelFormat::Grey, VideoFormat::GRAY8),
        ];
        for (pf, vf) in pairs {
            assert_eq!(pixel_format_to_spa_video_format(pf), Some(vf));
            assert_eq!(spa_video_format_to_pixel_format(vf), Some(pf));
        }
        assert_eq!(
            spa_video_format_to_pixel_format(VideoFormat::BGRx),
            Some(PixelFormat::Bgra)
        );
    }

    #[test]
    fn builds_valid_capture_enum_format_pods_for_mjpeg_and_raw() {
        let mjpg_pods =
            build_capture_enum_format_pods(FrameFormat::new(PixelFormat::Mjpeg, 1280, 720, 30));
        assert_eq!(mjpg_pods.len(), 3);
        for buf in &mjpg_pods {
            let pod = pipewire::spa::pod::Pod::from_bytes(buf).expect("valid SPA pod");
            let (mt, _) = pipewire::spa::param::format_utils::parse_format(pod)
                .expect("parsable video format pod");
            assert_eq!(mt, pipewire::spa::param::format::MediaType::Video);
        }

        let yuyv_pods =
            build_capture_enum_format_pods(FrameFormat::new(PixelFormat::Yuyv, 640, 480, 30));
        assert_eq!(yuyv_pods.len(), 3);
    }
}
