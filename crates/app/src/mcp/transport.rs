use gpui::App;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

type Reply = Result<Value, String>;
const TIMEOUT: Duration = Duration::from_secs(8);
#[derive(Serialize, Deserialize)]
struct Endpoint {
    pid: u32,
    port: u16,
    secret: String,
}
fn folder() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("Arke/mcp"))
        .ok_or_else(|| "LOCALAPPDATA is unavailable".into())
}
fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn read_json(src: &mut TcpStream, limit: u64) -> Result<Value, String> {
    let mut buf = Vec::new();
    BufReader::new(src)
        .take(limit)
        .read_until(b'\n', &mut buf)
        .map_err(message)?;
    if buf.last() != Some(&b'\n') {
        return Err("Incomplete or oversized MCP message".into());
    }
    serde_json::from_slice(&buf).map_err(message)
}
fn send_json(dst: &mut TcpStream, value: &Value) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(message)?;
    bytes.push(b'\n');
    dst.write_all(&bytes).map_err(message)
}
fn exchange(ep: &Endpoint, name: &str, args: &Value) -> Reply {
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, ep.port).into();
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(300)).map_err(message)?;
    stream
        .set_read_timeout(Some(TIMEOUT + Duration::from_secs(2)))
        .map_err(message)?;
    stream.set_write_timeout(Some(TIMEOUT)).map_err(message)?;
    send_json(
        &mut stream,
        &json!({"secret":ep.secret,"name":name,"args":args}),
    )?;
    let mut v = read_json(&mut stream, 40 * 1024 * 1024)?;
    if let Some(error) = v["error"].as_str() {
        return Err(error.into());
    }
    if let Some(ok) = v.get_mut("ok") {
        return Ok(ok.take());
    }
    Err("Invalid reply from Arke".into())
}
pub(super) fn call(name: &str, args: &Value) -> Reply {
    let entries = fs::read_dir(folder()?).ok();
    let mut live = Vec::new();
    let wanted = args
        .get("instance")
        .map(|v| v.as_u64().ok_or("instance must be a PID"))
        .transpose()?;
    for item in entries.into_iter().flatten().flatten() {
        if item.path().extension().is_none_or(|s| s != "json") {
            continue;
        }
        let Some(ep) = fs::read(item.path())
            .ok()
            .and_then(|b| serde_json::from_slice::<Endpoint>(&b).ok())
        else {
            continue;
        };
        if wanted.is_some_and(|id| id != u64::from(ep.pid)) {
            continue;
        }
        if exchange(&ep, "ping", &Value::Null).is_ok() {
            live.push(ep);
        }
    }
    if name == "arke_instances" {
        return Ok(json!(live.iter().map(|e| e.pid).collect::<Vec<_>>()));
    }
    match live.as_slice() {
        [ep] => exchange(ep, name, args),
        [] => Err("Open Arke and enable MCP in Settings. No enabled instance is available.".into()),
        _ => Err("Several instances are enabled. Use arke_instances and pass instance.".into()),
    }
}
enum UiOutput {
    Json(Value),
    Screen(image::RgbaImage),
}
struct Job {
    name: String,
    args: Value,
    reply: flume::Sender<Result<UiOutput, String>>,
    expires: Instant,
}
pub(super) struct Server {
    on: Arc<AtomicBool>,
    addr: SocketAddrV4,
    file: PathBuf,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.on.store(false, Ordering::Release);
        let _ = fs::remove_file(&self.file);
        let _ = TcpStream::connect_timeout(&self.addr.into(), Duration::from_millis(100));
    }
}
pub(super) fn start(cx: &mut App) -> Result<Server, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(message)?;
    let port = listener.local_addr().map_err(message)?.port();
    let dir = folder()?;
    fs::create_dir_all(&dir).map_err(message)?;
    let pid = std::process::id();
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(message)?;
    let ep = Endpoint {
        pid,
        port,
        secret: arke_core::format::hex(&key),
    };
    let file = dir.join(format!("{pid}.json"));
    let tmp = file.with_extension("tmp");
    fs::write(&tmp, serde_json::to_vec(&ep).map_err(message)?).map_err(message)?;
    fs::rename(tmp, &file).map_err(message)?;
    let on = Arc::new(AtomicBool::new(true));
    let server = Server {
        on: Arc::clone(&on),
        file,
        addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
    };
    let (tx, rx) = flume::bounded::<Job>(16);
    let running = Arc::clone(&on);
    std::thread::Builder::new()
        .name("arke-mcp-local".into())
        .spawn(move || {
            for stream in listener.incoming() {
                if !running.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(TIMEOUT));
                let Ok(req) = read_json(&mut stream, 512 * 1024) else {
                    continue;
                };
                if req["secret"] != ep.secret || !running.load(Ordering::Acquire) {
                    continue;
                }
                let name = req["name"].as_str().unwrap_or("");
                let result = if name == "ping" {
                    Ok(json!(true))
                } else if name == "arke_controls" {
                    crate::platform::accessible_controls::handle(&req["args"])
                } else {
                    let (reply, wait) = flume::bounded(1);
                    let job = Job {
                        name: name.into(),
                        args: req["args"].clone(),
                        reply,
                        expires: Instant::now() + TIMEOUT,
                    };
                    tx.try_send(job)
                        .map_err(message)
                        .and_then(|()| wait.recv_timeout(TIMEOUT).map_err(message)?)
                        .and_then(|output| match output {
                            UiOutput::Json(value) => Ok(value),
                            UiOutput::Screen(img) => super::ui::encode_screen(img),
                        })
                };
                let result = match result {
                    Ok(v) => json!({"ok":v}),
                    Err(e) => json!({"error":e}),
                };
                let _ = send_json(&mut stream, &result);
            }
        })
        .map_err(message)?;
    cx.spawn(async move |cx| {
        while let Ok(job) = rx.recv_async().await {
            let result = if !on.load(Ordering::Acquire) || Instant::now() >= job.expires {
                Err("MCP disabled or request expired".into())
            } else {
                cx.update(|cx| {
                    if !crate::settings::SettingsStore::global(cx)
                        .read(cx)
                        .settings
                        .mcp_enabled
                    {
                        return Err("MCP is disabled".into());
                    }
                    if job.name == "arke_screen" {
                        super::ui::capture(&job.args, cx).map(UiOutput::Screen)
                    } else {
                        super::ui::handle(&job.name, &job.args, cx).map(UiOutput::Json)
                    }
                })
            };
            let _ = job.reply.send(result);
        }
    })
    .detach();
    Ok(server)
}
