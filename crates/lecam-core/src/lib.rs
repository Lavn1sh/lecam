//! Core domain types for LeCam.

pub mod ai;
pub mod control;
pub mod device;
pub mod effect;
pub mod format;
pub mod frame;
pub mod output;

pub use ai::*;
pub use control::*;
pub use device::*;
pub use effect::*;
pub use format::*;
pub use frame::*;
pub use output::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fourcc_round_trip_and_aliases() {
        assert_eq!(
            PixelFormat::from_fourcc(PixelFormat::Mjpeg.to_fourcc()),
            PixelFormat::Mjpeg
        );
        assert_eq!(
            PixelFormat::from_fourcc(fourcc(b'Y', b'U', b'Y', b'2')),
            PixelFormat::Yuyv
        );
        assert_eq!(
            PixelFormat::from_fourcc(fourcc(b'I', b'4', b'2', b'0')),
            PixelFormat::Yu12
        );
        assert_eq!(
            PixelFormat::Yuyv.expected_frame_bytes(640, 480),
            Some(614_400)
        );
        assert_eq!(
            PixelFormat::Nv12.expected_frame_bytes(1280, 720),
            Some(1_382_400)
        );
    }

    #[test]
    fn device_id_derivation_prefers_usb_serial_then_path() {
        let id = derive_device_id(
            Some("0bda"),
            Some("58c2"),
            Some("200901010001"),
            Some("pci-0000:05:00.4-usb-0:1:1.0"),
            "usb-0000:05:00.4-1",
            "/dev/video0",
        );
        assert_eq!(id.as_str(), "usb-0bda:58c2-200901010001");
        assert_eq!(id.sanitized_filename(), "usb-0bda_58c2-200901010001");

        let no_serial = derive_device_id(
            Some("0bda"),
            Some("58c2"),
            None,
            Some("pci-0000:05:00.4-usb-0:1"),
            "usb-0000:05:00.4-1",
            "/dev/video0",
        );
        assert_eq!(no_serial.as_str(), "usb-0bda:58c2-pci-0000:05:00.4-usb-0:1");
    }

    #[test]
    fn control_preset_sorting_orders_auto_modes_before_manual_values() {
        let entries = vec![
            ("exposure_time_absolute".to_owned(), 250_i64),
            ("white_balance_temperature".to_owned(), 4500),
            ("auto_exposure".to_owned(), 1),
            ("white_balance_automatic".to_owned(), 0),
            ("brightness".to_owned(), 128),
        ];
        let sorted = sort_preset_controls(&entries);
        assert_eq!(sorted[0].0, "auto_exposure");
        assert_eq!(sorted[1].0, "white_balance_automatic");
    }

    #[test]
    fn frame_pool_recycles_buffers_without_exceeding_cap() {
        let pool = FramePool::new(2);
        let b1 = pool.acquire(4096);
        let b2 = pool.acquire(4096);
        let b3 = pool.acquire(4096);
        drop(b1);
        drop(b2);
        drop(b3);
        assert_eq!(pool.available_count(), 2);
        let reused = pool.acquire(2048);
        assert_eq!(reused.len(), 2048);
        assert_eq!(pool.available_count(), 1);
    }

    #[test]
    fn preferred_format_picks_720p30_mjpeg() {
        let caps = vec![
            FormatCaps {
                fourcc: PixelFormat::Yuyv,
                description: "YUYV 4:2:2".to_owned(),
                sizes: vec![SizeCaps {
                    width: 640,
                    height: 480,
                    intervals: vec![Fraction::from_fps(30)],
                    stepwise: false,
                }],
            },
            FormatCaps {
                fourcc: PixelFormat::Mjpeg,
                description: "Motion-JPEG".to_owned(),
                sizes: vec![
                    SizeCaps {
                        width: 640,
                        height: 480,
                        intervals: vec![Fraction::from_fps(30)],
                        stepwise: false,
                    },
                    SizeCaps {
                        width: 1280,
                        height: 720,
                        intervals: vec![Fraction::from_fps(30)],
                        stepwise: false,
                    },
                ],
            },
        ];
        let chosen = choose_preferred_format(&caps).expect("should choose a format");
        assert_eq!(chosen.fourcc, PixelFormat::Mjpeg);
        assert_eq!((chosen.width, chosen.height), (1280, 720));
        assert_eq!(chosen.interval.fps_rounded(), 30);
    }
}
