//! Window-wide favorites: the sidebar's folders plus file shortcuts. A bar item always
//! refers to its original path. Dropping adds shortcuts and never transfers the originals.

use std::path::PathBuf;
use std::sync::Arc;

use arke_core::filetype::{FileKind, kind_for_extension};
use gpui::{
    AnyElement, ClickEvent, Context, ExternalPaths, MouseButton, MouseDownEvent, PathPromptOptions,
    Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::sidebar::{SidebarAction, display_name, tooltip_text};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{DraggedFiles, kind_icon};
use crate::settings::SettingsStore;
use crate::theme;

impl Workspace {
    pub(super) fn choose_bar_favorites(&self, folders: bool, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            directories: folders,
            files: !folders,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await {
                let _ = this.update(cx, |this, cx| {
                    this.add_bar_favorites(paths.into_iter().map(|p| (p, folders)).collect(), cx);
                });
            }
        })
        .detach();
    }

    fn add_bar_favorites(&self, items: Vec<(PathBuf, bool)>, cx: &mut Context<Self>) {
        if items.is_empty() {
            return;
        }
        let places = Arc::clone(&self.active_view().read(cx).places);
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    for (path, folder) in items {
                        if folder {
                            st.pin(&path, &places);
                        } else {
                            st.add_favorite_file(&path);
                        }
                    }
                },
                cx,
            )
        });
    }

    fn drop_bar_favorites(&self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let fs = Arc::clone(&self.services.fs);
        // Drive and network metadata can block. Resolve the kind once on drop, never in render.
        let checked = cx.background_executor().spawn(async move {
            paths
                .into_iter()
                .filter_map(|p| {
                    let is_dir = if p.parent().is_none() {
                        true
                    } else {
                        fs.stat(&p).ok()?.is_dir_like()
                    };
                    Some((p, is_dir))
                })
                .collect()
        });
        cx.spawn(async move |this, cx| {
            let items = checked.await;
            let _ = this.update(cx, |this, cx| this.add_bar_favorites(items, cx));
        })
        .detach();
    }

    pub(super) fn render_favorite_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut entries: Vec<_> = self
            .favorites(cx)
            .into_iter()
            .map(|(p, label, _)| (p, label, true))
            .collect();
        let settings = &SettingsStore::global(cx).read(cx).settings;
        for (paths, folder) in [(&settings.pinned, true), (&settings.favorite_files, false)] {
            entries.extend(paths.iter().map(|p| {
                (
                    p.clone(),
                    settings
                        .favorite_name(p)
                        .map_or_else(|| display_name(p), str::to_owned),
                    folder,
                )
            }));
        }
        let add = div()
            .id("add-bar-favorite")
            .debug_selector(|| "favorite-bar-add".to_owned())
            .a11y_button(t!("favorite_bar.add"))
            .flex()
            .items_center()
            .gap(theme::s_4())
            .flex_none()
            .h(theme::s_24())
            .px(theme::s_8())
            .rounded(theme::r_4())
            .cursor_pointer()
            .text_color(theme::signal())
            .hover(|s| s.bg(theme::signal_wash()))
            .child(
                svg()
                    .path(Icon::Plus.path())
                    .size(theme::icon())
                    .text_color(theme::signal()),
            )
            .child(t!("favorite_bar.add").into_owned())
            .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                this.open_sidebar_menu(
                    e.position(),
                    vec![
                        (
                            t!("favorite_bar.add_files").into_owned().into(),
                            SidebarAction::PickBarFavorites(false),
                        ),
                        (
                            t!("favorite_bar.add_folders").into_owned().into(),
                            SidebarAction::PickBarFavorites(true),
                        ),
                    ],
                    cx,
                );
            }));
        div()
            .id("favorite-bar")
            .debug_selector(|| "favorite-bar".to_owned())
            .w_full()
            .flex_none()
            .max_h(window.viewport_size().height * 0.3)
            .overflow_y_scroll()
            .border_t_1()
            .border_color(theme::line())
            .bg(theme::surface())
            .text_size(theme::fs_12())
            .drag_over::<DraggedFiles>(|s, _, _, _| s.bg(theme::signal_wash()))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(theme::signal_wash()))
            .on_drop(cx.listener(|this, d: &DraggedFiles, _, cx| {
                this.drop_bar_favorites(d.paths(cx), cx);
                cx.stop_propagation();
            }))
            .on_drop(cx.listener(|this, d: &ExternalPaths, _, cx| {
                if !crate::platform::sys::is_virtual_drop(d.paths()) {
                    this.drop_bar_favorites(d.paths().to_vec(), cx);
                }
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme::s_4())
                    .px(theme::s_8())
                    .py(theme::s_4())
                    .child(add)
                    .children(entries.into_iter().enumerate().map(
                        |(ix, (path, label, folder))| self.bar_item(ix, path, label, folder, cx),
                    )),
            )
            .into_any_element()
    }

    fn bar_item(
        &self,
        ix: usize,
        path: PathBuf,
        label: String,
        folder: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(input) = self.favorite_rename_at(&path, true) {
            return div()
                .w(theme::scaled_px(160.))
                .child(crate::place_names::rename_box(input))
                .into_any_element();
        }
        let kind = if folder {
            FileKind::Folder
        } else {
            path.extension()
                .and_then(|s| s.to_str())
                .map_or(FileKind::Other, |ext| {
                    kind_for_extension(&ext.to_ascii_lowercase())
                })
        };
        let open = path.clone();
        let selector = path.clone();
        div()
            .id(("bar-favorite", ix))
            .debug_selector(move || format!("favorite-bar-item {}", selector.display()))
            .a11y_button(label.clone())
            .flex()
            .items_center()
            .flex_none()
            .gap(theme::s_4())
            .max_w(theme::scaled_px(200.))
            .px(theme::s_8())
            .h(theme::s_24())
            .rounded(theme::r_4())
            .cursor_pointer()
            .bg(theme::wash())
            .hover(|s| s.bg(theme::signal_wash()))
            .child(kind_icon(kind, theme::icon()))
            .child(div().truncate().min_w_0().child(label))
            .tooltip(tooltip_text(path.display().to_string()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if folder {
                    this.navigate_active(open.clone(), window, cx);
                } else {
                    this.run_sidebar_action(SidebarAction::OpenFile(open.clone()), window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(
                        e.position,
                        vec![
                            (
                                t!("menu.rename").into_owned().into(),
                                SidebarAction::RenameBarFavorite(path.clone()),
                            ),
                            (
                                t!("sidebar.remove_favorite").into_owned().into(),
                                SidebarAction::RemoveBarFavorite(path.clone(), folder),
                            ),
                        ],
                        cx,
                    );
                }),
            )
            .into_any_element()
    }
}
