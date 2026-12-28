//! Snapshots, GStreamer recording, and virtual camera outputs for LeCam.

pub mod recorder;
pub mod snapshot;
pub mod vcam_loopback;
pub mod vcam_pipewire;

pub use recorder::{
    GstRecorder, MicLevelMonitor, MicNoiseFilter, ProbedAudioEncoder, ProbedEncoder,
    VideoRecordFrame, build_noise_filter_fragment, enumerate_audio_sources, probe_audio_encoder,
    probe_video_encoder,
};
pub use snapshot::save_snapshot_bgra;
pub use vcam_loopback::{
    LoopbackDeviceInfo, LoopbackModuleCheck, V4l2LoopbackSink, check_v4l2loopback_module,
    discover_v4l2loopback_devices, generate_paused_bgra_frame, generate_paused_yuyv_frame,
    load_v4l2loopback_via_pkexec, v4l2loopback_modprobe_command,
    v4l2loopback_persistent_config_snippet,
};
pub use vcam_pipewire::PipeWireVirtualCam;

#[cfg(test)]
mod tests {
    use lecam_core::{ContainerFormat, SnapshotFormat, VideoCodecPref};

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

        let chk = check_v4l2loopback_module();
        assert!(!chk.kernel_release.is_empty());
        assert!(!chk.install_hint_cmd.is_empty());

        let cmd = v4l2loopback_modprobe_command(10, "LeCam Virtual Camera");
        assert!(cmd.contains("exclusive_caps=1"));
        assert!(cmd.contains("video_nr=10"));

        let conf = v4l2loopback_persistent_config_snippet(10, "LeCam Virtual Camera");
        assert!(conf.contains("options v4l2loopback"));
    }

    #[cfg(feature = "gstreamer")]
    #[test]
    fn gstreamer_video_and_audio_encoder_probing_finds_host_encoders() {
        let vid = probe_video_encoder(ContainerFormat::Mkv, VideoCodecPref::Auto, 4000)
            .expect("should find at least one GStreamer video encoder on host");
        assert!(!vid.factory_name.is_empty());

        let aud = probe_audio_encoder(ContainerFormat::Mkv)
            .expect("should find at least one GStreamer MKV audio encoder on host");
        assert!(!aud.factory_name.is_empty());

        assert!(build_noise_filter_fragment(MicNoiseFilter::default()).is_empty());
        let denoise_frag = build_noise_filter_fragment(MicNoiseFilter {
            enabled: true,
            threshold_db: -38,
            highpass_hz: 85,
            ratio: 6,
        });
        assert!(denoise_frag.contains("audiodynamic"));
        assert!(denoise_frag.contains("audiocheblimit"));
        let test_graph = format!(
            "audiotestsrc num-buffers=2 ! audio/x-raw,rate=48000,channels=2{denoise_frag} ! fakesink"
        );
        gstreamer::parse::launch(&test_graph)
            .expect("noise filter pipeline fragment should parse cleanly in GStreamer");
    }
}
