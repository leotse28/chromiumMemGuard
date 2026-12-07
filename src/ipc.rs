// src/ipc.rs
// Bridge between the embedded web UI and the Rust engine.
//
// The WebView posts `{"id":n,"cmd":"...","args":{...}}` through
// `window.ipc.postMessage`. This handler runs on a WebView2 worker thread, so it
// only touches shared state behind mutexes and appends a JS snippet to a queue.
// The tao event loop drains that queue on the main thread and evaluates it.

use crate::config::{self, Config};
use crate::cycle::{self, RoundReport};
use crate::logger::Logger;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Pending = Arc<Mutex<VecDeque<String>>>;

/// Monotonic id for outstanding page evaluations.
pub static EVAL_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub struct AppState {
    pub config: Mutex<Config>,
    pub pending: Pending,
    pub daemon_on: Mutex<bool>,
    pub last_tick: Mutex<Option<Instant>>,
    pub last_report: Mutex<Option<RoundReport>>,
    pub selftest: Mutex<Option<String>>,
}

impl AppState {
    pub fn new(cfg: Config, pending: Pending) -> Self {
        Self {
            config: Mutex::new(cfg),
            pending,
            daemon_on: Mutex::new(false),
            last_tick: Mutex::new(None),
            last_report: Mutex::new(None),
            selftest: Mutex::new(None),
        }
    }

    /// Queue a snippet for the main thread to evaluate in the webview.
    pub fn push_js(&self, js: String) {
        self.pending.lock().unwrap().push_back(js);
    }

    pub fn take_pending(&self) -> Vec<String> {
        let mut q = self.pending.lock().unwrap();
        q.drain(..).collect()
    }

    /// True when the daemon is on and its interval has elapsed.
    pub fn tick_due(&self) -> bool {
        if !*self.daemon_on.lock().unwrap() {
            return false;
        }
        let secs = self.config.lock().unwrap().interval_secs.max(5);
        match *self.last_tick.lock().unwrap() {
            Some(t) => t + Duration::from_secs(secs) <= Instant::now(),
            None => true,
        }
    }

    pub fn mark_tick(&self) {
        *self.last_tick.lock().unwrap() = Some(Instant::now());
    }
}

#[derive(Deserialize)]
struct InMsg {
    id: u64,
    cmd: String,
    #[serde(default)]
    args: Value,
}

#[derive(Deserialize, Default)]
struct TrimArgs {
    /// Trim only these pids; empty means every eligible idle process.
    #[serde(default)]
    pids: Vec<u32>,
    /// Force dry-run for this single call.
    dry_run: Option<bool>,
}

/// Dispatch one UI command.
pub fn command(state: &AppState, logger: &Logger, cmd: &str, args: Value) -> Result<Value, String> {
    match cmd {
        "ping" => Ok(json!({
            "name": env!("CARGO_PKG_NAME"),
            "version": env!("CARGO_PKG_VERSION"),
            "target": "windows",
        })),

        "config" => Ok(serde_json::to_value(state.config.lock().unwrap().clone())
            .map_err(|e| e.to_string())?),

        "save_config" => {
            let incoming: Config = serde_json::from_value(args)
                .map_err(|e| format!("bad config payload: {e}"))?;
            let path = config::save_config(&incoming)
                .map_err(|e| format!("cannot write config: {e}"))?;
            *state.config.lock().unwrap() = incoming;
            logger.info(&format!("config saved to {}", path.display()));
            Ok(json!({ "path": path.display().to_string() }))
        }

        "scan" => {
            let cfg = state.config.lock().unwrap().clone();
            let report = cycle::run_cycle(&cfg, logger, false, None);
            *state.last_report.lock().unwrap() = Some(report.clone());
            Ok(serde_json::to_value(report).map_err(|e| e.to_string())?)
        }

        "trim" => {
            let mut cfg = state.config.lock().unwrap().clone();
            let ta: TrimArgs = serde_json::from_value(args).unwrap_or_default();
            if let Some(dr) = ta.dry_run {
                cfg.dry_run = dr;
            }
            let pids = if ta.pids.is_empty() { None } else { Some(ta.pids) };
            let report = cycle::run_cycle(&cfg, logger, false, pids.as_deref());
            *state.last_report.lock().unwrap() = Some(report.clone());
            Ok(serde_json::to_value(report).map_err(|e| e.to_string())?)
        }

        "status" => {
            let cfg = state.config.lock().unwrap().clone();
            let report = state.last_report.lock().unwrap().clone();
            Ok(json!({
                "config": cfg,
                "daemon": *state.daemon_on.lock().unwrap(),
                "sessionFreedMb": cycle::mb_bytes(crate::engine::freed_bytes() as usize),
                "report": report,
            }))
        }

        "daemon" => {
            #[derive(Deserialize)]
            struct D {
                on: bool,
            }
            let d: D = serde_json::from_value(args).map_err(|e| e.to_string())?;
            *state.daemon_on.lock().unwrap() = d.on;
            *state.last_tick.lock().unwrap() = if d.on {
                Some(std::time::Instant::now())
            } else {
                None
            };
            logger.info(&format!("auto-trim {}", if d.on { "on" } else { "off" }));
            Ok(json!({ "on": d.on }))
        }

        "log" => Ok(json!({ "lines": logger.tail(200) })),
          "clear_log" => {
              logger.clear();
              logger.info("log cleared");
              Ok(json!({ "ok": true }))
          }

        // Answer to a page evaluation requested via the HTTP API.
        "cg_eval" => {
            let seq: u64 = args
                .get("seq")
                .and_then(|v| v.as_u64())
                .unwrap_or(u64::MAX);
            // The page sends a JSON string; decode it so the API returns the
            // real value instead of a quoted string.
            // The page ships the value as a JSON string; decode it so the API
            // returns the real value rather than a quoted string.
            // The page ships the value as a JSON string; keep it as text so the
            // caller can hand it straight back as a JSON fragment.
            let value = args
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or("null")
                .to_string();
            if let Some(tx) = EVAL_WAITERS.lock().unwrap().remove(&seq) {
                let _ = tx.send(Some(value));
            }
            Ok(json!({ "answered": seq }))
        }

        "selftest" => {
            *state.selftest.lock().unwrap() = Some(serde_json::to_string(&args).unwrap_or_default());
            Ok(json!({ "recorded": true }))
        }

        other => Err(format!("unknown command: {other}")),
    }
}

/// Build the IPC handler closure handed to `WebViewBuilder::with_ipc_handler`.
pub fn make_handler(state: Arc<AppState>, logger: Arc<Logger>) -> impl Fn(http::Request<String>) + Send + Sync + 'static {
    move |req: http::Request<String>| {
        let body = req.into_body();
        let Ok(msg) = serde_json::from_str::<InMsg>(&body) else {
            return;
        };
        let result = command(&state, &logger, &msg.cmd, msg.args);
        let payload = match result {
            Ok(data) => json!({ "id": msg.id, "ok": true, "data": data }),
            Err(err) => json!({ "id": msg.id, "ok": false, "error": err }),
        };
        let s = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
        state.push_js(format!("window.__CG && window.__CG.onResponse({s});"));
    }
}

/// Outstanding page evaluations: sequence id -> channel back to the caller.
pub static EVAL_WAITERS: LazyLock<Mutex<HashMap<u64, std::sync::mpsc::Sender<Option<String>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));


/// Queue \`script\\\` for evaluation and wait (up to 5s) for its result.
/// Must not be called from the main thread: the snippet is drained there.
pub fn evaluate_global(state: &AppState, script: &str) -> Value {
    let id = EVAL_SEQ.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
    EVAL_WAITERS.lock().unwrap().insert(id, tx);
    let seq = id.to_string();
    let js = format!("window.__CG && window.__CG.eval({seq}, typeof ({script}) === 'function' ? ({script})() : ({script}));");
    state.push_js(js);
    let out = match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Some(v)) => serde_json::from_str(&v).unwrap_or(Value::String(v)),
        Ok(None) => json!({ "error": "page evaluation aborted" }),
        Err(_) => json!({ "error": "page evaluation timed out" }),
    };
    EVAL_WAITERS.lock().unwrap().remove(&id);
    out
}
