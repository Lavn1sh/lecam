//! Snapshots, GStreamer recording, and virtual camera outputs for LeCam.

pub mod dsp;
pub mod recorder;
#[cfg(target_os = "macos")]
pub mod recorder_macos;
#[cfg(target_os = "windows")]
pub mod recorder_windows;
pub mod snapshot;
pub mod vcam_loopback;
pub mod vcam_macos;
pub mod vcam_pipewire;
pub mod vcam_windows;

pub use dsp::{AudioNoiseGate, SharedNoiseFilterParams, rnnoise_available};
pub use recorder::{
    GstRecorder, MicLevelMonitor, MicNoiseFilter, ProbedAudioEncoder, ProbedEncoder,
    VideoRecordFrame, enumerate_audio_sources, list_available_encoders, probe_audio_encoder,
    probe_video_encoder, probe_video_encoders,
};
pub use snapshot::save_snapshot_bgra;
pub use vcam_loopback::{
    LoopbackDeviceInfo, LoopbackModuleCheck, V4l2LoopbackSink, build_paused_bgra_frame,
    build_paused_yuyv_frame, check_v4l2loopback_module, discover_v4l2loopback_devices,
    generate_paused_bgra_frame, generate_paused_yuyv_frame, load_v4l2loopback_via_pkexec,
    v4l2loopback_modprobe_command, v4l2loopback_persistent_config_snippet,
};
pub use vcam_macos::MacOsVirtualCam;
pub use vcam_pipewire::{PipeWireNegotiatedFormat, PipeWireVirtualCam};
pub use vcam_windows::{WindowsVirtualCam, is_windows_vcam_registered, register_windows_vcam_dll};

#[cfg(test)]
mod tests {
    use lecam_core::SnapshotFormat;
    #[cfg(all(target_os = "linux", feature = "gstreamer"))]
    use lecam_core::{ContainerFormat, VideoCodecPref};

    use super::*;

    #[test]
    fn snapshot_writer_saves_png_jpeg_and_webp() {
        let dir = std::env::temp_dir().join(format!("lecam-snap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let bgra = vec![200u8; 32 * 24 * 4];
        for fmt in [
            SnapshotFormat::Png,
            SnapshotFormat::Jpeg,
            SnapshotFormat::Webp,
            SnapshotFormat::Avif,
        ] {
            let saved = save_snapshot_bgra(&bgra, 32, 24, fmt, &dir, false).expect("save snapshot");
            assert!(saved.exists(), "expected {} to exist", saved.display());
            assert_eq!(
                saved.extension().and_then(|s| s.to_str()),
                Some(fmt.extension())
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paused_placeholders_and_module_status_are_valid() {
        let yuyv = generate_paused_yuyv_frame(320, 240);
        assert_eq!(yuyv.len(), 320 * 240 * 2);
        let bgra = generate_paused_bgra_frame(320, 240);
        assert_eq!(bgra.len(), 320 * 240 * 4);

        #[cfg(target_os = "linux")]
        {
            let chk = check_v4l2loopback_module();
            assert!(!chk.kernel_release.is_empty());
            assert!(!chk.install_hint_cmd.is_empty());
        }

        let cmd = v4l2loopback_modprobe_command(10, "LeCam Virtual Camera");
        assert!(cmd.contains("exclusive_caps=1"));
        assert!(cmd.contains("video_nr=10"));

        let conf = v4l2loopback_persistent_config_snippet(10, "LeCam Virtual Camera");
        assert!(conf.contains("options v4l2loopback"));
    }

    #[cfg(all(target_os = "linux", feature = "gstreamer"))]
    #[test]
    fn gstreamer_video_and_audio_encoder_probing_finds_host_encoders() {
        let vid_all = probe_video_encoders(ContainerFormat::Mkv, VideoCodecPref::Auto, 4000)
            .expect("should find at least one GStreamer video encoder on host");
        assert!(!vid_all.is_empty());
        let vid = probe_video_encoder(ContainerFormat::Mkv, VideoCodecPref::Auto, 4000)
            .expect("single encoder wrapper should return first candidate");
        assert_eq!(vid.factory_name, vid_all[0].factory_name);

        let (v_list, a_list) = list_available_encoders();
        assert!(!v_list.is_empty());
        assert!(!a_list.is_empty());

        let aud = probe_audio_encoder(ContainerFormat::Mkv)
            .expect("should find at least one GStreamer MKV audio encoder on host");
        assert!(!aud.factory_name.is_empty());

        let test_graph = "audiotestsrc num-buffers=2 ! audioconvert ! audio/x-raw,format=F32LE,rate=48000,channels=2 ! identity name=noisegate ! audioconvert ! fakesink";
        gstreamer::parse::launch(test_graph)
            .expect("identity noisegate pipeline should parse cleanly in GStreamer");
    }
}
