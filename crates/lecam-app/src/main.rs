extern crate gpui_kit as gpui;

mod app;
mod gallery;
mod inspector;
mod preview_sink;
mod theme;

use std::time::Duration;

use clap::Parser;
use gpui_kit::*;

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
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,lecam=info")),
        )
        .init();

    let args = Args::parse();
    let include_synthetic = args.synthetic;
    let smoke_exit_ms = args.smoke_exit_ms;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);

            cx.bind_keys([
                KeyBinding::new("space", TakeSnapshotAction, Some("LeCamRoot")),
                KeyBinding::new("r", ToggleRecordAction, Some("LeCamRoot")),
                KeyBinding::new("v", ToggleVcamAction, Some("LeCamRoot")),
                KeyBinding::new("m", ToggleMirrorAction, Some("LeCamRoot")),
                KeyBinding::new("b", ToggleSplitCompareAction, Some("LeCamRoot")),
                KeyBinding::new("f", ToggleCompactAction, Some("LeCamRoot")),
                KeyBinding::new("h", ToggleHudAction, Some("LeCamRoot")),
                KeyBinding::new("g", ToggleGalleryAction, Some("LeCamRoot")),
                KeyBinding::new("escape", CloseOverlayAction, Some("LeCamRoot")),
                KeyBinding::new("left", GalleryPrevAction, Some("LeCamRoot")),
                KeyBinding::new("right", GalleryNextAction, Some("LeCamRoot")),
                KeyBinding::new("ctrl-q", QuitAction, None),
            ]);

            let window_opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1340.0), px(820.0)),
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

            gpui_kit::open_window(window_opts, cx, move |window, cx| {
                cx.new(|cx| {
                    let view = LeCamApp::new(include_synthetic, window, cx)
                        .expect("failed initializing LeCamApp");
                    window.focus(&view.focus_handle, cx);
                    view
                })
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
