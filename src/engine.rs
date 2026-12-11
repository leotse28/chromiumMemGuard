// src/engine.rs
// Core engine: enumerate Chromium-family processes, measure working sets,
// and trim the working sets of idle (non-foreground) processes.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};

pub type Handle = *mut c_void;
pub type Bool = i32;

// ---------- kernel32 -----------------------------------------------------

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> Handle;
    fn CloseHandle(h_object: Handle) -> Bool;
    fn SetProcessWorkingSetSize(
        h_process: Handle,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
    ) -> Bool;
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> Handle;
    fn Process32FirstW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> Bool;
    fn Process32NextW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> Bool;
    fn GetLastError() -> u32;
}

// ---------- user32 -------------------------------------------------------

#[link(name = "user32")]
extern "system" {
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(h_wnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
}

// ---------- psapi ---------------------------------------------------------

#[link(name = "psapi")]
extern "system" {
    fn GetProcessMemoryInfo(
        h_process: Handle,
        ppsmem_counter: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> Bool;
    fn EmptyWorkingSet(h_process: Handle) -> Bool;
}

// ---------- constants -----------------------------------------------------

const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
const PROCESS_SET_QUOTA: u32 = 0x0100;
const PROCESS_VM_READ: u32 = 0x0010;
const TH32CS_SNAPPROCESS: u32 = 0x00000002;

// ---------- memory counters ------------------------------------------------

#[repr(C)]
#[derive(Default)]
pub struct ProcessMemoryCounters {
    pub cb: u32,
    pub page_fault_count: u32,
    pub peak_working_set_size: usize,
    pub working_set_size: usize,
    pub quota_peak_paged_pool_usage: usize,
    pub quota_paged_pool_usage: usize,
    pub quota_peak_non_paged_pool_usage: usize,
    pub quota_non_paged_pool_usage: usize,
    pub pagefile_usage: usize,
    pub peak_pagefile_usage: usize,
}

impl ProcessMemoryCounters {
    fn new() -> Self {
        Self {
            cb: size_of::<Self>() as u32,
            ..Default::default()
        }
    }
}

// ---------- process snapshot entry ----------------------------------------

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

impl ProcessEntry32W {
    fn new() -> Self {
        Self {
            dw_size: size_of::<Self>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0; 260],
        }
    }
}

// ---------- public process type ------------------------------------------

pub struct BrowserProcess {
    pub pid: u32,
    pub name: String,
    pub handle: Handle,
    pub working_set: usize,
    /// Private bytes (pagefile usage) reported by the OS.
    pub private_bytes: usize,
    /// Peak working set since the process started.
    pub peak_working_set: usize,
    pub thread_count: u32,
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() {
                CloseHandle(self.handle);
            }
        }
    }
}

impl BrowserProcess {
    pub fn working_set_mb(&self) -> f64 {
        self.working_set as f64 / (1024.0 * 1024.0)
    }
}

// ---------- process name matching -----------------------------------------

/// Executable stems (lowercase, without ".exe") treated as browsers.
///
/// Kept deliberately specific: a short stem such as "uc" would match
/// unrelated programs. Yandex Browser installs vary between `yandex.exe` and
/// `browser.exe`; only the former is listed because `browser.exe` is too
/// generic to match safely.
pub const BROWSER_STEMS: &[&str] = &[
    "chrome",
    "msedge",
    "brave",
    "chromium",
    "opera",
    "vivaldi",
    "arc",
    "yandex",
    "yandexbrowser",
    "ucbrowser",
    "qqbrowser",
    "sogouexplorer",
    "baidubrowser",
    "360se",
    "360chrome",
    "thorium",
    "waterfox",
    "folks",
];

fn is_browser(name_lower_noext: &str) -> bool {
    BROWSER_STEMS.contains(&name_lower_noext)
}

/// Lowercase a name and trim a trailing ".exe" (case-insensitive).
fn normalize_exe_name(raw: &str) -> String {
    let lower = raw.to_lowercase();
    lower
        .strip_suffix(".exe")
        .map(|s| s.to_string())
        .unwrap_or(lower)
}

fn name_from_entry(entry: &ProcessEntry32W) -> String {
    let slice = &entry.sz_exe_file;
    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..len])
}

// ---------- foreground protection -----------------------------------------

pub fn foreground_pid() -> Option<u32> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            None
        } else {
            Some(pid)
        }
    }
}

// ---------- enumeration ---------------------------------------------------

fn invalid_handle(h: Handle) -> bool {
    h.is_null() || h as isize == -1
}

pub fn enumerate_browsers() -> Vec<BrowserProcess> {
    let mut result = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if invalid_handle(snap) {
            return result;
        }
        let mut entry = ProcessEntry32W::new();
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let raw_name = name_from_entry(&entry);
                let norm = normalize_exe_name(&raw_name);
                if is_browser(&norm) {
                    let pid = entry.th32_process_id;
                    let handle = OpenProcess(
                        PROCESS_QUERY_INFORMATION | PROCESS_SET_QUOTA | PROCESS_VM_READ,
                        0,
                        pid,
                    );
                    if !invalid_handle(handle) {
                        let mut counters = ProcessMemoryCounters::new();
                        let ok = GetProcessMemoryInfo(handle, &mut counters, counters.cb) != 0;
                        let (ws, privb, peak) = if ok {
                            (
                                counters.working_set_size,
                                counters.pagefile_usage,
                                counters.peak_working_set_size,
                            )
                        } else {
                            (0, 0, 0)
                        };
                        result.push(BrowserProcess {
                            pid,
                            name: raw_name,
                            handle,
                            working_set: ws,
                            private_bytes: privb,
                            peak_working_set: peak,
                            thread_count: entry.cnt_threads,
                        });
                    }
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    result
}

/// Direct children of `parent` (used to protect Chromium renderer processes,
/// which are separate PIDs from the foreground browser window owner).
pub fn child_pids(parent: u32) -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if invalid_handle(snap) {
            return out;
        }
        let mut entry = ProcessEntry32W::new();
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                if entry.th32_parent_process_id == parent {
                    out.push(entry.th32_process_id);
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out
}

// ---------- measurement / trimming ----------------------------------------

/// Current working set of an already-open process handle, in bytes.
/// `None` means the OS refused to report it (process gone or access denied).
pub fn measure_opt(handle: Handle) -> Option<usize> {
    unsafe {
        let mut counters = ProcessMemoryCounters::new();
        if GetProcessMemoryInfo(handle, &mut counters, counters.cb) != 0 {
            Some(counters.working_set_size)
        } else {
            None
        }
    }
}

/// Same as `measure_opt`, treating a failed query as zero.
pub fn measure(handle: Handle) -> usize {
    measure_opt(handle).unwrap_or(0)
}

/// Outcome of one trim attempt.
pub struct TrimResult {
    pub before: usize,
    /// `None` when the post-trim measurement failed (process exited or the
    /// handle lost access); callers must not read that as "all freed".
    pub after: Option<usize>,
    pub released: usize,
    /// Last Win32 error when both trim calls failed.
    pub error: Option<u32>,
}

/// Ask the OS to evict as many pages as possible from `entry`.
///
/// `SetProcessWorkingSetSize(h, (SIZE_T)-1, (SIZE_T)-1)` is the documented
/// "trim now" form; the old `(target, MAX)` form set a *minimum* working set,
/// which is not the same as an upper bound (P-26).
pub fn trim_process(entry: &BrowserProcess) -> TrimResult {
    let before = measure(entry.handle);
    let mut error = None;
    unsafe {
        let ok_set = SetProcessWorkingSetSize(entry.handle, usize::MAX, usize::MAX);
        let err_set = if ok_set == 0 {
            Some(GetLastError())
        } else {
            None
        };
        let ok_empty = EmptyWorkingSet(entry.handle);
        let err_empty = if ok_empty == 0 {
            Some(GetLastError())
        } else {
            None
        };
        if ok_set == 0 && ok_empty == 0 {
            error = err_empty.or(err_set);
        }
    }
    let after = measure_opt(entry.handle);
    let released = match after {
        Some(a) => before.saturating_sub(a),
        None => 0,
    };
    if released > 0 {
        BYTES_FREED.fetch_add(released as u64, Ordering::Relaxed);
    }
    TrimResult {
        before,
        after,
        released,
        error,
    }
}

/// Bytes freed across the whole session.
pub static BYTES_FREED: AtomicU64 = AtomicU64::new(0);

pub fn freed_bytes() -> u64 {
    BYTES_FREED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_exe_names() {
        assert_eq!(normalize_exe_name("Chrome.EXE"), "chrome");
        assert_eq!(normalize_exe_name("msedge.exe"), "msedge");
        assert_eq!(normalize_exe_name("notepad"), "notepad");
    }

    #[test]
    fn matches_known_browsers() {
        assert!(is_browser("chrome"));
        assert!(is_browser("msedge"));
        assert!(is_browser("ucbrowser"));
        assert!(is_browser("sogouexplorer"));
        assert!(!is_browser("uc"));
        assert!(!is_browser("notepad"));
    }
}
