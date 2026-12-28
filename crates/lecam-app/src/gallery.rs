use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
    time::SystemTime,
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
        &["png", "jpg", "jpeg", "webp"],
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

/// Opens a captured file in the system's default viewer or video player (`xdg-open`).
pub fn open_path_externally(path: &Path) -> anyhow::Result<()> {
    let mut cmd = ProcessCommand::new("xdg-open");
    cmd.arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn()?;
    Ok(())
}

/// Highlights the file in the desktop file manager via `org.freedesktop.FileManager1.ShowItems`,
/// falling back cleanly to opening its parent folder with `xdg-open`.
pub fn reveal_in_file_manager(path: &Path) -> anyhow::Result<()> {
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
                let p_del = item.path.clone();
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
                            match fs::remove_file(&p_del) {
                                Ok(()) => {
                                    this.recent_captures.retain(|c| c.path != p_del);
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

        // Main preview area: full GPU image lightbox for Photos, clean Play/Folder card for Videos
        let stage_body: AnyElement = match &active_item {
            Some(item) if item.kind == MediaKind::Photo => {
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
                            .child(Icon::new(IconName::Film).large()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(rgb(0xf6f3ec))
                            .child(item.file_name.clone()),
                    )
                    .child(div().text_xs().text_color(rgb(0xa8a29e)).child(format!(
                        "{} video · {} — opens in your system media player",
                        item.extension_upper(),
                        item.size_label()
                    )))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("gal-vid-play")
                                    .primary()
                                    .icon(IconName::Play)
                                    .label("Play video")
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

        // Bottom thumbnail filmstrip (photos show GPU thumbnails, videos show crisp film cards)
        let filmstrip_items: Vec<AnyElement> = self
            .recent_captures
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let is_sel = idx == selected_idx;
                let border_col = if is_sel { primary } else { border };
                let inner: AnyElement = match item.kind {
                    MediaKind::Photo => img(item.path.clone())
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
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
