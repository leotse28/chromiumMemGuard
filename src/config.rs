// src/config.rs
// Minimal configuration. Defaults are safe; a config.json next to the
// executable (or in %APPDATA%) overrides them.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Stop trimming processes whose working set is below this (MB).
    pub min_working_set_mb: u64,
    /// Trim working set down to (at most) this many MB.
    pub target_working_set_mb: u64,
    /// Skip the process that currently owns the foreground window.
    pub protect_foreground: bool,
    /// Seconds between scan rounds (daemon mode).
    pub interval_secs: u64,
    /// If true, only report; never modify.
    pub dry_run: bool,
    /// If true, also trim the foreground (visible) page.
    pub allow_foreground: bool,
    /// Cap log file size in bytes (0 = no cap).
    pub max_log_bytes: u64,
    /// Optional explicit path to the config file.
    pub config_path: Option<String>,
    /// UI language: "zh" or "en".
    pub language: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            min_working_set_mb: 64,
            target_working_set_mb: 16,
            protect_foreground: true,
            interval_secs: 30,
            dry_run: false,
            allow_foreground: false,
            max_log_bytes: 5 * 1024 * 1024,
            config_path: None,
            language: "zh".to_string(),
        }
    }
}

/// Candidate locations, in priority order.
pub fn candidate_paths() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(p) = cfg_path_env() {
        v.push(PathBuf::from(p));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            v.push(dir.join("config.json"));
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        v.push(PathBuf::from(appdata).join("ChromiumMemGuard").join("config.json"));
    }
    v
}

fn cfg_path_env() -> Option<String> {
    std::env::var("CGUARD_CONFIG").ok()
}

/// Where a new config.json would be written: next to the executable, falling
/// back to %APPDATA% when that directory is not writable.
pub fn writable_path() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    if let Some(dir) = exe_dir {
        let _ = std::fs::create_dir_all(&dir);
        let candidate = dir.join("config.json");
        if std::fs::write(&candidate, "probe").is_ok() {
            let _ = std::fs::remove_file(&candidate);
            return candidate;
        }
    }
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    let dir = PathBuf::from(appdata).join("ChromiumMemGuard");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("config.json")
}

/// Load config: first existing candidate wins; otherwise defaults.
pub fn load_config() -> Config {
    for p in candidate_paths() {
        if p.is_file() {
            match std::fs::read_to_string(&p) {
                Ok(s) => match serde_json::from_str(&s) {
                    Ok(c) => return c,
                    Err(e) => eprintln!("config parse error in {:?}: {}", p, e),
                },
                Err(e) => eprintln!("config read error in {:?}: {}", p, e),
            }
        }
    }
    Config::default()
}

/// Persist a config to the first writable location.
pub fn save_config(cfg: &Config) -> std::io::Result<PathBuf> {
    let path = writable_path();
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    std::fs::write(&path, json)?;
    Ok(path)
}
