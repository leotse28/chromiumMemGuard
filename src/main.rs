#![windows_subsystem = "windows"]
// src/main.rs
// Entry point. With no arguments (or --gui) the desktop UI opens; the
// command-line flags keep the original console behaviour.

mod api;
mod config;
mod cycle;
mod engine;
mod gui;
mod ipc;
mod logger;
mod tray;
mod util;

use clap::Parser;
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "chromium-mem-guard",
    version,
    about = "Reduce working-set memory of idle Chromium-family browser processes"
)]
struct Args {
    /// Open the desktop UI (default when no other flag is given).
    #[arg(long, default_value_t = false)]
    gui: bool,

    /// Run headless in the console instead of opening the UI.
    #[arg(long, default_value_t = false)]
    cli: bool,

    /// Run the UI self test and exit.
    #[arg(long, default_value_t = false)]
    selftest: bool,

    /// Perform a single scan/trim pass and exit.
    #[arg(long, default_value_t = false)]
    once: bool,

    /// Print current stats only; do not modify anything.
    #[arg(long, default_value_t = false)]
    status: bool,

    /// Report what would be trimmed; never modify anything.
    #[arg(long, default_value_t = false)]
    dry_run: bool,

    /// Also trim the process that currently owns the foreground window.
    #[arg(long, default_value_t = false)]
    allow_foreground: bool,

    /// Port for the local HTTP API used by agents and scripts. The app
    /// walks forward if it is taken; the bound address goes to api.txt.
    #[arg(long, default_value_t = 8787)]
    api_port: u16,

    /// Show everything (verbose).
    #[arg(short, long, default_value_t = false)]
    verbose: bool,

    /// Override the scan interval (seconds).
    #[arg(long, value_name = "SECS")]
    interval: Option<u64>,

    /// Override target working set per process (MB).
    #[arg(long, value_name = "MB")]
    target: Option<u64>,
}

fn main() {
    // GUI-subsystem build: attach to the parent console so CLI flags
    // (--once/--status/--selftest) still print to the terminal that launched
    // us, while a plain double-click opens no console window at all.
    attach_console();
    let args = Args::parse();
    let mut cfg = config::load_config();

    let log_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("guard.log")))
        .unwrap_or_else(|| std::path::PathBuf::from("guard.log"));
    let logger = Arc::new(logger::Logger::new(log_path, cfg.max_log_bytes));

    if args.verbose {
        logger.info("verbose mode on");
    }
    if args.dry_run {
        cfg.dry_run = true;
        logger.info("dry-run override -> true");
    }
    // --status is read-only in every combination, including --status --once
    // (P-05).
    if args.status {
        cfg.dry_run = true;
        logger.info("status mode -> dry-run (read-only)");
    }
    if args.allow_foreground {
        cfg.allow_foreground = true;
        logger.info("allow-foreground override -> true");
    }
    if let Some(secs) = args.interval {
        cfg.interval_secs = secs;
        logger.info(&format!("interval override -> {}s", secs));
    }
    if let Some(mb) = args.target {
        cfg.target_working_set_mb = mb;
        logger.info(&format!("target override -> {}MB", mb));
    }

    logger.info("ChromiumMemGuard starting");
    logger.info(&format!(
        "config: min_ws={}MB target={}MB protect_foreground={} interval={}s dry_run={}",
        cfg.min_working_set_mb,
        cfg.target_working_set_mb,
        cfg.protect_foreground,
        cfg.interval_secs,
        cfg.dry_run
    ));

    // `--allow-foreground`, `--interval`, and `--target` are modifiers: on
    // their own they should still open the UI. Headless mode is explicit via
    // --cli, --once, --status, or --dry-run.
    let console_mode = args.cli || args.once || args.status || args.dry_run;

    if args.selftest || (!console_mode && !args.cli) {
        // In --selftest mode the process exits by itself once the page reports.
        gui::run(cfg, logger, args.selftest, args.api_port);
        return;
    }

    run_cli(
        &cfg,
        &logger,
        args.once || args.status,
        cfg.allow_foreground,
    );
    logger.info("ChromiumMemGuard exiting");
}

fn run_cli(cfg: &config::Config, logger: &logger::Logger, once: bool, allow_foreground: bool) {
    loop {
        let report = cycle::run_cycle(cfg, logger, allow_foreground, None);
        if once {
            logger.info(&format!(
                "session freed so far: {:.1} MB",
                report.session_freed_mb
            ));
            break;
        }
        let interval = cfg.interval_secs.max(5);
        std::thread::sleep(Duration::from_secs(interval));
    }
}

/// On Windows, re-attach to the parent process's console. The binary is built
/// with the GUI subsystem (no console window), so a double-click opens nothing;
/// when launched from a terminal this makes stdout/stderr land in that terminal.
#[cfg(windows)]
fn attach_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn GetStdHandle(n_std_handle: u32) -> isize;
    }
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFFFFFF;
    const STD_OUTPUT_HANDLE: u32 = 0xFFFFFFF5; // -11
    const STD_ERROR_HANDLE: u32 = 0xFFFFFFF4; // -12
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return; // no parent console (e.g. double-clicked) -> stay windowless
        }
        // Touch the standard handles after attaching so Rust's lazily-created
        // stdout/stderr pick up the console instead of the invalid defaults.
        let _ = GetStdHandle(STD_OUTPUT_HANDLE);
        let _ = GetStdHandle(STD_ERROR_HANDLE);
    }
}

#[cfg(not(windows))]
fn attach_console() {}
