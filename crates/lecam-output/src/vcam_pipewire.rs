use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::Result;
use parking_lot::Mutex;

use crate::vcam_loopback::{generate_paused_bgra_frame, generate_paused_yuyv_frame};

struct SharedPwFrame {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    yuyv: Vec<u8>,
    paused_bgra: Vec<u8>,
    paused_yuyv: Vec<u8>,
    paused: bool,
}

pub struct PipeWireVirtualCam {
    shared: Arc<Mutex<SharedPwFrame>>,
    alive: Arc<AtomicBool>,
    #[cfg(feature = "pipewire")]
    quit_tx: Option<pipewire::channel::Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl PipeWireVirtualCam {
    #[cfg(feature = "pipewire")]
    pub fn start(width: u32, height: u32, fps: u32) -> Result<Self> {
        let width = (width & !1).max(64);
        let height = (height & !1).max(64);
        let fps = fps.clamp(5, 120);
        let paused_bgra = generate_paused_bgra_frame(width, height);
        let paused_yuyv = generate_paused_yuyv_frame(width, height);

        let shared = Arc::new(Mutex::new(SharedPwFrame {
            width,
            height,
            bgra: paused_bgra.clone(),
            yuyv: paused_yuyv.clone(),
            paused_bgra,
            paused_yuyv,
            paused: false,
        }));
        let shared_bg = Arc::clone(&shared);
        let alive = Arc::new(AtomicBool::new(true));
        let alive_bg = Arc::clone(&alive);

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (quit_tx, quit_rx) = pipewire::channel::channel::<()>();

        let join = thread::Builder::new()
            .name("lecam-pw-vircam".to_owned())
            .spawn(move || {
                if let Err(err) =
                    run_pw_vircam_loop(width, height, fps, shared_bg, quit_rx, &ready_tx)
                {
                    let _ = ready_tx.send(Err(err));
                }
                alive_bg.store(false, Ordering::Relaxed);
            })?;

        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                shared,
                alive,
                quit_tx: Some(quit_tx),
                join: Some(join),
            }),
            Ok(Err(err)) => {
                let _ = join.join();
                anyhow::bail!("PipeWire virtual camera failed to start: {err}");
            }
            Err(_) => {
                let _ = quit_tx.send(());
                anyhow::bail!("Timed out connecting to PipeWire daemon");
            }
        }
    }

    #[cfg(not(feature = "pipewire"))]
    pub fn start(_width: u32, _height: u32, _fps: u32) -> Result<Self> {
        let _ = (
            generate_paused_bgra_frame,
            generate_paused_yuyv_frame,
            Duration::ZERO,
        );
        anyhow::bail!("PipeWire virtual camera support was disabled at compile time")
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn dimensions(&self) -> (u32, u32) {
        let g = self.shared.lock();
        (g.width, g.height)
    }

    pub fn push_frame(&self, bgra: &[u8], yuyv: &[u8], paused: bool) {
        let mut g = self.shared.lock();
        g.paused = paused;
        if paused {
            return;
        }
        let expected_bgra = (g.width * g.height * 4) as usize;
        if bgra.len() >= expected_bgra {
            g.bgra.clear();
            g.bgra.extend_from_slice(&bgra[..expected_bgra]);
        }
        let expected_yuyv = (g.width * g.height * 2) as usize;
        if yuyv.len() >= expected_yuyv {
            g.yuyv.clear();
            g.yuyv.extend_from_slice(&yuyv[..expected_yuyv]);
        }
    }

    fn shutdown(&mut self) {
        let _ = (&self.shared, &self.alive);
        #[cfg(feature = "pipewire")]
        if let Some(tx) = self.quit_tx.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(feature = "pipewire")]
#[derive(Clone, Copy)]
struct NegotiatedVideoState {
    format: pipewire::spa::param::video::VideoFormat,
    width: u32,
    height: u32,
}

#[cfg(feature = "pipewire")]
fn run_pw_vircam_loop(
    width: u32,
    height: u32,
    fps: u32,
    shared: Arc<Mutex<SharedPwFrame>>,
    quit_rx: pipewire::channel::Receiver<()>,
    ready_tx: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    use pipewire as pw;
    use pw::{properties::properties, spa};

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| e.to_string())?;

    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "lecam-virtual-camera",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Source",
            *pw::keys::MEDIA_CLASS => "Video/Source",
            *pw::keys::MEDIA_ROLE => "Camera",
            *pw::keys::NODE_NAME => "lecam_virtual_camera",
            "node.nick" => "LeCam Virtual Camera",
            *pw::keys::NODE_DESCRIPTION => "LeCam Virtual Camera",
            "node.pause-on-idle" => "false",
            "priority.session" => "1000",
        },
    )
    .map_err(|e| e.to_string())?;

    let initial_state = NegotiatedVideoState {
        format: spa::param::video::VideoFormat::BGRx,
        width,
        height,
    };

    let _listener = stream
        .add_local_listener_with_user_data(initial_state)
        .param_changed(|stream, state, id, param| {
            let Some(param) = param else {
                return;
            };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Ok((media_type, media_subtype)) = spa::param::format_utils::parse_format(param)
            else {
                return;
            };
            if media_type != spa::param::format::MediaType::Video
                || media_subtype != spa::param::format::MediaSubtype::Raw
            {
                return;
            }
            let mut info = spa::param::video::VideoInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }

            let neg_w = info.size().width.max(2);
            let neg_h = info.size().height.max(2);
            let fmt = info.format();
            state.format = fmt;
            state.width = neg_w;
            state.height = neg_h;

            let bpp: u32 = if fmt == spa::param::video::VideoFormat::YUY2 {
                2
            } else {
                4
            };
            let stride = (neg_w * bpp) as i32;
            let frame_size = stride * (neg_h as i32);

            let data_types: i32 = (1 << spa::buffer::DataType::MemFd.as_raw())
                | (1 << spa::buffer::DataType::MemPtr.as_raw());

            // Respond with SPA_PARAM_Buffers so OBS PipeWire Camera / Firefox / GStreamer allocate
            // valid video frame buffers of `stride * height` bytes.
            let buffers_obj = spa::pod::Object {
                type_: spa::utils::SpaTypes::ObjectParamBuffers.as_raw(),
                id: spa::param::ParamType::Buffers.as_raw(),
                properties: vec![
                    spa::pod::Property {
                        key: spa::sys::SPA_PARAM_BUFFERS_buffers,
                        flags: spa::pod::PropertyFlags::empty(),
                        value: spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(
                            spa::utils::Choice(
                                spa::utils::ChoiceFlags::empty(),
                                spa::utils::ChoiceEnum::Range {
                                    default: 4,
                                    min: 2,
                                    max: 16,
                                },
                            ),
                        )),
                    },
                    spa::pod::Property {
                        key: spa::sys::SPA_PARAM_BUFFERS_blocks,
                        flags: spa::pod::PropertyFlags::empty(),
                        value: spa::pod::Value::Int(1),
                    },
                    spa::pod::Property {
                        key: spa::sys::SPA_PARAM_BUFFERS_size,
                        flags: spa::pod::PropertyFlags::empty(),
                        value: spa::pod::Value::Int(frame_size),
                    },
                    spa::pod::Property {
                        key: spa::sys::SPA_PARAM_BUFFERS_stride,
                        flags: spa::pod::PropertyFlags::empty(),
                        value: spa::pod::Value::Int(stride),
                    },
                    spa::pod::Property {
                        key: spa::sys::SPA_PARAM_BUFFERS_align,
                        flags: spa::pod::PropertyFlags::empty(),
                        value: spa::pod::Value::Int(16),
                    },
                    spa::pod::Property {
                        key: spa::sys::SPA_PARAM_BUFFERS_dataType,
                        flags: spa::pod::PropertyFlags::empty(),
                        value: spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(
                            spa::utils::Choice(
                                spa::utils::ChoiceFlags::empty(),
                                spa::utils::ChoiceEnum::Flags {
                                    default: data_types,
                                    flags: vec![data_types],
                                },
                            ),
                        )),
                    },
                ],
            };

            if let Ok((cursor, _)) = spa::pod::serialize::PodSerializer::serialize(
                std::io::Cursor::new(Vec::new()),
                &spa::pod::Value::Object(buffers_obj),
            ) {
                let bytes = cursor.into_inner();
                if let Some(pod) = spa::pod::Pod::from_bytes(&bytes) {
                    let mut params = [pod];
                    let _ = stream.update_params(&mut params);
                }
            }
        })
        .process(move |stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let guard = shared.lock();

            let is_yuy2 = state.format == spa::param::video::VideoFormat::YUY2;
            let is_rgba = state.format == spa::param::video::VideoFormat::RGBA
                || state.format == spa::param::video::VideoFormat::RGBx;
            let bpp = if is_yuy2 { 2usize } else { 4usize };
            let stride = (guard.width as usize) * bpp;
            let frame_bytes = stride * (guard.height as usize);

            let written = if let Some(dst) = data.data() {
                let copy_len = dst.len().min(frame_bytes);
                if is_yuy2 {
                    let src = if guard.paused || guard.yuyv.len() < copy_len {
                        &guard.paused_yuyv
                    } else {
                        &guard.yuyv
                    };
                    let n = copy_len.min(src.len());
                    dst[..n].copy_from_slice(&src[..n]);
                    n
                } else {
                    let src = if guard.paused || guard.bgra.len() < copy_len {
                        &guard.paused_bgra
                    } else {
                        &guard.bgra
                    };
                    let n = copy_len.min(src.len());
                    if is_rgba {
                        for (s, d) in src[..n]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .zip(dst[..n].as_chunks_mut::<4>().0)
                        {
                            *d = [s[2], s[1], s[0], 255];
                        }
                    } else {
                        dst[..n].copy_from_slice(&src[..n]);
                    }
                    n
                }
            } else {
                0
            };

            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = stride as i32;
            *chunk.size_mut() = written as u32;
        })
        .register()
        .map_err(|e| e.to_string())?;

    // Emit one SPA_PARAM_EnumFormat pod per raw video format with a plain `Id` for VideoFormat,
    // plain `Rectangle` for VideoSize, and plain `Fraction` for VideoFramerate. OBS Studio's
    // `linux-pipewire` camera-portal parser strictly expects `SPA_POD_Id` (not `Choice::Enum`)
    // on `SPA_FORMAT_VIDEO_format`, matching real `api.v4l2.source` nodes.
    let offered_formats = [
        spa::param::video::VideoFormat::BGRx,
        spa::param::video::VideoFormat::YUY2,
        spa::param::video::VideoFormat::BGRA,
        spa::param::video::VideoFormat::RGBA,
    ];
    let mut serialized_pods: Vec<Vec<u8>> = Vec::with_capacity(offered_formats.len());
    for fmt in offered_formats {
        let obj = spa::pod::object!(
            spa::utils::SpaTypes::ObjectParamFormat,
            spa::param::ParamType::EnumFormat,
            spa::pod::property!(
                spa::param::format::FormatProperties::MediaType,
                Id,
                spa::param::format::MediaType::Video
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::MediaSubtype,
                Id,
                spa::param::format::MediaSubtype::Raw
            ),
            spa::pod::property!(spa::param::format::FormatProperties::VideoFormat, Id, fmt),
            spa::pod::property!(
                spa::param::format::FormatProperties::VideoSize,
                Rectangle,
                spa::utils::Rectangle { width, height }
            ),
            spa::pod::property!(
                spa::param::format::FormatProperties::VideoFramerate,
                Fraction,
                spa::utils::Fraction { num: fps, denom: 1 }
            ),
        );
        let pod_bytes: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &spa::pod::Value::Object(obj),
        )
        .map_err(|e| format!("SPA pod serialize error: {e:?}"))?
        .0
        .into_inner();
        serialized_pods.push(pod_bytes);
    }

    let mut params: Vec<&spa::pod::Pod> = serialized_pods
        .iter()
        .map(|bytes| {
            spa::pod::Pod::from_bytes(bytes).ok_or_else(|| "invalid SPA format pod".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;

    stream
        .connect(
            spa::utils::Direction::Output,
            None,
            pw::stream::StreamFlags::DRIVER | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| e.to_string())?;

    let _ = ready_tx.send(Ok(()));

    let _quit_attached = quit_rx.attach(mainloop.loop_(), {
        let ml = mainloop.clone();
        move |()| ml.quit()
    });
    let stream_timer = stream.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if stream_timer.state() == pw::stream::StreamState::Streaming {
            let _ = stream_timer.trigger_process();
        }
    });
    let period = Duration::from_nanos(1_000_000_000 / u64::from(fps));
    let _ = timer.update_timer(Some(period), Some(period));

    mainloop.run();
    Ok(())
}

impl Drop for PipeWireVirtualCam {
    fn drop(&mut self) {
        self.shutdown();
    }
}
