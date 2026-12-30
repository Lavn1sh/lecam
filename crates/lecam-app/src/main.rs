#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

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

use std::{ffi::OsString, path::Path, time::Duration};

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
    about = "Native GPU-accelerated webcam studio"
)]
struct Args {
    /// Output machine-readable JSON for headless CLI subcommands
    #[arg(long, global = true)]
    json: bool,

    /// Include the synthetic test-pattern camera alongside V4L2 devices
    #[arg(long, global = true)]
    synthetic: bool,

    /// Automatically exit after N milliseconds (used for automated Wayland/X11 smoke tests)
    #[arg(long, hide = true)]
    smoke_exit_ms: Option<u64>,

    /// Optional headless CLI / IPC remote-control subcommand (runs without opening a GUI window)
    #[command(subcommand)]
    command: Option<lecam_cli::Commands>,
}

fn exit_cli_result(res: anyhow::Result<()>) -> ! {
    match res {
        Ok(()) => std::process::exit(0),
        Err(err) => {
            eprintln!("Error: {err:?}");
            std::process::exit(1);
        }
    }
}

fn main() {
    // Multi-call dispatch: when invoked as `lecam-cli` (via symlink) or `lecam --cli ...`,
    // delegate directly to the headless CLI before initializing GPUI / Wayland / X11.
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    let invoked_as_cli = raw_args
        .first()
        .and_then(|a| Path::new(a).file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|name| name == "lecam-cli" || name.starts_with("lecam-cli."));
    if invoked_as_cli {
        exit_cli_result(lecam_cli::run_cli());
    }
    if raw_args.get(1).and_then(|a| a.to_str()) == Some("--cli") {
        let mut forwarded = Vec::with_capacity(raw_args.len().saturating_sub(1));
        forwarded.push(OsString::from("lecam-cli"));
        forwarded.extend(raw_args.into_iter().skip(2));
        exit_cli_result(lecam_cli::run_cli_from(forwarded));
    }

    let args = Args::parse();
    if let Some(cmd) = args.command {
        exit_cli_result(lecam_cli::run_command(cmd, args.synthetic, args.json));
    }

    let log_path = diagnostics::init_logging_and_panic_hook();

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
