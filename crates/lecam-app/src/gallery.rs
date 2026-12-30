use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::app::LeCamApp;

const THUMB_WIDTH: u32 = 160;
const THUMB_HEIGHT: u32 = 116;

/// Bounded in-memory + disk-backed cache of downscaled `160×116` JPEG thumbnails so the gallery
/// filmstrip uses `< 3 MB` of VRAM across dozens of high-res snapshots and opens with zero UI lag.
pub struct ThumbnailCache {
    cache_dir: PathBuf,
    entries: HashMap<PathBuf, Arc<Image>>,
    in_flight: HashSet<PathBuf>,
}

impl ThumbnailCache {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            entries: HashMap::new(),
            in_flight: HashSet::new(),
        }
    }

    pub fn get(&self, path: &Path) -> Option<&Arc<Image>> {
        self.entries.get(path)
    }

    pub fn prune_to(&mut self, keep: &HashSet<PathBuf>) {
        self.entries.retain(|k, _| keep.contains(k));
        self.in_flight.retain(|k| keep.contains(k));
    }

    pub fn remove_item(&mut self, item: &CapturedMedia) {
        self.entries.remove(&item.path);
        self.in_flight.remove(&item.path);
        let cache_file = thumbnail_cache_path(&self.cache_dir, item);
        let _ = fs::remove_file(cache_file);
    }
}

fn thumbnail_cache_path(cache_dir: &Path, item: &CapturedMedia) -> PathBuf {
    let mtime_secs = item
        .modified
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in item.path.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for byte in item.size_bytes.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for byte in mtime_secs.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    cache_dir.join(format!("{hash:016x}.jpg"))
}

/// Loads a cached `160×116` JPEG thumbnail from disk or generates and caches it off the UI thread.
pub(crate) fn generate_or_load_thumbnail(
    cache_dir: &Path,
    item: &CapturedMedia,
) -> Option<Vec<u8>> {
    let cache_file = thumbnail_cache_path(cache_dir, item);
    if let Ok(bytes) = fs::read(&cache_file)
        && !bytes.is_empty()
    {
        return Some(bytes);
    }

    let decoded = image::ImageReader::open(&item.path)
        .ok()?
        .with_guessed_format()
        .ok()
        .map(|mut r| {
            r.no_limits();
            r
        })?
        .decode()
        .ok()?;
    let resized = decoded.resize_to_fill(
        THUMB_WIDTH,
        THUMB_HEIGHT,
        image::imageops::FilterType::Triangle,
    );
    let rgb = resized.to_rgb8();
    let mut out = Vec::with_capacity(8192);
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82);
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;

    if fs::create_dir_all(cache_dir).is_ok() {
        let tmp = cache_file.with_extension("jpg.tmp");
        if fs::write(&tmp, &out).is_ok() {
            let _ = fs::rename(&tmp, &cache_file);
        }
    }

    Some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Photo,
    Video,
}

#[derive(Clone, Debug)]
pub struct CapturedMedia {
    pub path: PathBuf,
    pub kind: MediaKind,
    pub file_name: String,
    pub size_bytes: u64,
    pub modified: SystemTime,
}

impl CapturedMedia {
    pub fn from_path(path: PathBuf, kind: MediaKind) -> Option<Self> {
        let meta = fs::metadata(&path).ok()?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("capture")
            .to_owned();
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        Some(Self {
            path,
            kind,
            file_name,
            size_bytes: meta.len(),
            modified,
        })
    }

    pub fn extension_upper(&self) -> String {
        self.path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_uppercase()
    }

    pub fn size_label(&self) -> String {
        const KB: f64 = 1024.0;
        const MB: f64 = 1024.0 * 1024.0;
        let b = self.size_bytes as f64;
        if b >= MB {
            format!("{:.1} MB", b / MB)
        } else if b >= KB {
            format!("{:.0} KB", b / KB)
        } else {
            format!("{} B", self.size_bytes)
        }
    }
}

/// Scans `pictures_dir` and `videos_dir` for recent LeCam snapshots and recordings, newest first.
pub fn scan_recent_captures(
    pictures_dir: &Path,
    videos_dir: &Path,
    limit: usize,
) -> Vec<CapturedMedia> {
    let mut items = Vec::new();
    collect_dir(
        pictures_dir,
        &["png", "jpg", "jpeg", "webp", "avif"],
        MediaKind::Photo,
        &mut items,
    );
    collect_dir(
        videos_dir,
        &["mkv", "mp4", "webm"],
        MediaKind::Video,
        &mut items,
    );
    items.sort_by_key(|a| std::cmp::Reverse(a.modified));
    items.truncate(limit);
    items
}

fn collect_dir(dir: &Path, exts: &[&str], kind: MediaKind, out: &mut Vec<CapturedMedia>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        if ext.as_deref().is_some_and(|e| exts.contains(&e))
            && let Some(item) = CapturedMedia::from_path(path, kind)
        {
            out.push(item);
        }
    }
}

/// Opens a captured file in the system's default viewer or video player.
pub fn open_path_externally(path: &Path) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = ProcessCommand::new("open");
        c.arg(path);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = ProcessCommand::new("cmd");
        c.args(["/C", "start", ""]).arg(path);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = {
        let mut c = ProcessCommand::new("xdg-open");
        c.arg(path);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn()?;
    Ok(())
}

/// Highlights the file in the native desktop file manager (FileManager1 on Linux, Finder on macOS,
/// Explorer `/select,` on Windows), falling back cleanly to opening its parent folder.
pub fn reveal_in_file_manager(path: &Path) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        if ProcessCommand::new("open")
            .arg("-R")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }

    #[cfg(target_os = "windows")]
    {
        let select_arg = format!("/select,{}", path.display());
        if ProcessCommand::new("explorer.exe")
            .arg(select_arg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    if let Ok(canon) = fs::canonicalize(path)
        && let Some(utf8) = canon.to_str()
    {
        let uri = format!("file://{utf8}");
        let arg = format!("[\"{}\"]", uri.replace('"', "\\\""));
        let dbus_ok = ProcessCommand::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
                &arg,
                "",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok();
        if dbus_ok {
            return Ok(());
        }
    }

    let folder = path.parent().unwrap_or(path);
    open_path_externally(folder)
}

impl LeCamApp {
    /// Schedules background generation of downscaled `160×116` filmstrip thumbnails for any
    /// snapshots not yet cached, keeping gallery memory bounded and UI frame times smooth.
    pub(crate) fn ensure_thumbnails_queued(&mut self, cx: &mut Context<Self>) {
        let keep: HashSet<PathBuf> = self
            .recent_captures
            .iter()
            .filter(|c| c.kind == MediaKind::Photo)
            .map(|c| c.path.clone())
            .collect();
        self.thumb_cache.prune_to(&keep);

        let pending: Vec<CapturedMedia> = self
            .recent_captures
            .iter()
            .filter(|c| {
                c.kind == MediaKind::Photo
                    && !self.thumb_cache.entries.contains_key(&c.path)
                    && !self.thumb_cache.in_flight.contains(&c.path)
            })
            .cloned()
            .collect();

        if pending.is_empty() {
            return;
        }
        for item in &pending {
            self.thumb_cache.in_flight.insert(item.path.clone());
        }

        let cache_dir = self.thumb_cache.cache_dir.clone();
        cx.spawn(async move |this, cx| {
            // Process in small batches so thumbnails appear progressively without blocking UI.
            for batch in pending.chunks(4) {
                let batch_vec = batch.to_vec();
                let dir = cache_dir.clone();
                let decoded_batch: Vec<(PathBuf, Option<Vec<u8>>)> = smol::unblock(move || {
                    batch_vec
                        .into_iter()
                        .map(|item| {
                            let bytes = generate_or_load_thumbnail(&dir, &item);
                            (item.path, bytes)
                        })
                        .collect()
                })
                .await;

                let ok = this
                    .update(cx, |app, cx| {
                        let mut changed = false;
                        for (path, maybe_bytes) in decoded_batch {
                            app.thumb_cache.in_flight.remove(&path);
                            if let Some(bytes) = maybe_bytes {
                                let img = Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes));
                                app.thumb_cache.entries.insert(path, img);
                                changed = true;
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();
    }

    /// Renders the hybrid in-app Gallery & Photo Lightbox overlay directly over the camera stage:
    /// - **Photos**: Full GPU-rendered image preview with Previous/Next navigation for burst review
    /// - **Videos**: Instant Play-in-system-player & Reveal-in-folder handoff (zero playback bloat)
    pub(crate) fn render_gallery_overlay(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let shell = cx.theme().sidebar;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;

        let total = self.recent_captures.len();
        let selected_idx = self.gallery_index.min(total.saturating_sub(1));
        let active_item = self.recent_captures.get(selected_idx).cloned();

        let header_left: AnyElement = if let Some(item) = &active_item {
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(
                    Icon::new(match item.kind {
                        MediaKind::Photo => IconName::Image,
                        MediaKind::Video => IconName::Film,
                    })
                    .small(),
                )
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .child(item.file_name.clone()),
                )
                .child(div().text_xs().text_color(muted).child(format!(
                    "{} · {} ({}/{})",
                    item.extension_upper(),
                    item.size_label(),
                    selected_idx + 1,
                    total
                )))
                .into_any_element()
        } else {
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(Icon::new(IconName::Images).small())
                .child(div().text_xs().font_semibold().child("Captures"))
                .into_any_element()
        };

        let active_for_actions = active_item.clone();
        let header_right = div()
            .h_flex()
            .items_center()
            .gap_1()
            .when_some(active_for_actions, |d, item| {
                let p_folder = item.path.clone();
                let p_open = item.path.clone();
                let del_item = item.clone();
                let is_video = item.kind == MediaKind::Video;
                d.child(
                    Button::new("gal-open-ext")
                        .xsmall()
                        .outline()
                        .icon(if is_video {
                            IconName::Play
                        } else {
                            IconName::ExternalLink
                        })
                        .label(if is_video { "Play" } else { "Open" })
                        .tooltip(if is_video {
                            "Play in default video player"
                        } else {
                            "Open in system image viewer"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Err(err) = open_path_externally(&p_open) {
                                this.show_toast(format!("Failed opening file: {err}"), true, cx);
                            }
                        })),
                )
                .child(
                    Button::new("gal-reveal")
                        .xsmall()
                        .outline()
                        .icon(IconName::FolderOpen)
                        .label("Folder")
                        .tooltip("Show in file manager")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Err(err) = reveal_in_file_manager(&p_folder) {
                                this.show_toast(format!("Failed opening folder: {err}"), true, cx);
                            }
                        })),
                )
                .child(
                    Button::new("gal-delete")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Trash)
                        .tooltip("Delete file from disk")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            match fs::remove_file(&del_item.path) {
                                Ok(()) => {
                                    this.thumb_cache.remove_item(&del_item);
                                    this.recent_captures.retain(|c| c.path != del_item.path);
                                    if this.gallery_index >= this.recent_captures.len()
                                        && !this.recent_captures.is_empty()
                                    {
                                        this.gallery_index = this.recent_captures.len() - 1;
                                    }
                                    this.show_toast("Deleted capture".to_owned(), false, cx);
                                }
                                Err(err) => {
                                    this.show_toast(
                                        format!("Failed deleting file: {err}"),
                                        true,
                                        cx,
                                    );
                                }
                            }
                        })),
                )
            })
            .child(
                Button::new("gal-close")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Close)
                    .tooltip("Close gallery (Esc)")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.gallery_open = false;
                        cx.notify();
                    })),
            );

        // Main preview area: full GPU image lightbox for Photos (PNG/JPEG/WebP), clean system-viewer
        // card for Videos and AVIF photos (encoded via pure-Rust ravif without dav1d decoder)
        let stage_body: AnyElement = match &active_item {
            Some(item) if item.kind == MediaKind::Photo && item.extension_upper() != "AVIF" => {
                let can_prev = selected_idx > 0;
                let can_next = selected_idx + 1 < total;
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .bg(rgb(0x09090b))
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .child(
                        img(item.path.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain)
                            .rounded_lg(),
                    )
                    .when(total > 1, |el| {
                        el.child(
                            div()
                                .absolute()
                                .left_3()
                                .top_0()
                                .bottom_0()
                                .h_flex()
                                .items_center()
                                .child(
                                    Button::new("gal-prev")
                                        .outline()
                                        .disabled(!can_prev)
                                        .icon(IconName::ChevronLeft)
                                        .tooltip("Previous (Left arrow)")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.gallery_step(-1, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .right_3()
                                .top_0()
                                .bottom_0()
                                .h_flex()
                                .items_center()
                                .child(
                                    Button::new("gal-next")
                                        .outline()
                                        .disabled(!can_next)
                                        .icon(IconName::ChevronRight)
                                        .tooltip("Next (Right arrow)")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.gallery_step(1, cx);
                                        })),
                                ),
                        )
                    })
                    .into_any_element()
            }
            Some(item) => {
                let p_play = item.path.clone();
                let p_folder = item.path.clone();
                let can_prev = selected_idx > 0;
                let can_next = selected_idx + 1 < total;
                let is_video = item.kind == MediaKind::Video;
                div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .bg(rgb(0x09090b))
                    .v_flex()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_6()
                    .child(
                        div()
                            .size(px(64.0))
                            .rounded_2xl()
                            .bg(primary.opacity(0.16))
                            .border_1()
                            .border_color(primary.opacity(0.45))
                            .h_flex()
                            .items_center()
                            .justify_center()
                            .text_color(primary)
                            .child(
                                Icon::new(if is_video {
                                    IconName::Film
                                } else {
                                    IconName::Image
                                })
                                .large(),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(rgb(0xf6f3ec))
                            .child(item.file_name.clone()),
                    )
                    .child(div().text_xs().text_color(rgb(0xa8a29e)).child(format!(
                        "{} {} · {} — opens in your system {}",
                        item.extension_upper(),
                        if is_video { "video" } else { "image" },
                        item.size_label(),
                        if is_video {
                            "media player"
                        } else {
                            "image viewer"
                        }
                    )))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("gal-vid-play")
                                    .primary()
                                    .icon(if is_video {
                                        IconName::Play
                                    } else {
                                        IconName::ExternalLink
                                    })
                                    .label(if is_video { "Play video" } else { "Open image" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = open_path_externally(&p_play) {
                                            this.show_toast(
                                                format!("Failed opening video: {err}"),
                                                true,
                                                cx,
                                            );
                                        }
                                    })),
                            )
                            .child(
                                Button::new("gal-vid-folder")
                                    .outline()
                                    .icon(IconName::FolderOpen)
                                    .label("Show in folder")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = reveal_in_file_manager(&p_folder) {
                                            this.show_toast(
                                                format!("Failed opening folder: {err}"),
                                                true,
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    )
                    .when(total > 1, |el| {
                        el.child(
                            div()
                                .absolute()
                                .left_3()
                                .top_0()
                                .bottom_0()
                                .h_flex()
                                .items_center()
                                .child(
                                    Button::new("gal-vid-prev")
                                        .outline()
                                        .disabled(!can_prev)
                                        .icon(IconName::ChevronLeft)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.gallery_step(-1, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .absolute()
                                .right_3()
                                .top_0()
                                .bottom_0()
                                .h_flex()
                                .items_center()
                                .child(
                                    Button::new("gal-vid-next")
                                        .outline()
                                        .disabled(!can_next)
                                        .icon(IconName::ChevronRight)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.gallery_step(1, cx);
                                        })),
                                ),
                        )
                    })
                    .into_any_element()
            }
            None => div()
                .flex_1()
                .w_full()
                .v_flex()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(muted)
                .child(Icon::new(IconName::Images).large())
                .child(div().text_sm().font_medium().child("No captures yet"))
                .child(
                    div()
                        .text_xs()
                        .child("Take a snapshot (Space) or record a video (R) to see it here."),
                )
                .into_any_element(),
        };

        // Bottom thumbnail filmstrip (photos show downscaled 160×116 cached thumbnails, videos
        // show crisp film cards — preventing VRAM spikes across large snapshot libraries)
        let filmstrip_items: Vec<AnyElement> = self
            .recent_captures
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let is_sel = idx == selected_idx;
                let border_col = if is_sel { primary } else { border };
                let inner: AnyElement = match item.kind {
                    MediaKind::Photo => {
                        if let Some(thumb) = self.thumb_cache.get(&item.path) {
                            img(ImageSource::Image(Arc::clone(thumb)))
                                .size_full()
                                .object_fit(ObjectFit::Cover)
                                .into_any_element()
                        } else {
                            div()
                                .size_full()
                                .h_flex()
                                .items_center()
                                .justify_center()
                                .bg(bg)
                                .text_color(muted)
                                .child(Icon::new(IconName::Image).xsmall())
                                .into_any_element()
                        }
                    }
                    MediaKind::Video => div()
                        .size_full()
                        .v_flex()
                        .items_center()
                        .justify_center()
                        .gap_0p5()
                        .bg(bg)
                        .text_color(if is_sel { primary } else { muted })
                        .child(Icon::new(IconName::Film).xsmall())
                        .child(div().text_xs().child(item.extension_upper()))
                        .into_any_element(),
                };
                div()
                    .id(("gal-thumb", idx))
                    .w(px(64.0))
                    .h(px(46.0))
                    .flex_shrink_0()
                    .rounded_md()
                    .overflow_hidden()
                    .border_2()
                    .border_color(border_col)
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.gallery_index = idx;
                            cx.notify();
                        }),
                    )
                    .child(inner)
                    .into_any_element()
            })
            .collect();

        div()
            .absolute()
            .inset_0()
            .v_flex()
            .bg(bg)
            .text_color(fg)
            // Gallery top bar
            .child(
                div()
                    .h(px(42.0))
                    .px_3()
                    .bg(shell)
                    .border_b_1()
                    .border_color(border)
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(header_left)
                    .child(header_right),
            )
            // Center stage
            .child(stage_body)
            // Filmstrip
            .when(!filmstrip_items.is_empty(), |el| {
                el.child(
                    div()
                        .id("gal-filmstrip")
                        .h(px(66.0))
                        .px_3()
                        .py_2()
                        .bg(shell)
                        .border_t_1()
                        .border_color(border)
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .overflow_x_scrollbar()
                        .children(filmstrip_items),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        CapturedMedia, MediaKind, THUMB_HEIGHT, THUMB_WIDTH, generate_or_load_thumbnail,
        thumbnail_cache_path,
    };

    #[test]
    fn generates_and_reuses_downscaled_jpeg_thumbnail() {
        let dir = std::env::temp_dir().join(format!("lecam-thumb-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache_dir = dir.join("thumbs");
        fs::create_dir_all(&dir).unwrap();

        let photo_path = dir.join("sample.png");
        let img = image::RgbImage::from_fn(640, 480, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        img.save(&photo_path).unwrap();

        let item = CapturedMedia::from_path(photo_path, MediaKind::Photo).expect("captured media");
        let bytes1 = generate_or_load_thumbnail(&cache_dir, &item).expect("generated thumbnail");
        let decoded = image::load_from_memory(&bytes1).expect("valid jpeg thumbnail");
        assert_eq!(
            (decoded.width(), decoded.height()),
            (THUMB_WIDTH, THUMB_HEIGHT)
        );

        let cached_file = thumbnail_cache_path(&cache_dir, &item);
        assert!(cached_file.exists(), "thumbnail should be cached on disk");

        let bytes2 = generate_or_load_thumbnail(&cache_dir, &item).expect("loaded cached thumb");
        assert_eq!(bytes1, bytes2);

        let _ = fs::remove_dir_all(&dir);
    }
}
