// src/api.rs
// A tiny HTTP API on loopback so an AI agent (or any local script) can drive
// and inspect the running app without touching the GUI. It reuses the exact
// same command dispatcher as the web UI, so what the agent tests is what the
// user sees.
//
//   GET /api/help                 -> endpoints and command list (no token)
//   GET /api/ping                 -> name / version / bound address (no token)
//   GET /api/status               -> config + daemon + last report
//   GET /api/config               -> current config
//   GET /api/log                  -> recent log lines
//   GET /api/dom                  -> rendered page HTML (UI verification)
//   POST /api/cmd/<name>          -> run one UI command; JSON body is its args
//   POST /api/call                -> evaluate a JS expression in the page
//
// Every endpoint except /api/help and /api/ping requires the per-start token
// written to api.txt. Host and Origin are checked to block DNS-rebinding and
// cross-site requests (P-06).

use crate::ipc::{self, AppState};
use crate::logger::Logger;
use crate::util;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Bound address of the live server, readable by anything in-process.
pub static ADDR: Mutex<Option<String>> = Mutex::new(None);
/// Per-start API token. Never logged; written to api.txt for local clients.
static TOKEN: Mutex<Option<String>> = Mutex::new(None);

/// End of an HTTP head.
const END: &[u8; 4] = b"\r\n\r\n";
const READ_CAP: usize = 512 * 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_CONNS: usize = 32;

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// Start the API. Tries `port` first, then walks forward while ports are
/// taken, then falls back to the OS-chosen port. Returns the bound address.
pub fn start(state: Arc<AppState>, logger: Arc<Logger>, port: u16) -> Option<String> {
    let listener = bind(port)?;
    let addr = listener.local_addr().ok()?.to_string();
    let token = new_token();
    *util::lock(&ADDR) = Some(addr.clone());
    *util::lock(&TOKEN) = Some(token.clone());
    write_port_file(&addr, &token);
    logger.info(&format!("api: listening on http://{addr}"));
    let active = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || accept_loop(listener, state, logger, active));
    Some(addr)
}

fn new_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let stack = &nanos as *const _ as usize as u128;
    let mut h1 = std::collections::hash_map::DefaultHasher::new();
    nanos.hash(&mut h1);
    pid.hash(&mut h1);
    stack.hash(&mut h1);
    let a = h1.finish();
    let mut h2 = std::collections::hash_map::DefaultHasher::new();
    (nanos >> 64).hash(&mut h2);
    a.hash(&mut h2);
    stack.hash(&mut h2);
    let b = h2.finish();
    format!("{:016x}{:016x}", a, b)
}

fn bind(port: u16) -> Option<TcpListener> {
    let host = "127.0.0.1";
    let mut last: Option<std::io::Error> = None;
    for offset in 0..20u16 {
        let Some(p) = port.checked_add(offset) else {
            break;
        };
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

/// Next to the executable, so an agent can find the port and token.
fn write_port_file(addr: &str, token: &str) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent().map(|d| d.to_path_buf()) else {
        return;
    };
    let info = json!({
        "addr": format!("http://{addr}"),
        "token": token,
    });
    let text = serde_json::to_string_pretty(&info).unwrap_or_default();
    let path = dir.join("api.txt");
    if std::fs::write(&path, &text).is_err() {
        // Read-only install directory: fall back to the current directory.
        let _ = std::fs::write("api.txt", &text);
    }
}

fn accept_loop(
    listener: TcpListener,
    state: Arc<AppState>,
    logger: Arc<Logger>,
    active: Arc<AtomicUsize>,
) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS {
            active.fetch_sub(1, Ordering::SeqCst);
            let _ = write_simple(&stream, 503, "too many concurrent connections");
            continue;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_nodelay(true);
        let state = Arc::clone(&state);
        let logger = Arc::clone(&logger);
        let active = Arc::clone(&active);
        std::thread::spawn(move || {
            let t = Instant::now();
            if let Err(e) = handle(stream, &state, &logger) {
                logger.info(&format!("api: request error: {e}"));
            }
            if t.elapsed().as_secs() > 2 {
                logger.info(&format!("api: slow request: {}s", t.elapsed().as_secs()));
            }
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

fn handle(mut stream: TcpStream, state: &AppState, logger: &Logger) -> std::io::Result<()> {
    let req = match read_request(&mut stream) {
        Ok(r) => r,
        Err((status, msg)) => {
            return write_response(&mut stream, status, &json!({ "ok": false, "error": msg }));
        }
    };
    if let Err((status, msg)) = check_request(&req) {
        return write_response(&mut stream, status, &json!({ "ok": false, "error": msg }));
    }
    let (status, payload) = route(state, logger, &req);
    write_response(&mut stream, status, &payload)
}

fn read_request(stream: &mut TcpStream) -> Result<HttpRequest, (u16, String)> {
    let mut buf = vec![0u8; 8192];
    let mut got = Vec::new();
    let head_end = loop {
        let n = stream.read(&mut buf).map_err(read_error)?;
        if n == 0 {
            return Err((400, "empty request".into()));
        }
        got.extend_from_slice(&buf[..n]);
        if let Some(p) = got.windows(4).position(|w| w == END) {
            break p;
        }
        if got.len() > READ_CAP {
            return Err((413, "request head too large".into()));
        }
    };

    let head = String::from_utf8_lossy(&got[..head_end]);
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    if method.is_empty() || path.is_empty() {
        return Err((400, "bad request line".into()));
    }
    let mut headers = HashMap::new();
    for line in lines {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        headers.insert(key.trim().to_ascii_lowercase(), value.trim().to_string());
    }

    let len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return Err((413, format!("body too large (max {MAX_BODY} bytes)")));
    }
    let mut body = got[head_end + 4..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut buf).map_err(read_error)?;
        if n == 0 {
            return Err((400, "truncated request body".into()));
        }
        body.extend_from_slice(&buf[..n]);
        if body.len() > MAX_BODY + READ_CAP {
            return Err((413, "body too large".into()));
        }
    }
    body.truncate(len);
    Ok(HttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn read_error(e: std::io::Error) -> (u16, String) {
    if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut {
        (408, "request timeout".into())
    } else {
        (400, e.to_string())
    }
}

fn check_request(req: &HttpRequest) -> Result<(), (u16, String)> {
    if req.method != "GET" && req.method != "POST" {
        return Err((405, "method not allowed".into()));
    }

    let host = req
        .headers
        .get("host")
        .ok_or_else(|| (400, "missing Host header".into()))?;
    let host = host.to_ascii_lowercase();
    let host_ok = host == "127.0.0.1"
        || host == "localhost"
        || host.starts_with("127.0.0.1:")
        || host.starts_with("localhost:");
    if !host_ok {
        return Err((403, "invalid Host header".into()));
    }

    if let Some(origin) = req.headers.get("origin") {
        let o = origin.to_ascii_lowercase();
        let origin_ok = o == "http://127.0.0.1"
            || o == "http://localhost"
            || o.starts_with("http://127.0.0.1:")
            || o.starts_with("http://localhost:");
        if !origin_ok {
            return Err((403, "cross-origin request rejected".into()));
        }
    }

    let path_only = req.path.split('?').next().unwrap_or("");
    if path_only == "/api/ping" || path_only == "/api/help" {
        return Ok(());
    }

    let expected = util::lock(&TOKEN).clone().unwrap_or_default();
    let header_token = req
        .headers
        .get("x-auth-token")
        .cloned()
        .or_else(|| {
            req.headers
                .get("authorization")
                .and_then(|v| v.strip_prefix("Bearer ").map(|s| s.to_string()))
        })
        .unwrap_or_default();
    let query_token = query_param(&req.path, "token").unwrap_or_default();
    if expected.is_empty() || (header_token != expected && query_token != expected) {
        return Err((401, "missing or invalid API token".into()));
    }

    if req.method == "POST" && !req.body.is_empty() {
        let ct = req
            .headers
            .get("content-type")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !ct.starts_with("application/json") {
            return Err((415, "Content-Type must be application/json".into()));
        }
    }
    Ok(())
}

fn query_param(path: &str, key: &str) -> Option<String> {
    let (_, query) = path.split_once('?')?;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k == key {
            return Some(v.to_string());
        }
    }
    None
}

fn route(state: &AppState, logger: &Logger, req: &HttpRequest) -> (u16, Value) {
    let path = req.path.split('?').next().unwrap_or("");

    if req.method == "GET" {
        return match path {
            "/api/help" => (200, help()),
            "/api/ping" => (
                200,
                json!({
                    "ok": true,
                    "data": {
                        "name": env!("CARGO_PKG_NAME"),
                        "version": env!("CARGO_PKG_VERSION"),
                        "api": true,
                        "addr": *util::lock(&ADDR),
                    }
                }),
            ),
            "/api/status" => run(state, logger, "status", json!({})),
            "/api/config" => run(state, logger, "config", json!({})),
            "/api/log" => run(state, logger, "log", json!({})),
            "/api/dom" => dom(state),
            _ => (404, json!({ "ok": false, "error": "unknown endpoint" })),
        };
    }

    if req.method == "POST" {
        let args: Value = if req.body.is_empty() {
            json!({})
        } else {
            match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return (
                        400,
                        json!({ "ok": false, "error": format!("invalid JSON body: {e}") }),
                    );
                }
            }
        };
        if path == "/api/call" {
            let script = match args.get("script").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => {
                    return (400, json!({ "ok": false, "error": "missing 'script'" }));
                }
            };
            let value = ipc::evaluate_global(state, &script);
            return (200, json!({ "ok": true, "data": value }));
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
    (200, json!({ "ok": true, "data": { "html": r } }))
}

fn write_response(stream: &mut TcpStream, status: u16, payload: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
    let mut head = String::new();
    head.push_str(&format!("HTTP/1.1 {} {}\r\n", status, status_text(status)));
    head.push_str("Content-Type: application/json; charset=utf-8\r\n");
    head.push_str(&format!("Content-Length: {}\r\n", text.len()));
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(text.as_bytes())?;
    Ok(())
}

fn write_simple(stream: &TcpStream, status: u16, message: &str) -> std::io::Result<()> {
    let text = json!({ "ok": false, "error": message }).to_string();
    let mut head = String::new();
    head.push_str(&format!("HTTP/1.1 {} {}\r\n", status, status_text(status)));
    head.push_str("Content-Type: application/json; charset=utf-8\r\n");
    head.push_str(&format!("Content-Length: {}\r\n", text.len()));
    head.push_str("Connection: close\r\n\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(text.as_bytes());
    (&*stream).write_all(&out)
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn help() -> Value {
    json!({
        "ok": true,
        "auth": "Send X-Auth-Token: <token> (from api.txt) on every endpoint except /api/help and /api/ping.",
        "endpoints": {
            "GET /api/help": "this list",
            "GET /api/ping": "liveness + version (no token)",
            "GET /api/status": "config, daemon state, last report",
            "GET /api/config": "current config",
            "GET /api/log": "recent log lines",
            "GET /api/dom": "rendered page HTML (verify the UI)",
            "POST /api/cmd/<name>": "run one UI command; JSON body is its args",
            "POST /api/call": "body {script: '<expression>'} returns the page value",
        },
        "commands": [
            "ping", "config", "save_config", "scan", "trim",
            "status", "daemon", "log", "clear_log",
        ],
        "examples": [
            "GET /api/ping",
            "POST /api/cmd/scan with body {}",
            "POST /api/cmd/trim with body {all: true}",
            "POST /api/cmd/trim with body {pids: [1234]}",
            "POST /api/cmd/daemon with body {on: true}",
            "POST /api/cmd/save_config with body {language: 'en'}",
            "POST /api/call with body {script: 'document.body.innerText'}",
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_query_parameter() {
        assert_eq!(
            query_param("/api/status?token=abc", "token"),
            Some("abc".into())
        );
        assert_eq!(
            query_param("/api/status?x=1&token=abc", "token"),
            Some("abc".into())
        );
        assert_eq!(query_param("/api/status", "token"), None);
        assert_eq!(query_param("/api/status?token", "token"), None);
    }

    #[test]
    fn status_text_covers_used_codes() {
        assert_eq!(status_text(200), "OK");
        assert_eq!(status_text(413), "Payload Too Large");
        assert_eq!(status_text(999), "Error");
    }
}
