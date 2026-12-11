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
use crate::util;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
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
    /// Serializes scan/trim rounds across the daemon and IPC commands (P-16).
    pub cycle_lock: Mutex<()>,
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
            cycle_lock: Mutex::new(()),
        }
    }

    /// Queue a snippet for the main thread to evaluate in the webview.
    pub fn push_js(&self, js: String) {
        util::lock(&self.pending).push_back(js);
    }

    pub fn take_pending(&self) -> Vec<String> {
        let mut q = util::lock(&self.pending);
        q.drain(..).collect()
    }

    /// True when the daemon is on and its interval has elapsed.
    pub fn tick_due(&self) -> bool {
        if !*util::lock(&self.daemon_on) {
            return false;
        }
        let secs = util::lock(&self.config).interval_secs.max(5);
        match *util::lock(&self.last_tick) {
            Some(t) => t + Duration::from_secs(secs) <= Instant::now(),
            None => true,
        }
    }

    pub fn mark_tick(&self) {
        *util::lock(&self.last_tick) = Some(Instant::now());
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
    /// Trim only these pids (per-row button).
    #[serde(default)]
    pids: Option<Vec<u32>>,
    /// Explicitly trim every eligible idle process (the "Trim idle" button).
    #[serde(default)]
    all: bool,
    /// Force dry-run for this single call.
    #[serde(default)]
    dry_run: Option<bool>,
}

fn run_guard(state: &AppState) -> Result<std::sync::MutexGuard<'_, ()>, String> {
    util::try_lock(&state.cycle_lock)
        .ok_or_else(|| "another scan or trim is already running".to_string())
}

/// Dispatch one UI command.
pub fn command(state: &AppState, logger: &Logger, cmd: &str, args: Value) -> Result<Value, String> {
    match cmd {
        "ping" => Ok(json!({
            "name": env!("CARGO_PKG_NAME"),
            "version": env!("CARGO_PKG_VERSION"),
            "target": "windows",
        })),

        "config" => {
            Ok(serde_json::to_value(util::lock(&state.config).clone())
                .map_err(|e| e.to_string())?)
        }

        "save_config" => {
            // Merge the submitted fields into the current config so fields the
            // settings drawer does not expose (dry_run, max_log_bytes) keep
            // their values (P-20).
            let incoming = args
                .as_object()
                .ok_or_else(|| "config payload must be a JSON object".to_string())?;
            let mut merged = serde_json::to_value(util::lock(&state.config).clone())
                .map_err(|e| e.to_string())?;
            if let Value::Object(map) = &mut merged {
                for (k, v) in incoming {
                    map.insert(k.clone(), v.clone());
                }
            }
            let next: Config =
                serde_json::from_value(merged).map_err(|e| format!("bad config payload: {e}"))?;
            next.validate()?;
            let path =
                config::save_config(&next).map_err(|e| format!("cannot write config: {e}"))?;
            logger.set_max_bytes(next.max_log_bytes);
            *util::lock(&state.config) = next;
            logger.info(&format!("config saved to {}", path.display()));
            Ok(json!({ "path": path.display().to_string() }))
        }

        "scan" => {
            // The Scan button is read-only: force dry-run regardless of the
            // saved config (P-01).
            let mut cfg = util::lock(&state.config).clone();
            cfg.dry_run = true;
            let _guard = run_guard(state)?;
            let report = cycle::run_cycle(&cfg, logger, cfg.allow_foreground, None);
            *util::lock(&state.last_report) = Some(report.clone());
            Ok(serde_json::to_value(report).map_err(|e| e.to_string())?)
        }

        "trim" => {
            let ta: TrimArgs =
                serde_json::from_value(args).map_err(|e| format!("bad trim payload: {e}"))?;
            if ta.all && ta.pids.is_some() {
                return Err("trim payload cannot set both 'all' and 'pids'".into());
            }
            if !ta.all && ta.pids.is_none() {
                return Err("trim payload must set 'all: true' or a non-empty 'pids' array".into());
            }
            let pids: Option<Vec<u32>> = match ta.pids {
                Some(v) if v.is_empty() => {
                    return Err("'pids' must not be empty".into());
                }
                Some(v) => Some(v),
                None => None,
            };
            let mut cfg = util::lock(&state.config).clone();
            if let Some(dr) = ta.dry_run {
                cfg.dry_run = dr;
            }
            let _guard = run_guard(state)?;
            let report = cycle::run_cycle(&cfg, logger, cfg.allow_foreground, pids.as_deref());
            *util::lock(&state.last_report) = Some(report.clone());
            Ok(serde_json::to_value(report).map_err(|e| e.to_string())?)
        }

        "status" => {
            let cfg = util::lock(&state.config).clone();
            let report = util::lock(&state.last_report).clone();
            Ok(json!({
                "config": cfg,
                "daemon": *util::lock(&state.daemon_on),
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
            *util::lock(&state.daemon_on) = d.on;
            *util::lock(&state.last_tick) = if d.on {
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
            let seq: u64 = args.get("seq").and_then(|v| v.as_u64()).unwrap_or(u64::MAX);
            // The page sends a JSON string; decode it so the API returns the
            // real value instead of a quoted string.
            let value = args
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or("null")
                .to_string();
            if let Some(tx) = util::lock(&EVAL_WAITERS).remove(&seq) {
                let _ = tx.send(Some(value));
            }
            Ok(json!({ "answered": seq }))
        }

        "selftest" => {
            *util::lock(&state.selftest) = Some(serde_json::to_string(&args).unwrap_or_default());
            Ok(json!({ "recorded": true }))
        }

        other => Err(format!("unknown command: {other}")),
    }
}

/// Build the IPC handler closure handed to `WebViewBuilder::with_ipc_handler`.
pub fn make_handler(
    state: Arc<AppState>,
    logger: Arc<Logger>,
) -> impl Fn(http::Request<String>) + Send + Sync + 'static {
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

/// Queue `script` for evaluation and wait (up to 5s) for its result.
/// Must not be called from the main thread: the snippet is drained there.
pub fn evaluate_global(state: &AppState, script: &str) -> Value {
    let id = EVAL_SEQ.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
    util::lock(&EVAL_WAITERS).insert(id, tx);
    let seq = id.to_string();
    let js = format!("window.__CG && window.__CG.eval({seq}, typeof ({script}) === 'function' ? ({script})() : ({script}));");
    state.push_js(js);
    let out = match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Some(v)) => serde_json::from_str(&v).unwrap_or(Value::String(v)),
        Ok(None) => json!({ "error": "page evaluation aborted" }),
        Err(_) => json!({ "error": "page evaluation timed out" }),
    };
    util::lock(&EVAL_WAITERS).remove(&id);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_args_accept_all() {
        let a: TrimArgs = serde_json::from_value(json!({"all": true})).unwrap();
        assert!(a.all);
        assert!(a.pids.is_none());
        assert!(a.dry_run.is_none());
    }

    #[test]
    fn trim_args_accept_pids() {
        let a: TrimArgs = serde_json::from_value(json!({"pids": [1, 2]})).unwrap();
        assert!(!a.all);
        assert_eq!(a.pids.unwrap(), vec![1, 2]);
    }

    #[test]
    fn trim_args_reject_wrong_type() {
        assert!(serde_json::from_value::<TrimArgs>(json!({"pids": "abc"})).is_err());
    }
}
