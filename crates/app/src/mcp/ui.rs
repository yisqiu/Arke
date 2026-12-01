use crate::{api, commands, settings::SettingsStore, workspace::Workspace};
use base64::Engine as _;
use gpui::{
    AnyWindowHandle, App, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, Window, point, px,
};
use serde_json::{Value, json};
use std::{io::Cursor, path::PathBuf, sync::Arc};
type Reply = Result<Value, String>;
fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    a[k].as_str().ok_or_else(|| format!("Expected string: {k}"))
}
fn absolute(a: &Value) -> Result<PathBuf, String> {
    let p = PathBuf::from(text(a, "path")?);
    if !p.is_absolute() {
        return Err("An absolute path is required".into());
    }
    Ok(p)
}
fn target(a: &Value, cx: &App) -> Result<AnyWindowHandle, String> {
    if let Some(n) = a.get("window") {
        return cx
            .windows()
            .into_iter()
            .find(|w| Some(w.window_id().as_u64()) == n.as_u64())
            .ok_or_else(|| "Window has closed or id is invalid".into());
    }
    crate::last_window(cx)
        .map(Into::into)
        .ok_or_else(|| "Open an Arke workspace first".into())
}
pub(super) fn handle(name: &str, a: &Value, cx: &mut App) -> Reply {
    if name == "arke_commands" {
        return Ok(json!(
            commands::COMMANDS
                .iter()
                .map(|c| json!({"id":c.id,"name":c.label(),"changes_files":c.changes_files}))
                .collect::<Vec<_>>()
        ));
    }
    if name == "arke_state" {
        let mut wins = Vec::new();
        for h in cx.windows() {
            let info = h.update(cx, |_, w, _| {
            let size = w.viewport_size();
            json!({
                "id": h.window_id().as_u64(), "hwnd":crate::explorer::Explorer::owner_from(w).map(|v|v.raw() as usize),
                "type": h.root_entity_type_name(), "active":w.is_window_active(),
                "width":f32::from(size.width), "height":f32::from(size.height),
            })
        });
            if let Ok(info) = info {
                wins.push(info);
            }
        }
        return Ok(
            json!({"windows":wins,"workspace_state":api::state_json(&api::snapshot(None),true)}),
        );
    }
    let h = target(a, cx)?;
    if matches!(name, "arke_key" | "arke_text" | "arke_pointer") {
        return h
            .update(cx, |_, w, cx| match name {
                "arke_key" => {
                    let key =
                        Keystroke::parse_with_os(text(a, "key")?, gpui::OperatingSystem::Windows)
                            .map_err(|e| e.to_string())?;
                    let handled = w.dispatch_keystroke(key, cx);
                    Ok(json!({"handled":handled}))
                }
                "arke_text" => {
                    if !w.mcp_insert_text(text(a, "text")?, cx) {
                        return Err("Focus an editable Arke control first".into());
                    }
                    Ok(json!(true))
                }
                _ => pointer(a, w, cx),
            })
            .map_err(|e| e.to_string())?;
    }
    let workspace = h
        .downcast::<Workspace>()
        .ok_or("This tool requires a workspace window")?;
    workspace
        .update(cx, |ws, window, cx| {
            workspace_action(name, a, ws, window, cx)
        })
        .map_err(|e| e.to_string())?
}

fn workspace_action(
    name: &str,
    args: &Value,
    ws: &mut Workspace,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) -> Reply {
    let view = ws.active_view().clone();
    match name {
        "arke_entries" => Ok(entries(view.read(cx), args)),
        "arke_open" => {
            let path = absolute(args)?;
            let select = args["select"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(Arc::<str>::from)
                .collect();
            ws.api_open(
                path,
                args["new_tab"].as_bool().unwrap_or(false),
                select,
                window,
                cx,
            );
            Ok(json!({"navigation_requested": true}))
        }
        "arke_search" => {
            let query = text(args, "query")?.to_owned();
            if args["scope"] == "subfolders" {
                ws.drop_shown_page();
                view.update(cx, |explorer, cx| {
                    explorer.mcp_search_folder(query, window, cx);
                });
                cx.notify();
            } else {
                ws.search_computer(query, window, cx);
            }
            Ok(json!({"started": true}))
        }
        "arke_run" => {
            let command = commands::find(text(args, "command")?)
                .ok_or("Unknown command; use arke_commands")?;
            ws.api_run(command, window, cx);
            Ok(json!({"dispatched": command.id}))
        }
        "arke_favorites" => favorites(args, &Arc::clone(&view.read(cx).places), cx),
        _ => Err("Unknown tool".into()),
    }
}

fn entries(explorer: &crate::explorer::Explorer, args: &Value) -> Value {
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 500) as usize;
    if explorer.search.mode {
        let Some(results) = &explorer.search.results else {
            return json!({"mode":"search", "complete":false, "entries":[]});
        };
        let rows = results
            .hits
            .iter()
            .skip(offset)
            .take(limit)
            .map(|hit| {
                json!({
                    "name": hit.entry.name.as_ref(), "path": results.root.join(hit.rel.as_ref()),
                    "folder": hit.entry.is_dir_like(), "size": hit.entry.size,
                })
            })
            .collect::<Vec<_>>();
        return json!({
            "mode":"search", "complete":!results.searching, "matched":results.matched,
            "total_available":results.hits.len(), "root":results.root, "entries":rows,
        });
    }
    let Some(model) = &explorer.model else {
        return json!({"mode":"directory", "complete":false, "entries":[]});
    };
    let shown = explorer.view().unwrap_or_default();
    let rows = shown
        .iter()
        .skip(offset)
        .take(limit)
        .map(|entry| {
            json!({
                "name": entry.name.as_ref(), "folder": entry.is_dir_like(), "size": entry.size,
            })
        })
        .collect::<Vec<_>>();
    json!({"mode":"directory","path":model.path,"complete":model.complete,"total":shown.len(),"entries":rows})
}

fn favorites(args: &Value, places: &[crate::shell::Place], cx: &mut App) -> Reply {
    let store = SettingsStore::global(cx);
    let action = text(args, "action")?;
    let settings = &store.read(cx).settings;
    let mut folders = settings.tiles(places);
    folders.extend_from_slice(&settings.pinned);
    let mut items = folders
        .iter()
        .map(|path| (path, "folder"))
        .chain(settings.favorite_files.iter().map(|path| (path, "file")));
    if action == "list" {
        let rows = items
            .map(|(path, kind)| {
                json!({
                    "kind":kind, "path":path, "alias":settings.favorite_name(path),
                })
            })
            .collect::<Vec<_>>();
        return Ok(json!(rows));
    }
    let path = absolute(args)?;
    let key = crate::place_names::key(&path);
    let (path, kind) = match items.find(|(p, _)| crate::place_names::key(p) == key) {
        Some((path, kind)) => (path.clone(), kind),
        None if action == "add" => (path, text(args, "kind")?),
        None => return Err("Favorite was not found".into()),
    };
    let alias = if action == "rename" {
        text(args, "alias")?
    } else {
        ""
    };
    store.update(cx, |store, cx| {
        store.update(
            |settings| match (action, kind) {
                ("add", "folder") => {
                    settings.pin(&path, places);
                }
                ("add", "file") => {
                    settings.add_favorite_file(&path);
                }
                ("remove", "folder") => settings.unpin(&path, places),
                ("remove", "file") => settings.remove_favorite_file(&path),
                ("rename", _) => {
                    let default = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    settings.rename_favorite(&path, alias, &default);
                }
                _ => {}
            },
            cx,
        );
    });
    Ok(json!({"action":action,"path":path}))
}

pub(super) fn capture(args: &Value, cx: &mut App) -> Result<image::RgbaImage, String> {
    target(args, cx)?
        .update(cx, |_, window, _| {
            window.render_to_image().map_err(|error| error.to_string())
        })
        .map_err(|error| error.to_string())?
}

// PNG compression runs on the transport worker, once the window has yielded its pixels.
pub(super) fn encode_screen(img: image::RgbaImage) -> Reply {
    let img = image::DynamicImage::ImageRgba8(img);
    let img = if img.width() > 1920 || img.height() > 1440 {
        img.thumbnail(1920, 1440)
    } else {
        img
    };
    let mut bytes = Cursor::new(Vec::new());
    img.write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(Value::String(
        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()),
    ))
}

fn pointer(a: &Value, w: &mut Window, cx: &mut App) -> Reply {
    let ratio = |k: &str| {
        a[k].as_f64()
            .filter(|f| (0.0..=1.0).contains(f))
            .map(|f| f as f32)
            .ok_or_else(|| format!("{k} must be between zero and one"))
    };
    let size = w.viewport_size();
    let pos = point(size.width * ratio("x")?, size.height * ratio("y")?);
    let modifiers = Modifiers {
        control: a["ctrl"] == true,
        alt: a["alt"] == true,
        shift: a["shift"] == true,
        ..Modifiers::none()
    };
    let button = match a["button"].as_str().unwrap_or("left") {
        "left" => MouseButton::Left,
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        _ => return Err("Invalid mouse button".into()),
    };
    let count = a["count"].as_u64().unwrap_or(1).clamp(1, 3) as usize;
    let down = || {
        PlatformInput::MouseDown(MouseDownEvent {
            position: pos,
            button,
            modifiers,
            click_count: count,
            first_mouse: false,
        })
    };
    let up = || {
        PlatformInput::MouseUp(MouseUpEvent {
            position: pos,
            button,
            modifiers,
            click_count: count,
        })
    };
    let movement = PlatformInput::MouseMove(MouseMoveEvent {
        position: pos,
        pressed_button: (a["held"] == true).then_some(button),
        modifiers,
    });
    match text(a, "action")? {
        "click" => {
            w.dispatch_event(movement, cx);
            w.dispatch_event(down(), cx);
            w.dispatch_event(up(), cx);
        }
        "down" => {
            w.dispatch_event(movement, cx);
            w.dispatch_event(down(), cx);
        }
        "up" => {
            w.dispatch_event(up(), cx);
        }
        "move" => {
            w.dispatch_event(movement, cx);
        }
        "scroll" => {
            w.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: pos,
                    delta: ScrollDelta::Pixels(point(
                        px(a["dx"].as_f64().unwrap_or(0.) as f32),
                        px(a["dy"].as_f64().unwrap_or(0.) as f32),
                    )),
                    modifiers,
                    touch_phase: gpui::TouchPhase::Moved,
                    source: gpui::ScrollSource::default(),
                }),
                cx,
            );
        }
        _ => return Err("Invalid pointer action".into()),
    }
    Ok(json!({"dispatched":true}))
}
