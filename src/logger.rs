// src/logger.rs
// Tiny rotating logger. Writes timestamped lines to a log file, mirrors them
// to stderr, and keeps a short in-memory tail that the GUI reads.
//
// Rotation keeps the second half of the file (at least 64 KiB) and is done
// under the same lock as writes, so a rotating logger never truncates the
// history it is about to preserve (P-08).

use crate::util;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const TAIL_LINES: usize = 400;
const MIN_KEEP: usize = 64 * 1024;

struct FileState {
    file: Option<File>,
    written: u64,
}

pub struct Logger {
    state: Mutex<FileState>,
    path: PathBuf,
    max_bytes: AtomicU64,
    tail: Mutex<VecDeque<String>>,
}

impl Logger {
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        let (path, file, written) = open_log(path);
        Self {
            state: Mutex::new(FileState { file, written }),
            path,
            max_bytes: AtomicU64::new(max_bytes),
            tail: Mutex::new(VecDeque::new()),
        }
    }

    /// Read the old file first, then keep its tail. Must be called with the
    /// state lock held so no writer can append between read and rewrite.
    fn rotate_locked(&self, st: &mut FileState) {
        // Read only the tail we intend to keep instead of loading the whole
        // file. maxLogBytes may be as large as 1 GiB, and rotation must not
        // allocate that much memory (S10).
        let len = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if len == 0 {
            st.written = 0;
            return;
        }
        let keep = (len / 2).max(MIN_KEEP as u64).min(len);
        let start = len - keep;
        let mut kept = Vec::new();
        if let Ok(mut f) = File::open(&self.path) {
            if f.seek(SeekFrom::Start(start)).is_ok() {
                let _ = f.read_to_end(&mut kept);
            }
        }
        if kept.is_empty() {
            // Could not read the old file; keep accounting for its size.
            st.written = len;
            return;
        }
        // Start at a line boundary when possible.
        if let Some(pos) = kept.iter().position(|&b| b == b'\n') {
            kept.drain(..=pos);
        }
        match File::create(&self.path) {
            Ok(mut f) => {
                let _ = f.write_all(&kept);
                let _ = f.flush();
                st.file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)
                    .ok();
                st.written = kept.len() as u64;
            }
            Err(_) => {
                // Keep accounting for the existing file if rewriting failed.
                st.written = len;
            }
        }
    }

    /// Apply a new cap without restarting the process (settings drawer).
    pub fn set_max_bytes(&self, max_bytes: u64) {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
    }

    pub fn log(&self, msg: &str) {
        let line = format!("[{}] {}", now_stamp(), msg);
        {
            let mut st = util::lock(&self.state);
            let max_bytes = self.max_bytes.load(Ordering::Relaxed);
            if max_bytes > 0 && st.written > 0 && st.written + line.len() as u64 + 1 > max_bytes {
                self.rotate_locked(&mut st);
            }
            if let Some(f) = st.file.as_mut() {
                if f.write_all(line.as_bytes()).is_ok() && f.write_all(b"\n").is_ok() {
                    let _ = f.flush();
                    st.written += line.len() as u64 + 1;
                }
            }
        }
        {
            let mut t = util::lock(&self.tail);
            t.push_back(line.clone());
            while t.len() > TAIL_LINES {
                t.pop_front();
            }
        }
        eprintln!("{}", line);
    }

    pub fn info(&self, msg: &str) {
        self.log(msg)
    }

    /// Most recent lines, oldest first.
    pub fn tail(&self, n: usize) -> Vec<String> {
        let t = util::lock(&self.tail);
        t.iter().rev().take(n).rev().cloned().collect()
    }

    /// Clear the in-memory tail and truncate the log file (user action).
    pub fn clear(&self) {
        {
            let mut t = util::lock(&self.tail);
            t.clear();
        }
        let mut st = util::lock(&self.state);
        if File::create(&self.path).is_ok() {
            st.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
            st.written = 0;
        }
    }
}

/// Open `path`; if its directory is not writable, fall back to `guard.log`
/// in the current directory (P-25).
fn open_log(path: PathBuf) -> (PathBuf, Option<File>, u64) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(&path) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        return (path, Some(f), len);
    }
    let fallback = PathBuf::from("guard.log");
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(&fallback) {
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        return (fallback, Some(f), len);
    }
    (path, None, 0)
}

#[cfg(windows)]
#[repr(C)]
struct WinSystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lp_system_time: *mut WinSystemTime);
}

#[cfg(windows)]
fn now_stamp() -> String {
    let mut st = WinSystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}:{:02}", st.hour, st.minute, st.second)
}

#[cfg(not(windows))]
fn now_stamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let s = secs % 86400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "cguard_log_{}_{}_{}.log",
            tag,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn rotation_keeps_the_tail() {
        let path = temp_path("rotate");
        let logger = Logger::new(path.clone(), 512);
        for i in 0..200 {
            logger.log(&format!(
                "line {i} --------------------------------------------------"
            ));
        }
        let data = std::fs::read_to_string(&path).unwrap();
        assert!(!data.is_empty(), "rotated log must not be empty");
        assert!(data.contains("line 199"), "last line must survive rotation");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn clear_truncates_file_and_tail() {
        let path = temp_path("clear");
        let logger = Logger::new(path.clone(), 0);
        logger.log("hello");
        assert!(!logger.tail(10).is_empty());
        logger.clear();
        assert!(logger.tail(10).is_empty());
        assert_eq!(std::fs::metadata(&path).map(|m| m.len()).unwrap_or(1), 0);
        let _ = std::fs::remove_file(&path);
    }
}
