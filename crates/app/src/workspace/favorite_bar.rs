//! Window-wide favorites: the sidebar's folders plus file shortcuts. A bar item always
//! refers to its original path. Dropping adds shortcuts and never transfers the originals.

use std::path::PathBuf;
use std::sync::Arc;

use arke_core::filetype::{FileKind, kind_for_extension};
use gpui::Focusable as _;
use gpui::{
    AnyElement, ClickEvent, Context, Entity, ExternalPaths, MouseButton, MouseDownEvent,
    PathPromptOptions, Subscription, Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::sidebar::{SidebarAction, display_name, tooltip_text};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{DraggedFiles, kind_icon};
use crate::settings::SettingsStore;
use crate::theme;

use crate::text_input::{InputEvent, TextInput};

#[derive(Default)]
pub(super) struct BarState {
    editor: Option<(Entity<TextInput>, Subscription)>,
}

struct BarFavoriteDrag(PathBuf);

struct BarDragPreview;
impl gpui::Render for BarDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        kind_icon(FileKind::Folder, theme::icon())
    }
}

fn set_group(settings: &mut crate::settings::Settings, path: &std::path::Path, group: &[String]) {
    let key = crate::place_names::key(path);
    if group.is_empty() {
        settings.favorite_group_paths.remove(&key);
    } else if settings.favorite_groups.iter().any(|known| known == group) {
        settings.favorite_group_paths.insert(key, group.to_vec());
    }
}

impl Workspace {
    pub(super) fn choose_bar_favorites(
        &self,
        folders: bool,
        group: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            directories: folders,
            files: !folders,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await {
                let _ = this.update(cx, |this, cx| {
                    this.add_bar_favorites(
                        paths.into_iter().map(|p| (p, folders)).collect(),
                        &group,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    fn add_bar_favorites(
        &self,
        items: Vec<(PathBuf, bool)>,
        group: &[String],
        cx: &mut Context<Self>,
    ) {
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
                        if !group.is_empty() {
                            set_group(st, &path, group);
                        }
                    }
                },
                cx,
            )
        });
    }

    fn drop_bar_favorites(&self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.drop_into_bar_group(paths, Vec::new(), cx);
    }

    fn drop_into_bar_group(&self, paths: Vec<PathBuf>, group: Vec<String>, cx: &mut Context<Self>) {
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
            let _ = this.update(cx, |this, cx| this.add_bar_favorites(items, &group, cx));
        })
        .detach();
    }

    fn bar_entries(&self, cx: &mut Context<Self>) -> Vec<(PathBuf, String, bool)> {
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
        entries
    }

    pub(super) fn open_bar_group(
        &mut self,
        group: Vec<String>,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let entries = self.bar_entries(cx);
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let mut menu = Vec::new();
        if group.len() > 1 {
            menu.push((
                t!("favorite_bar.up").into_owned().into(),
                SidebarAction::BrowseFavoriteGroup(group[..group.len() - 1].to_vec(), position),
            ));
        }
        for path in &settings.favorite_groups {
            if path.len() == group.len() + 1 && path.starts_with(&group) {
                if let Some(name) = path.last() {
                    menu.push((
                        name.clone().into(),
                        SidebarAction::BrowseFavoriteGroup(path.clone(), position),
                    ));
                }
            }
        }
        for (path, label, folder) in entries {
            if settings
                .favorite_group_paths
                .get(&crate::place_names::key(&path))
                == Some(&group)
            {
                let action = if folder {
                    SidebarAction::OpenBarFolder(path)
                } else {
                    SidebarAction::OpenFile(path)
                };
                menu.push((label.into(), action));
            }
        }
        menu.extend([
            (
                t!("favorite_bar.add_files").into_owned().into(),
                SidebarAction::PickFavoritesIntoGroup(false, group.clone()),
            ),
            (
                t!("favorite_bar.add_folders").into_owned().into(),
                SidebarAction::PickFavoritesIntoGroup(true, group.clone()),
            ),
            (
                t!("favorite_bar.new_group").into_owned().into(),
                SidebarAction::NewNestedFavoriteGroup(group),
            ),
        ]);
        self.open_sidebar_menu(position, menu, cx);
    }

    pub(super) fn render_favorite_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut entries = self.bar_entries(cx);
        let settings = &SettingsStore::global(cx).read(cx).settings;
        entries.retain(|(path, _, _)| {
            !settings
                .favorite_group_paths
                .contains_key(&crate::place_names::key(path))
        });
        let groups = settings
            .favorite_groups
            .iter()
            .filter(|p| p.len() == 1)
            .cloned()
            .collect::<Vec<_>>();
        let groups = groups
            .into_iter()
            .filter_map(|path| {
                let label = path.last()?.clone();
                Some(self.bar_group(path, label, cx))
            })
            .collect::<Vec<_>>();
        div()
            .id("favorite-bar")
            .debug_selector(|| "favorite-bar".to_owned())
            .w_full()
            .flex_none()
            .min_h(theme::s_32())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(
                        event.position,
                        vec![
                            (
                                t!("favorite_bar.new_group").into_owned().into(),
                                SidebarAction::NewBarFavoriteGroup,
                            ),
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
                }),
            )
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
                    .children(groups)
                    .children(self.favorite_bar.editor.as_ref().map(|(input, _)| {
                        div()
                            .w(theme::scaled_px(160.))
                            .child(crate::place_names::rename_box(input.clone()))
                    }))
                    .children(entries.into_iter().enumerate().map(
                        |(ix, (path, label, folder))| self.bar_item(ix, path, label, folder, cx),
                    )),
            )
            .into_any_element()
    }

    pub(super) fn begin_bar_group(
        &mut self,
        parent: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| TextInput::new(t!("favorite_bar.new_group").into_owned(), cx));
        let focus = input.read(cx).focus_handle(cx);
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Confirm => {
                        let name = input.read(cx).text().trim().to_owned();
                        if !name.is_empty() {
                            let mut group = parent.clone();
                            group.push(name);
                            SettingsStore::global(cx).update(cx, |store, cx| {
                                store.update(
                                    |settings| {
                                        if !settings.favorite_groups.contains(&group) {
                                            settings.favorite_groups.push(group);
                                        }
                                    },
                                    cx,
                                )
                            });
                        }
                    }
                    InputEvent::Changed => return,
                    InputEvent::Cancel => {}
                }
                this.favorite_bar.editor = None;
                this.focus_active(window, cx);
                cx.notify();
            },
        );
        self.favorite_bar.editor = Some((input, subscription));
        window.focus(&focus, cx);
        cx.notify();
    }

    fn bar_group(&self, path: Vec<String>, label: String, cx: &mut Context<Self>) -> AnyElement {
        let drop_path = path.clone();
        let explorer_group = path.clone();
        let external_group = path.clone();
        div()
            .id(gpui::SharedString::from(format!(
                "favorite-bar-group-{path:?}"
            )))
            .a11y_button(label.clone())
            .h(theme::s_24())
            .px(theme::s_8())
            .gap(theme::s_4())
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme::r_4())
            .cursor_pointer()
            .bg(theme::wash())
            .hover(|style| style.bg(theme::signal_wash()))
            .drag_over::<BarFavoriteDrag>(|style, _, _, _| style.bg(theme::signal_wash()))
            .child(
                svg()
                    .path(Icon::Folder.path())
                    .size(theme::icon())
                    .text_color(theme::text_muted()),
            )
            .child(div().max_w(theme::scaled_px(180.)).truncate().child(label))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.open_bar_group(path.clone(), event.position(), cx);
            }))
            .drag_over::<DraggedFiles>(|style, _, _, _| style.bg(theme::signal_wash()))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(theme::signal_wash()))
            .on_drop(cx.listener(move |this, item: &DraggedFiles, _, cx| {
                this.drop_into_bar_group(item.paths(cx), explorer_group.clone(), cx);
                cx.stop_propagation();
            }))
            .on_drop(cx.listener(move |this, item: &ExternalPaths, _, cx| {
                if !crate::platform::sys::is_virtual_drop(item.paths()) {
                    this.drop_into_bar_group(item.paths().to_vec(), external_group.clone(), cx);
                }
                cx.stop_propagation();
            }))
            .on_drop(cx.listener(move |_, entry: &BarFavoriteDrag, _, cx| {
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|settings| set_group(settings, &entry.0, &drop_path), cx);
                });
                cx.stop_propagation();
            }))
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
            .on_drag(BarFavoriteDrag(path.clone()), |_, _, _, cx| {
                cx.new(|_| BarDragPreview)
            })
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
                    cx.stop_propagation();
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
