extern crate gpui_kit as gpui;

mod app;
mod diagnostics;
mod gallery;
mod inspector;
mod phone_modal;
mod preview_sink;
mod theme;

use std::time::Duration;

use clap::Parser;
use gpui_kit::*;
use lecam_config::ConfigStore;

use crate::app::{
    CloseOverlayAction, GalleryNextAction, GalleryPrevAction, LeCamApp, QuitAction,
    TakeSnapshotAction, ToggleCompactAction, ToggleGalleryAction, ToggleHudAction,
    ToggleMirrorAction, ToggleRecordAction, ToggleSplitCompareAction, ToggleVcamAction,
};

#[derive(Parser)]
#[command(
    name = "lecam",
    version,
    about = "Native GPU-accelerated Linux webcam studio"
)]
struct Args {
    /// Include the synthetic test-pattern camera alongside V4L2 devices
    #[arg(long)]
    synthetic: bool,

    /// Automatically exit after N milliseconds (used for automated Wayland/X11 smoke tests)
    #[arg(long, hide = true)]
    smoke_exit_ms: Option<u64>,
}

fn main() {
    let log_path = diagnostics::init_logging_and_panic_hook();

    let args = Args::parse();
    let include_synthetic = args.synthetic;
    let smoke_exit_ms = args.smoke_exit_ms;

    let saved_size = ConfigStore::open()
        .and_then(|store| store.load_settings())
        .ok()
        .and_then(|s| match (s.window_width, s.window_height) {
            (Some(w), Some(h)) if w.is_finite() && h.is_finite() => {
                Some((w.clamp(760.0, 3840.0), h.clamp(480.0, 2160.0)))
            }
            _ => None,
        })
        .unwrap_or((1340.0, 820.0));

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);

            cx.bind_keys([
                KeyBinding::new(
                    "space",
                    TakeSnapshotAction,
                    Some("LeCamRoot && !LeCamTextInput"),
                ),
                KeyBinding::new(
                    "r",
                    ToggleRecordAction,
                    Some("LeCamRoot && !LeCamTextInput"),
                ),
                KeyBinding::new("v", ToggleVcamAction, Some("LeCamRoot && !LeCamTextInput")),
                KeyBinding::new(
                    "m",
                    ToggleMirrorAction,
                    Some("LeCamRoot && !LeCamTextInput"),
                ),
                KeyBinding::new(
                    "b",
                    ToggleSplitCompareAction,
                    Some("LeCamRoot && !LeCamTextInput"),
                ),
                KeyBinding::new(
                    "f",
                    ToggleCompactAction,
                    Some("LeCamRoot && !LeCamTextInput"),
                ),
                KeyBinding::new("h", ToggleHudAction, Some("LeCamRoot && !LeCamTextInput")),
                KeyBinding::new(
                    "g",
                    ToggleGalleryAction,
                    Some("LeCamRoot && !LeCamTextInput"),
                ),
                KeyBinding::new("escape", CloseOverlayAction, Some("LeCamRoot")),
                KeyBinding::new(
                    "left",
                    GalleryPrevAction,
                    Some("LeCamRoot && !LeCamTextInput"),
                ),
                KeyBinding::new(
                    "right",
                    GalleryNextAction,
                    Some("LeCamRoot && !LeCamTextInput"),
                ),
                KeyBinding::new("ctrl-q", QuitAction, None),
            ]);

            let window_opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(saved_size.0), px(saved_size.1)),
                    cx,
                ))),
                app_id: Some("org.lecam.LeCam".to_owned()),
                titlebar: Some(TitlebarOptions {
                    title: Some("LeCam — Linux Webcam Studio".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(760.0), px(480.0))),
                ..Default::default()
            };

            let log_path_win = log_path.clone();
            gpui_kit::open_window(window_opts, cx, move |window, cx| {
                let entity = cx.new(|cx| {
                    let view = LeCamApp::new(include_synthetic, log_path_win, window, cx)
                        .expect("failed initializing LeCamApp");
                    window.focus(&view.focus_handle, cx);
                    view
                });
                let weak = entity.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    weak.update(cx, |app, cx| app.handle_window_close_request(window, cx))
                        .unwrap_or(true)
                });
                entity
            })
            .detach_and_log_err(cx);

            if let Some(ms) = smoke_exit_ms {
                cx.spawn(async move |cx| {
                    smol::Timer::after(Duration::from_millis(ms)).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });
}
