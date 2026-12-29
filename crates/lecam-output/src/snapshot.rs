use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use anyhow::{Context, Result, bail};
use image::{ImageFormat, RgbaImage};
use lecam_core::SnapshotFormat;

static SNAPSHOT_SEQ: AtomicU32 = AtomicU32::new(1);

pub fn save_snapshot_bgra(
    bgra: &[u8],
    width: u32,
    height: u32,
    format: SnapshotFormat,
    output_dir: &Path,
    copy_to_clipboard: bool,
) -> Result<PathBuf> {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if bgra.len() < expected || width == 0 || height == 0 {
        bail!("invalid BGRA buffer dimensions for snapshot ({width}x{height})");
    }

    let mut rgba = Vec::with_capacity(expected);
    for px in bgra[..expected].as_chunks::<4>().0 {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }

    if copy_to_clipboard {
        copy_rgba_to_clipboard(&rgba, width, height);
    }

    fs::create_dir_all(output_dir).with_context(|| {
        format!(
            "failed creating snapshot directory {}",
            output_dir.display()
        )
    })?;

    let stamp = local_timestamp_slug();
    let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let filename = format!("lecam_{stamp}_{seq:03}.{}", format.extension());
    let path = output_dir.join(filename);

    let img = RgbaImage::from_raw(width, height, rgba)
        .context("failed constructing RgbaImage from frame")?;
    let img_fmt = match format {
        SnapshotFormat::Png => ImageFormat::Png,
        SnapshotFormat::Jpeg => ImageFormat::Jpeg,
        SnapshotFormat::Webp => ImageFormat::WebP,
        SnapshotFormat::Avif => ImageFormat::Avif,
    };

    if format == SnapshotFormat::Jpeg {
        let dynamic = image::DynamicImage::ImageRgba8(img).into_rgb8();
        dynamic
            .save_with_format(&path, img_fmt)
            .with_context(|| format!("failed saving JPEG snapshot {}", path.display()))?;
    } else {
        img.save_with_format(&path, img_fmt)
            .with_context(|| format!("failed saving snapshot {}", path.display()))?;
    }

    Ok(path)
}

#[cfg(feature = "clipboard")]
fn copy_rgba_to_clipboard(rgba: &[u8], width: u32, height: u32) {
    use std::borrow::Cow;
    match arboard::Clipboard::new() {
        Ok(mut cb) => {
            let img = arboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: Cow::Borrowed(rgba),
            };
            if let Err(err) = cb.set_image(img) {
                tracing::warn!("Failed copying snapshot to clipboard: {err}");
            }
        }
        Err(err) => tracing::warn!("Clipboard unavailable: {err}"),
    }
}

#[cfg(not(feature = "clipboard"))]
fn copy_rgba_to_clipboard(_rgba: &[u8], _width: u32, _height: u32) {}

pub(crate) fn local_timestamp_slug() -> String {
    let mut now: libc::time_t = 0;
    unsafe {
        libc::time(&mut now);
    }
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&now, &mut tm);
    }
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}
