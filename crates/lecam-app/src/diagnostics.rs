//! Rolling file logging, crash-safe panic hook, and copyable diagnostic report builder.

use std::{
    backtrace::Backtrace,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use lecam_config::ConfigStore;
use lecam_core::{DeviceInfo, FrameFormat, VcamState};
use lecam_output::{check_v4l2loopback_module, list_available_encoders, rnnoise_available};
use tracing_subscriber::fmt::writer::MakeWriterExt;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

struct SharedLogFile(Arc<Mutex<File>>);

struct LockedLogWriter(Arc<Mutex<File>>);

impl Write for LockedLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut f) = self.0.lock() {
            f.write(buf)
        } else {
            Ok(buf.len())
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut f) = self.0.lock() {
            f.flush()
        } else {
            Ok(())
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedLogFile {
    type Writer = LockedLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LockedLogWriter(Arc::clone(&self.0))
    }
}

fn rotate_if_oversized(path: &Path, max_bytes: u64) {
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= max_bytes
    {
        let backup = path.with_extension("log.1");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(path, &backup);
    }
}

/// Initializes stderr + rolling file logging (`~/.local/state/lecam/lecam.log`) and registers
/// a panic hook that appends panic location + backtrace into the log file before exiting.
pub fn init_logging_and_panic_hook() -> PathBuf {
    let log_path = ConfigStore::state_log_path();
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    rotate_if_oversized(&log_path, MAX_LOG_BYTES);

    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,lecam=info"));

    match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(file) => {
            let shared = Arc::new(Mutex::new(file));
            let file_writer = SharedLogFile(Arc::clone(&shared));
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .with_ansi(false)
                .with_writer(io::stderr.and(file_writer))
                .try_init();

            let panic_file = Arc::clone(&shared);
            let default_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                let bt = Backtrace::force_capture();
                if let Ok(mut f) = panic_file.lock() {
                    let _ = writeln!(f, "\n===== LECAM PANIC =====\n{info}\nBacktrace:\n{bt}\n");
                    let _ = f.flush();
                }
                default_hook(info);
            }));
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(env_filter)
                .try_init();
        }
    }

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        log_file = %log_path.display(),
        "LeCam starting"
    );

    log_path
}

pub fn read_log_tail(path: &Path, max_lines: usize) -> String {
    let Ok(raw) = fs::read_to_string(path) else {
        return "(no log entries yet)".to_owned();
    };
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// Builds a copy-ready Markdown diagnostic bundle for bug reports and support.
pub fn build_diagnostic_report(
    log_path: &Path,
    preview_mode: &str,
    active_device: Option<&DeviceInfo>,
    active_format: Option<FrameFormat>,
    vcam_state: &VcamState,
) -> String {
    let (vid_encs, aud_encs) = list_available_encoders();
    let loopback = check_v4l2loopback_module();

    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".to_owned());
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".to_owned());
    let wayland = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "unset".to_owned());
    let x11 = std::env::var("DISPLAY").unwrap_or_else(|_| "unset".to_owned());

    let cam_line = match active_device {
        Some(dev) => format!(
            "{} ({}, transport {}, driver {} {})",
            dev.name, dev.path, dev.backend, dev.driver, dev.driver_version
        ),
        None => "None".to_owned(),
    };
    let fmt_line = match active_format {
        Some(f) => format!(
            "{}x{} {} @ {}",
            f.width,
            f.height,
            f.fourcc,
            f.interval.fps_label()
        ),
        None => "None".to_owned(),
    };
    let rnnoise_line = if rnnoise_available() {
        "Built-in pure-Rust nnnoiseless (RNNoise)"
    } else {
        "Disabled at compile time"
    };

    let vid_list = if vid_encs.is_empty() {
        "(none detected)".to_owned()
    } else {
        vid_encs.join(", ")
    };
    let aud_list = if aud_encs.is_empty() {
        "(none detected)".to_owned()
    } else {
        aud_encs.join(", ")
    };
    let tail = read_log_tail(log_path, 60);

    format!(
        "## LeCam Diagnostic Report\n\
         - **Version:** v{}\n\
         - **OS / Arch:** {} / {}\n\
         - **Kernel:** {}\n\
         - **Session:** {} (desktop: {}, WAYLAND_DISPLAY={}, DISPLAY={})\n\
         - **Preview backend:** {}\n\
         - **Active camera:** {}\n\
         - **Active format:** {}\n\
         - **Audio denoiser:** {}\n\
         - **Video encoders:** {}\n\
         - **Audio encoders:** {}\n\
         - **Virtual camera:** PipeWire={}, V4L2={}, Native={}, loopback_module_installed={}, nodes={}\n\
         - **Log file:** {}\n\n\
         ### Recent Log Tail\n\
         ```text\n\
         {}\n\
         ```\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        loopback.kernel_release,
        session_type,
        desktop,
        wayland,
        x11,
        preview_mode,
        cam_line,
        fmt_line,
        rnnoise_line,
        vid_list,
        aud_list,
        vcam_state.pipewire_active,
        vcam_state.loopback_active.as_deref().unwrap_or("off"),
        vcam_state.native_vcam_active,
        loopback.installed,
        vcam_state.available_loopbacks.len(),
        log_path.display(),
        tail,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_oversized_log_and_reads_tail() {
        let dir = std::env::temp_dir().join(format!("lecam-diag-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let log = dir.join("lecam.log");
        fs::write(&log, "line1\nline2\nline3\nline4\n").unwrap();
        assert_eq!(read_log_tail(&log, 2), "line3\nline4");

        rotate_if_oversized(&log, 4);
        assert!(!log.exists());
        assert!(dir.join("lecam.log.1").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
