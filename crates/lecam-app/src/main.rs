extern crate gpui_kit as gpui;

mod app;
mod diagnostics;
mod gallery;
mod help_copy;
mod inspector;
mod keybinds;
mod phone_modal;
mod preview_sink;
mod search_modal;
mod settings_modal;
mod theme;

use std::time::Duration;

use clap::Parser;
use gpui_kit::*;
use lecam_config::ConfigStore;

use crate::{
    app::LeCamApp,
    keybinds::{apply_lecam_keybindings, snapshot_base_keybindings},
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

    let saved_settings = ConfigStore::open()
        .and_then(|store| store.load_settings())
        .unwrap_or_default();

    let saved_size = match (saved_settings.window_width, saved_settings.window_height) {
        (Some(w), Some(h)) if w.is_finite() && h.is_finite() => {
            (w.clamp(760.0, 3840.0), h.clamp(480.0, 2160.0))
        }
        _ => (1340.0, 820.0),
    };
    let initial_keybindings = saved_settings.resolved_keybindings();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            snapshot_base_keybindings(cx);
            apply_lecam_keybindings(&initial_keybindings, cx);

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
