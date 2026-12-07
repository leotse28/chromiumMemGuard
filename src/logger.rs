// src/logger.rs
// Tiny rotating-ish logger. Writes timestamped lines to a log file and
// mirrors them to stderr, and keeps a short in-memory tail that the GUI
// reads for its log panel. Simple size cap: when exceeded, the file is
// truncated from the front (acceptable for a lightweight tool).

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const TAIL_LINES: usize = 400;

pub struct Logger {
    file: Mutex<Option<File>>,
    path: PathBuf,
    max_bytes: u64,
    written: Mutex<u64>,
    tail: Mutex<VecDeque<String>>,
}

impl Logger {
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        Self {
            file: Mutex::new(file),
            path,
            max_bytes,
            written: Mutex::new(0),
            tail: Mutex::new(VecDeque::new()),
        }
    }

    fn maybe_rotate(&self, extra: usize) {
        let mut w = self.written.lock().unwrap();
        if self.max_bytes > 0 && *w + extra as u64 > self.max_bytes {
            let _ = std::mem::replace(&mut *w, 0u64);
            if let Ok(mut f) = File::create(&self.path) {
                let data = std::fs::read(&self.path).unwrap_or_default();
                let keep = (data.len() / 2).max(64 * 1024);
                let start = data.len().saturating_sub(keep);
                let _ = f.write_all(&data[start..]);
            }
        }
    }

    pub fn log(&self, msg: &str) {
        let line = format!("[{}] {}", now_stamp(), msg);
        {
            let mut guard = self.file.lock().unwrap();
            if let Some(f) = guard.as_mut() {
                let _ = f.write_all(line.as_bytes());
                let _ = f.write_all(b"\n");
                let _ = f.flush();
            }
        }
        {
            let mut w = self.written.lock().unwrap();
            *w += line.len() as u64;
        }
        {
            let mut t = self.tail.lock().unwrap();
            t.push_back(line.clone());
            while t.len() > TAIL_LINES {
                t.pop_front();
            }
        }
        self.maybe_rotate(line.len());
        eprintln!("{}", line);
    }

    pub fn info(&self, msg: &str) {
        self.log(msg)
    }

    /// Most recent lines, oldest first.
    pub fn tail(&self, n: usize) -> Vec<String> {
        let t = self.tail.lock().unwrap();
        t.iter().rev().take(n).rev().cloned().collect()
    }

    /// Clear the in-memory tail (used by the GUI "clear log" action).
    pub fn clear(&self) {
        let mut t = self.tail.lock().unwrap();
        t.clear();
    }
}

fn now_stamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let s = secs % 86400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}
