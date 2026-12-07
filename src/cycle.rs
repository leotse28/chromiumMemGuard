// src/cycle.rs
// One scan/trim round, shared by the CLI loop and the GUI daemon.

use crate::config::Config;
use crate::engine;
use crate::logger::Logger;
use serde::Serialize;

/// One row of the process table.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub pid: u32,
    pub name: String,
    pub working_set_mb: f64,
    pub private_mb: f64,
    pub peak_mb: f64,
    pub threads: u32,
    /// This process currently owns the foreground window.
    pub foreground: bool,
    /// Above min_working_set_mb, so it is a trimming candidate.
    pub eligible: bool,
    /// Trimmed during the last round.
    pub trimmed_mb: Option<f64>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RoundReport {
    pub rows: Vec<Row>,
    pub process_count: usize,
    pub total_working_set_mb: f64,
    pub total_private_mb: f64,
    pub trimmed_count: usize,
    pub freed_mb: f64,
    pub session_freed_mb: f64,
    pub dry_run: bool,
    pub at: u64,
}

fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Megabytes from a byte count, exposed for callers outside this module.
pub fn mb_bytes(bytes: usize) -> f64 {
    (mb(bytes) * 100.0).round() / 100.0
}

fn round(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Run one round: enumerate, optionally trim, log, report.
///
/// `selected_pids`, when `Some`, restricts trimming to those pids (per-row
/// "Trim" button). `None` means "trim every eligible idle process".
pub fn run_cycle(
    cfg: &Config,
    logger: &Logger,
    allow_foreground: bool,
    selected_pids: Option<&[u32]>,
) -> RoundReport {
    let procs = engine::enumerate_browsers();
    let fg = if cfg.protect_foreground && !allow_foreground {
        engine::foreground_pid()
    } else {
        None
    };

    let total_ws: usize = procs.iter().map(|p| p.working_set).sum();
    let total_priv: usize = procs.iter().map(|p| p.private_bytes).sum();

    logger.info(&format!(
        "scan: {} browser process(es), total working set {:.1} MB",
        procs.len(),
        mb(total_ws)
    ));

    let mut rows: Vec<Row> = Vec::new();
    let mut trimmed_count = 0usize;
    let mut freed: usize = 0;

    for p in procs.iter() {
        let is_fg = Some(p.pid) == fg;
        let eligible = !is_fg && p.working_set_mb() >= cfg.min_working_set_mb as f64;
        let selected = selected_pids.map(|s| s.contains(&p.pid)).unwrap_or(false);

        let mut trimmed_mb: Option<f64> = None;
        if eligible && (selected_pids.is_none() || selected) {
            if cfg.dry_run {
                logger.info(&format!(
                    "  [dry-run] would trim pid={} ({}) {:.1} MB -> ~{} MB",
                    p.pid,
                    p.name,
                    p.working_set_mb(),
                    cfg.target_working_set_mb
                ));
            } else {
                let rel = engine::trim_process(p, cfg.target_working_set_mb);
                if rel > 0 {
                    trimmed_mb = Some(mb(rel));
                    trimmed_count += 1;
                    freed += rel;
                    let after = engine::measure_opt(p.handle).unwrap_or(p.working_set);
                    logger.info(&format!(
                        "  trimmed pid={} ({}) {:.1} -> {:.1} MB (freed {:.1} MB)",
                        p.pid,
                        p.name,
                        mb(p.working_set),
                        mb(after),
                        mb(rel)
                    ));
                }
            }
        }

        rows.push(Row {
            pid: p.pid,
            name: p.name.clone(),
            working_set_mb: round(mb(p.working_set)),
            private_mb: round(mb(p.private_bytes)),
            peak_mb: round(mb(p.peak_working_set)),
            threads: p.thread_count,
            foreground: is_fg,
            eligible,
            trimmed_mb,
        });
    }

    // Biggest first, so the table reads like a task manager.
    rows.sort_by(|a, b| b.working_set_mb.partial_cmp(&a.working_set_mb).unwrap_or(std::cmp::Ordering::Equal));

    if trimmed_count > 0 {
        logger.info(&format!(
            "round done: trimmed {} process(es), freed {:.1} MB",
            trimmed_count,
            mb(freed)
        ));
    }

    RoundReport {
        rows,
        process_count: procs.len(),
        total_working_set_mb: round(mb(total_ws)),
        total_private_mb: round(mb(total_priv)),
        trimmed_count,
        freed_mb: round(mb(freed)),
        session_freed_mb: round(mb(engine::freed_bytes() as usize)),
        dry_run: cfg.dry_run,
        at: now_secs(),
    }
}
