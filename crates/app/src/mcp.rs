//! MCP stdio for local AI clients. Each tool runs in an explicitly enabled Arke process.
mod accessible;
mod transport;
mod ui;
use crate::settings::SettingsStore;
use gpui::{App, Entity};
use serde_json::{Value, json};
use std::io::{BufRead, Write};

pub(crate) fn follow(store: &Entity<SettingsStore>, cx: &mut App) {
    let mut server = None;
    let enabled = |store: &SettingsStore| store.loaded && store.settings.mcp_enabled;
    let mut sync = move |on: bool, cx: &mut App| {
        if on {
            if server.is_none() {
                match transport::start(cx) {
                    Ok(s) => server = Some(s),
                    Err(e) => log::error!("MCP: {e}"),
                }
            }
        } else {
            server.take();
        }
    };
    sync(enabled(store.read(cx)), cx);
    cx.observe(store, move |store, cx| sync(enabled(store.read(cx)), cx))
        .detach();
}

fn tools() -> Vec<Value> {
    let str_param = || json!({"type":"string"});
    let num = || json!({"type":"number","minimum":0,"maximum":1});
    let uint = || json!({"type":"integer","minimum":0});
    let mut list = Vec::new();
    let mut tool = |name: &str, desc: &str, mut fields: Value, required: &[&str]| {
        fields["instance"] = json!({"type":"integer","description":"Arke PID returned by arke_instances; optional when one instance is enabled"});
        list.push(json!({"name":name,"description":desc,"inputSchema":{"type":"object","properties":fields,"required":required,"additionalProperties":false}}));
    };
    tool(
        "arke_instances",
        "Discover local Arke processes with MCP enabled.",
        json!({}),
        &[],
    );
    tool(
        "arke_state",
        "Read windows, tabs, pane paths and selection. Use windows[].id to target a workspace, settings, menu or other GPUI window.",
        json!({}),
        &[],
    );
    tool(
        "arke_entries",
        "Page through the current pane's directory entries or search results.",
        json!({"window":uint(),"offset":uint(),"limit":{"type":"integer","minimum":1,"maximum":500}}),
        &[],
    );
    tool(
        "arke_open",
        "Navigate the active pane to an absolute folder path; optionally open in a new tab and select names in it.",
        json!({"window":uint(),"path":str_param(),"new_tab":{"type":"boolean"},"select":{"type":"array","items":str_param()}}),
        &["path"],
    );
    tool(
        "arke_search",
        "Start a search in the active workspace. Choose computer or subfolders; read matches via arke_entries.",
        json!({"window":uint(),"query":str_param(),"scope":{"enum":["computer","subfolders"]}}),
        &["query"],
    );
    tool(
        "arke_favorites",
        "List, add, rename or remove folder and file favorites in the shared favorites bar. Rename changes only the displayed alias.",
        json!({"window":uint(),"action":{"enum":["list","add","rename","remove"]},"path":str_param(),"kind":{"enum":["folder","file"]},"alias":str_param()}),
        &["action"],
    );
    tool(
        "arke_commands",
        "List Arke's complete command catalogue, with stable ids, localized names and file-modification flags.",
        json!({}),
        &[],
    );
    tool(
        "arke_run",
        "Dispatch a command to the selected workspace using its normal UI behavior. Results report dispatch; check state/dialogs afterwards.",
        json!({"window":uint(),"command":str_param()}),
        &["command"],
    );
    tool(
        "arke_screen",
        "Return the current rendered client area as a PNG image. Supply a window id from arke_state for menus or secondary windows.",
        json!({"window":uint()}),
        &[],
    );
    tool(
        "arke_pointer",
        "Click, hover, scroll, or drag within an Arke window. Coordinates are fractions of its client area. For dragging use down, move with held=true, then up.",
        json!({"window":uint(),"action":{"enum":["click","move","down","up","scroll"]},"x":num(),"y":num(),"button":{"enum":["left","right","middle"]},"count":{"enum":[1,2,3]},"held":{"type":"boolean"},"dx":{"type":"number"},"dy":{"type":"number"},"ctrl":{"type":"boolean"},"shift":{"type":"boolean"},"alt":{"type":"boolean"}}),
        &["action", "x", "y"],
    );
    tool(
        "arke_key",
        "Send a shortcut to the focused control in an Arke window, e.g. ctrl-l, enter, escape or down.",
        json!({"window":uint(),"key":str_param()}),
        &["key"],
    );
    tool(
        "arke_text",
        "Insert Unicode text through the focused Arke input control, replacing its selection.",
        json!({"window":uint(),"text":str_param()}),
        &["text"],
    );
    tool(
        "arke_controls",
        "Use Windows accessibility within Arke, including native Open/Save dialogs. Start with windows, then inspect hwnd and node (child indices). Pass its node and identity from inspect for actions. Children are paged by offset.",
        json!({"action":{"enum":["windows","inspect","invoke","set_value","toggle","select","expand","collapse","scroll_into_view","focus"]},"hwnd":uint(),"node":{"type":"array","items":uint()},"identity":{"type":"array","items":str_param()},"offset":{"type":"integer","minimum":0,"maximum":4095},"value":str_param()}),
        &["action"],
    );
    list
}
const LATEST: &str = "2025-11-25";
fn validate(schema: &Value, value: &Value) -> bool {
    if let Some(choices) = schema["enum"].as_array() {
        return choices.contains(value);
    }
    match schema["type"].as_str() {
        Some("object") => value.as_object().is_some_and(|map| {
            let props = &schema["properties"];
            schema["required"].as_array().is_none_or(|keys| {
                keys.iter()
                    .all(|k| map.contains_key(k.as_str().unwrap_or("")))
            }) && map
                .iter()
                .all(|(k, v)| props.get(k).is_some_and(|s| validate(s, v)))
        }),
        Some("array") => value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| validate(&schema["items"], v))),
        Some("string") => value.is_string(),
        Some("boolean") => value.is_boolean(),
        Some(t @ ("integer" | "number")) => value.as_f64().is_some_and(|v| {
            (t == "number" || value.is_u64())
                && schema["minimum"].as_f64().is_none_or(|min| v >= min)
                && schema["maximum"].as_f64().is_none_or(|max| v <= max)
        }),
        _ => false,
    }
}
fn rpc(req: &Value, phase: &mut u8) -> Option<Value> {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let err = |code: i32, message: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}});
    if req["jsonrpc"] != "2.0" || !req["method"].is_string() {
        return Some(err(-32600, "Invalid request"));
    }
    let m = req["method"].as_str()?;
    if req.get("id").is_none() {
        if m == "notifications/initialized" && *phase == 1 {
            *phase = 2;
        }
        return None;
    }
    let p = &req["params"];
    let result = match m {
        "initialize" if *phase == 0 => {
            let Some(client) = p["protocolVersion"].as_str() else {
                return Some(err(-32602, "Missing protocolVersion"));
            };
            *phase = 1;
            let version = match client {
                "2024-11-05" | "2025-03-26" | "2025-06-18" => client,
                _ => LATEST,
            };
            json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"arke","version":env!("CARGO_PKG_VERSION")},"instructions":"Enable MCP in Arke Settings. Start with arke_state. Target menu windows by the id in windows. After UI commands inspect the resulting state or screen."})
        }
        "ping" => json!({}),
        _ if *phase != 2 => return Some(err(-32600, "Initialize the session first")),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => {
            let Some(name) = p["name"].as_str() else {
                return Some(err(-32602, "Missing tool name"));
            };
            let catalogue = tools();
            let Some(tool) = catalogue.iter().find(|t| t["name"] == name) else {
                return Some(err(-32602, "Unknown tool"));
            };
            let args = p.get("arguments").cloned().unwrap_or_else(|| json!({}));
            if !validate(&tool["inputSchema"], &args) {
                return Some(err(-32602, "Arguments do not match the tool input schema"));
            }
            match transport::call(name, &args) {
                Ok(v) if name == "arke_screen" => {
                    json!({"content":[{"type":"image","mimeType":"image/png","data":v}]})
                }
                Ok(v) => json!({"content":[{"type":"text","text":v.to_string()}]}),
                Err(e) => json!({"isError":true,"content":[{"type":"text","text":e}]}),
            }
        }
        _ => return Some(err(-32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
pub(crate) fn stdio() -> std::process::ExitCode {
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut phase = 0;
    loop {
        let mut line = Vec::new();
        use std::io::Read;
        match (&mut input).take(512 * 1024).read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) if line.len() < 512 * 1024 => {}
            _ => return std::process::ExitCode::FAILURE,
        }
        let reply = match serde_json::from_slice(&line) {
            Ok(req) => rpc(&req, &mut phase),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
        };
        if let Some(reply) = reply
            && (serde_json::to_writer(&mut output, &reply).is_err()
                || output.write_all(b"\n").is_err()
                || output.flush().is_err())
        {
            break;
        }
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_initialization_and_validate_input_before_dispatch() {
        let mut phase = 0;
        let req = |m: &str, p: Value| json!({"jsonrpc":"2.0","id":1,"method":m,"params":p});
        assert!(rpc(&req("tools/list", json!({})), &mut phase).unwrap()["error"].is_object());
        let hello = rpc(
            &req("initialize", json!({"protocolVersion":"2025-03-26"})),
            &mut phase,
        )
        .unwrap();
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26");
        assert!(
            rpc(
                &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                &mut phase
            )
            .is_none()
        );
        let list = rpc(&req("tools/list", json!({})), &mut phase).unwrap();
        assert!(
            list["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "arke_controls")
        );
        for (name, args) in [
            ("arke_pointer", json!({"action":"click","x":2,"y":0})),
            ("arke_favorites", json!({"action":"typo"})),
            ("arke_entries", json!({"limit":-1})),
            ("arke_open", json!({"path":"C:/","select":[1]})),
            ("arke_state", json!({"typo":1})),
        ] {
            let r = rpc(
                &req("tools/call", json!({"name":name,"arguments":args})),
                &mut phase,
            )
            .unwrap();
            assert_eq!(r["error"]["code"], -32602);
        }
    }
}
