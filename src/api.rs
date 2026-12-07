// src/api.rs
// A tiny HTTP API on loopback so an AI agent (or any local script) can drive
// and inspect the running app without touching the GUI. It reuses the exact
// same command dispatcher as the web UI, so what the agent tests is what the
// user sees.
//
   // GET /api/help                 -> endpoints and command list
   // GET /api/ping                 -> name / version / bound address
   // GET /api/status               -> config + daemon + last report
   // GET /api/config               -> current config
   // GET /api/log                  -> recent log lines
   // GET /api/dom                  -> rendered page HTML (UI verification)
   // POST /api/cmd/<name>           -> run one UI command; JSON body is its args
   // POST /api/call                 -> evaluate JS in the page, return the value
//
// Only std::net is used: no new crates, no extra daemon thread.

use crate::ipc::{self, AppState};
use crate::logger::Logger;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Bound address of the live server, readable by anything in-process.
pub static ADDR: Mutex<Option<String>> = Mutex::new(None);

/// End of an HTTP head, in both byte and text form.
const END: &[u8; 4] = b"\r\n\r\n";
const END_STR: &str = "\r\n";

const READ_CAP: usize = 512 * 1024;
const MAX_BODY: usize = 256 * 1024;

/// Start the API. Tries `port` first, then walks forward while ports are
/// taken, then falls back to the OS-chosen port. Returns the bound address.
pub fn start(state: Arc<AppState>, logger: Arc<Logger>, port: u16) -> Option<String> {
    let listener = bind(port)?;
    let addr = listener.local_addr().ok()?.to_string();
    *ADDR.lock().unwrap() = Some(addr.clone());
    write_port_file(&addr);
    logger.info(&format!("api: listening on http://{addr}"));
    std::thread::spawn(move || accept_loop(listener, state, logger));
    Some(addr)
}

fn bind(port: u16) -> Option<TcpListener> {
    let host = "127.0.0.1";
    let mut last: Option<std::io::Error> = None;
    for offset in 0..20u16 {
        let Some(p) = port.checked_add(offset) else { break };
        match TcpListener::bind((host, p)) {
            Ok(l) => return Some(l),
            Err(e) => last = Some(e),
        }
    }
    match TcpListener::bind((host, 0)) {
        Ok(l) => Some(l),
        Err(e) => {
            eprintln!("api: cannot bind: {e}");
            if let Some(e) = last {
                eprintln!("api: also failed at {port}: {e}");
            }
            None
        }
    }
}

/// Next to the executable, so an agent can find the port without logs.
fn write_port_file(addr: &str) {
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(dir) = exe.parent().map(|d| d.to_path_buf()) else { return };
    let _ = std::fs::write(dir.join("api.txt"), addr);
}

fn accept_loop(listener: TcpListener, state: Arc<AppState>, logger: Arc<Logger>) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_nodelay(true);
        let state = Arc::clone(&state);
        let logger = Arc::clone(&logger);
        std::thread::spawn(move || {
            let t = Instant::now();
            if let Err(e) = handle(stream, &state, &logger) {
                logger.info(&format!("api: request error: {e}"));
            }
            if t.elapsed().as_secs() > 2 {
                logger.info(&format!("api: slow request: {}s", t.elapsed().as_secs()));
            }
        });
    }
}

fn handle(mut stream: TcpStream, state: &AppState, logger: &Logger) -> std::io::Result<()> {
    let req = read_request(&mut stream)?;
    let (method, path, body) = parse(&req)?;
    let (status, payload) = route(state, logger, &method, &path, &body);
    let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
    // Header built from the END constant so the CRLF spelling lives in one place.
    let mut head = String::new();
    head.push_str("HTTP/1.1 ");
    head.push_str(&status.to_string());
    head.push_str(END_STR);
    head.push_str("Content-Type: application/json; charset=utf-8");
    head.push_str(END_STR);
    head.push_str("Content-Length: ");
    head.push_str(&text.len().to_string());
    head.push_str(END_STR);
    head.push_str("Connection: close");
    head.push_str(END_STR);
    // Write header and body as one buffer so they arrive together.
    let mut out = head.into_bytes();
    out.extend_from_slice(text.as_bytes());
    stream.write_all(&out)?;
    logger.info(&format!("api: sent {} bytes total", out.len()));
    Ok(())
}
fn read_request(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; 8192];
    let mut got = Vec::new();
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
        if got.windows(4).any(|w| w == END) || got.len() >= READ_CAP {
            break;
        }
    }
    Ok(got)
}

fn parse(raw: &[u8]) -> std::io::Result<(String, String, Vec<u8>)> {
    let head_end = raw.windows(4).position(|w| w == END).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "bad request")
    })?;
    let head = String::from_utf8_lossy(&raw[..head_end]);
    let mut lines = head.split(END_STR);
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut len = 0usize;
    for line in lines {
        let Some((key, value)) = line.split_once(':') else { continue };
        if key.eq_ignore_ascii_case("content-length") {
            len = value.trim().parse().unwrap_or(0);
        }
    }
    let need = head_end + 4 + len.min(MAX_BODY);
    let body = if raw.len() >= need {
        raw[head_end + 4..need].to_vec()
    } else {
        Vec::new()
    };
    Ok((method, path, body))
}

fn route(state: &AppState, logger: &Logger, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
    let args: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(body).unwrap_or_else(|_| json!({}))
    };

    if method == "GET" {
        return match path {
            "/api/help" => (200, help()),
            "/api/ping" => (200, json!({
                "name": env!("CARGO_PKG_NAME"),
                "version": env!("CARGO_PKG_VERSION"),
                "api": true,
                "addr": *ADDR.lock().unwrap(),
            })),
            "/api/status" => run(state, logger, "status", json!({})),
            "/api/config" => run(state, logger, "config", json!({})),
            "/api/log" => run(state, logger, "log", json!({})),
            "/api/dom" => dom(state),
            _ => (404, json!({ "ok": false, "error": "unknown endpoint" })),
        };
    }

    if method == "POST" {
        if path == "/api/call" {
            let script = match args.get("script").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => {
                    return (400, json!({ "ok": false, "error": "missing 'script'" }));
                }
            };
            return (200, ipc::evaluate_global(state, &script));
        }
        if let Some(name) = path.strip_prefix("/api/cmd/") {
            return run(state, logger, name, args);
        }
    }

    (404, json!({ "ok": false, "error": "unknown endpoint" }))
}

fn run(state: &AppState, logger: &Logger, cmd: &str, args: Value) -> (u16, Value) {
    match ipc::command(state, logger, cmd, args) {
        Ok(data) => (200, json!({ "ok": true, "data": data })),
        Err(e) => (400, json!({ "ok": false, "error": e })),
    }
}

fn dom(state: &AppState) -> (u16, Value) {
    let r = ipc::evaluate_global(
        state,
        "document.documentElement ? document.documentElement.outerHTML : ''",
    );
    (200, json!({ "ok": true, "html": r }))
}

fn help() -> Value {
    json!({
            "ok": true,
            "endpoints": {
                "GET /api/help": "this list",
                "GET /api/ping": "liveness + version",
                "GET /api/status": "config, daemon state, last report",
                "GET /api/config": "current config",
                "GET /api/log": "recent log lines",
                "GET /api/dom": "rendered page HTML (verify the UI)",
                "POST /api/cmd/<name>": "run one UI command; JSON body is its args",
                "POST /api/call": "body {script: '...'} returns the page value",
            },
            "commands": [
                "ping", "config", "save_config", "scan", "trim",
                "status", "daemon", "log", "clear_log",
            ],
            "examples": [
                "POST /api/cmd/scan with body {}",
                "POST /api/cmd/trim with body {pids: [1234]}",
                "POST /api/cmd/daemon with body {on: true}",
                "POST /api/cmd/save_config with body {language: 'en'}",
                "POST /api/call with body {script: 'document.body.innerText'}",
            ],
    })
}
