// src/config.rs
// Minimal configuration. Defaults are safe; a config.json next to the
// executable (or in %APPDATA%) overrides them.
//
// The on-disk format is camelCase (matching the web UI). Old snake_case
// files are still accepted through per-field aliases.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    /// Stop trimming processes whose working set is below this (MB).
    #[serde(alias = "min_working_set_mb")]
    pub min_working_set_mb: u64,
    /// Soft goal for the post-trim working set (MB). The OS decides how many
    /// pages can actually be evicted; this value is used for planning/logging.
    #[serde(alias = "target_working_set_mb")]
    pub target_working_set_mb: u64,
    /// Skip the process that currently owns the foreground window.
    #[serde(alias = "protect_foreground")]
    pub protect_foreground: bool,
    /// Seconds between scan rounds (daemon mode).
    #[serde(alias = "interval_secs")]
    pub interval_secs: u64,
    /// If true, only report; never modify.
    #[serde(alias = "dry_run")]
    pub dry_run: bool,
    /// If true, also trim the foreground (visible) page.
    #[serde(alias = "allow_foreground")]
    pub allow_foreground: bool,
    /// Cap log file size in bytes (0 = no cap).
    #[serde(alias = "max_log_bytes")]
    pub max_log_bytes: u64,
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
            language: "zh".to_string(),
        }
    }
}

impl Config {
    /// Reject values that would make trimming unsafe or meaningless.
    pub fn validate(&self) -> Result<(), String> {
        if self.min_working_set_mb == 0 {
            return Err("minWorkingSetMb must be at least 1 MB".into());
        }
        if self.min_working_set_mb > 65536 {
            return Err("minWorkingSetMb must be at most 65536 MB".into());
        }
        if self.target_working_set_mb == 0 {
            return Err("targetWorkingSetMb must be at least 1 MB".into());
        }
        if self.target_working_set_mb > 65536 {
            return Err("targetWorkingSetMb must be at most 65536 MB".into());
        }
        if self.interval_secs < 5 {
            return Err("intervalSecs must be at least 5 seconds".into());
        }
        if self.interval_secs > 86400 {
            return Err("intervalSecs must be at most 86400 seconds".into());
        }
        if self.max_log_bytes != 0 && self.max_log_bytes < 64 * 1024 {
            return Err("maxLogBytes must be 0 (no cap) or at least 65536 bytes".into());
        }
        if self.max_log_bytes > 1024 * 1024 * 1024 {
            return Err("maxLogBytes must be at most 1 GiB".into());
        }
        if self.language != "zh" && self.language != "en" {
            return Err("language must be \"zh\" or \"en\"".into());
        }
        Ok(())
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
        v.push(
            PathBuf::from(appdata)
                .join("ChromiumMemGuard")
                .join("config.json"),
        );
    }
    v
}

fn cfg_path_env() -> Option<String> {
    std::env::var("CGUARD_CONFIG").ok()
}

fn probe_dir(dir: &Path) -> bool {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe = dir.join(format!(".cguard_probe_{}_{}", std::process::id(), nanos));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Where a new config.json would be written: next to the executable, falling
/// back to %APPDATA% when that directory is not writable.
///
/// The probe creates and removes a uniquely named file in the directory; it
/// never touches an existing config.json (P-09).
pub fn writable_path() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    if let Some(dir) = exe_dir {
        let _ = std::fs::create_dir_all(&dir);
        if probe_dir(&dir) {
            return dir.join("config.json");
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
                Ok(s) => {
                    // Tolerate a UTF-8 BOM written by some editors/PowerShell.
                    let s = s.trim_start_matches('\u{feff}');
                    match serde_json::from_str::<Config>(s) {
                        Ok(c) => match c.validate() {
                            Ok(()) => return c,
                            Err(e) => eprintln!("config invalid in {:?}: {}", p, e),
                        },
                        Err(e) => eprintln!("config parse error in {:?}: {}", p, e),
                    }
                }
                Err(e) => eprintln!("config read error in {:?}: {}", p, e),
            }
        }
    }
    Config::default()
}

/// Persist a config to the first writable location.
pub fn save_config(cfg: &Config) -> std::io::Result<PathBuf> {
    cfg.validate()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let path = writable_path();
    let json =
        serde_json::to_string_pretty(cfg).map_err(|e| std::io::Error::other(e.to_string()))?;
    std::fs::write(&path, json)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_camel_case() {
        let v = serde_json::to_value(Config::default()).unwrap();
        assert!(v.get("minWorkingSetMb").is_some());
        assert!(v.get("targetWorkingSetMb").is_some());
        assert!(v.get("protectForeground").is_some());
        assert!(v.get("intervalSecs").is_some());
        assert!(v.get("dryRun").is_some());
        assert!(v.get("allowForeground").is_some());
        assert!(v.get("maxLogBytes").is_some());
        assert!(v.get("min_working_set_mb").is_none());
    }

    #[test]
    fn accepts_legacy_snake_case() {
        let c: Config = serde_json::from_str(
            r#"{"min_working_set_mb":32,"target_working_set_mb":8,"interval_secs":60,"dry_run":true}"#,
        )
        .unwrap();
        assert_eq!(c.min_working_set_mb, 32);
        assert_eq!(c.target_working_set_mb, 8);
        assert_eq!(c.interval_secs, 60);
        assert!(c.dry_run);
    }

    #[test]
    fn camel_case_roundtrip() {
        let c = Config::default();
        let s = serde_json::to_string(&c).unwrap();
        let d: Config = serde_json::from_str(&s).unwrap();
        assert_eq!(d.min_working_set_mb, c.min_working_set_mb);
        assert_eq!(d.target_working_set_mb, c.target_working_set_mb);
        assert_eq!(d.language, c.language);
    }

    #[test]
    fn validation_rejects_unsafe_values() {
        assert!(Config {
            min_working_set_mb: 0,
            ..Config::default()
        }
        .validate()
        .is_err());
        assert!(Config {
            target_working_set_mb: 0,
            ..Config::default()
        }
        .validate()
        .is_err());
        assert!(Config {
            interval_secs: 1,
            ..Config::default()
        }
        .validate()
        .is_err());
        assert!(Config {
            max_log_bytes: 1024,
            ..Config::default()
        }
        .validate()
        .is_err());
        assert!(Config {
            language: "fr".into(),
            ..Config::default()
        }
        .validate()
        .is_err());
        assert!(Config::default().validate().is_ok());
    }
}
