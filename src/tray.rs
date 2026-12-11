// src/tray.rs
// System tray icon, built directly on the Win32 APIs so the app needs no
// extra crates (the tray-icon crate drags in a GTK version that clashes with
// the one tao already links).
//
// Left click brings the window back; right click opens a context menu with
// "Show" and "Quit", so a single click can never kill the app by accident.
// A message-only
// window receives the notification callbacks. tao's event loop pumps messages
// on the main thread, so those callbacks arrive there; they only set flags,
// which a timer thread turns into loop events.

use crate::util;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Left-click flag, set by the callback, cleared by [`take_left_click`].
/// Any-click flag: set by the callback, cleared by [`take_menu_click`].
/// A click on the tray icon opens the menu; it never quits on its own.
static MENU_CLICK: AtomicU8 = AtomicU8::new(0);
/// The hidden window that owns the notification icon.
static TRAY_HWND: Mutex<isize> = Mutex::new(0);
/// Throttles retries when Explorer is not ready yet or Shell_NotifyIcon fails.
static LAST_ATTEMPT: Mutex<Option<Instant>> = Mutex::new(None);
/// The main window, used as the owner of the tray context menu.
static MAIN_HWND: Mutex<isize> = Mutex::new(0);

#[link(name = "user32")]
extern "system" {
    fn CreateWindowExW(
        dwexstyle: u32,
        lpclassname: *const u16,
        lpszwindowname: *const u16,
        dwstyle: u32,
        x: i32,
        y: i32,
        nwidth: i32,
        nheight: i32,
        hwndparent: isize,
        hmenu: isize,
        hinstance: isize,
        lpparam: *mut std::ffi::c_void,
    ) -> isize;
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn SetWindowLongPtrW(hwnd: isize, nindex: i32, dwnewlong: isize) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn GetModuleHandleW(lpfilename: *const u16) -> isize;
    fn GetLastError() -> u32;
    fn SetLastError(dw_err_code: u32);
    fn MessageBoxW(hwnd: isize, lpctext: *const u16, lpcaption: *const u16, utype: u32) -> i32;
    fn CreateIcon(
        hinstance: isize,
        nwidth: i32,
        nheight: i32,
        cplanes: u32,
        cbitsperpixel: u32,
        pvxormask: *const u8,
        pvandmask: *const u8,
    ) -> isize;
    fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn CreatePopupMenu() -> isize;
    fn AppendMenuW(hmenu: isize, uflags: u32, id: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(
        hmenu: isize,
        uflags: u32,
        x: i32,
        y: i32,
        nreserved: i32,
        hwnd: isize,
        prc: *const std::ffi::c_void,
    ) -> i32;
    fn DestroyMenu(hmenu: isize) -> i32;
    fn GetCursorPos(lp: *mut Point) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dwmessage: u32, lpdata: *mut NOTIFYICONDATAW) -> i32;
}

const NIM_ADD: u32 = 0x00000000;
const NIM_DELETE: u32 = 0x00000002;
const NIF_ICON: u32 = 0x00000002;
const NIF_MESSAGE: u32 = 0x00000001;
const NIF_TIP: u32 = 0x00000004;
const WM_APP: u32 = 0x8000;
const CALLBACK_MSG: u32 = WM_APP + 7;
const WM_LBUTTONUP: u32 = 0x0202;
const GWLP_WNDPROC: i32 = -4;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_CONTEXTMENU: u32 = 0x007B;
const WM_NULL: u32 = 0x0000;
const WM_GETICON: u32 = 0x007F;
const ICON_SMALL: usize = 0;
const WS_EX_TOOLWINDOW: u32 = 0x00000080;
const HWND_MESSAGE: isize = -3;
const MB_YESNO: u32 = 0x00000004;
const MB_ICONQUESTION: u32 = 0x00000020;
const IDYES: i32 = 6;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_RETURNCMD: u32 = 0x0100;
const MF_STRING: u32 = 0x0000;
/// Menu command ids returned by [`show_menu`].
pub const MENU_SHOW: i32 = 1;
pub const MENU_QUIT: i32 = 2;

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[allow(clippy::upper_case_acronyms)]
#[repr(C)]
struct NOTIFYICONDATAW {
    cb_size: u32,
    hwnd: isize,
    uid: u32,
    uflags: u32,
    ucallback_message: u32,
    hicon: isize,
    sz_tip: [u16; 128],
}

/// Read-and-clear the tray-menu flag.
pub fn take_menu_click() -> bool {
    MENU_CLICK.swap(0, Ordering::Relaxed) == 1
}

/// Show the tray context menu and return the chosen command id, or 0 if the
/// user dismissed it. Called from the timer thread so the main thread keeps
/// pumping (TrackPopupMenu runs its own modal loop).
pub fn show_menu(lang: &str) -> i32 {
    let tray_hwnd = *util::lock(&TRAY_HWND);
    let owner = *util::lock(&MAIN_HWND);
    if tray_hwnd == 0 || owner == 0 {
        return 0;
    }
    let (show_txt, quit_txt) = if lang == "zh" {
        (wide("显示主窗口"), wide("退出"))
    } else {
        (wide("Show window"), wide("Quit"))
    };
    unsafe {
        let menu = CreatePopupMenu();
        if menu == 0 {
            return 0;
        }
        AppendMenuW(menu, MF_STRING, MENU_SHOW as usize, show_txt.as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_QUIT as usize, quit_txt.as_ptr());
        let mut pt = Point { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        // The menu must be owned by a foreground window so it dismisses when
        SetForegroundWindow(owner);
        // the user clicks outside. The main window is a real window (it may be
        // hidden in the tray, which is fine).
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            owner,
            std::ptr::null(),
        );
        PostMessageW(owner, WM_NULL, 0, 0);
        DestroyMenu(menu);
        cmd as i32
    }
}

/// Register the notification icon once, on the main thread.
///
/// Uses a message-only window with the system "Static" class, so no window
/// class has to be registered (RegisterClassW is finicky here).
pub fn show_once(main_hwnd: isize) {
    if *util::lock(&TRAY_HWND) != 0 {
        return;
    }
    {
        let mut last = util::lock(&LAST_ATTEMPT);
        if let Some(t) = *last {
            if t.elapsed() < Duration::from_secs(5) {
                return;
            }
        }
        *last = Some(Instant::now());
    }
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let title = wide("ChromiumMemGuardTray");
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            wide("Static").as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            0,
            hinst,
            std::ptr::null_mut(),
        );
        if hwnd == 0 {
            eprintln!("tray: CreateWindowExW failed, error={}", GetLastError());
            return;
        }
        // The system "Static" class has its own window proc, so subclass
        // the window to route the tray callback message to window_proc.
        SetLastError(0);
        let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, window_proc as *const () as isize);
        if prev == 0 && GetLastError() != 0 {
            eprintln!("tray: SetWindowLongPtrW failed, error={}", GetLastError());
            let _ = DestroyWindow(hwnd);
            return;
        }
        *util::lock(&MAIN_HWND) = main_hwnd;
        // Use the window's real icon so the tray shows exactly the same
        // picture as the program. tao set it via WM_SETICON(ICON_SMALL),
        // so WM_GETICON returns that exact HICON (owned by the window,
        // which lives for the whole process).
        let icon = SendMessageW(main_hwnd, WM_GETICON, ICON_SMALL, 0);
        let icon = if icon != 0 {
            icon
        } else {
            // Fallback (should not normally happen): build in memory.
            let (xor_mask, and_mask) = build_icon();
            let _ = GetLastError(); // flush any stale error code
            let c = CreateIcon(hinst, 32, 32, 1, 32, xor_mask.as_ptr(), and_mask.as_ptr());
            if c == 0 {
                eprintln!("tray: CreateIcon failed, error={}", GetLastError());
                let _ = DestroyWindow(hwnd);
                return;
            }
            c
        };
        let mut nid = empty_nid();
        nid.hwnd = hwnd;
        nid.uid = 1;
        nid.uflags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.ucallback_message = CALLBACK_MSG;
        nid.hicon = icon;
        let tipw = wide("ChromiumMemGuard - running in tray");
        let n = tipw.len().min(127);
        nid.sz_tip[..n].copy_from_slice(&tipw[..n]);
        if Shell_NotifyIconW(NIM_ADD, &mut nid) == 0 {
            eprintln!("tray: Shell_NotifyIcon failed, error={}", GetLastError());
            let _ = DestroyWindow(hwnd);
            *util::lock(&TRAY_HWND) = 0;
        } else {
            *util::lock(&TRAY_HWND) = hwnd;
            eprintln!("tray: icon registered");
        }
    }
}
/// Remove the notification icon. Called on exit.
pub fn hide() {
    let hwnd = *util::lock(&TRAY_HWND);
    if hwnd == 0 {
        return;
    }
    unsafe {
        let mut nid = empty_nid();
        nid.hwnd = hwnd;
        nid.uid = 1;
        Shell_NotifyIconW(NIM_DELETE, &mut nid);
        let _ = DestroyWindow(hwnd);
    }
    *util::lock(&TRAY_HWND) = 0;
}

/// A zeroed notification-icon descriptor (V1 layout: 296 bytes on x64).
fn empty_nid() -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cb_size: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hwnd: 0,
        uid: 0,
        uflags: 0,
        ucallback_message: 0,
        hicon: 0,
        sz_tip: [0u16; 128],
    }
}

/// Window procedure for the message-only tray window.
extern "system" fn window_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    if msg == CALLBACK_MSG {
        let ev = lparam as u32;
        // Any click on the tray icon opens the menu with "Show window" and
        // "Quit". It never quits on its own, so a stray click is harmless.
        if ev == WM_LBUTTONUP
            || ev == WM_LBUTTONDBLCLK
            || ev == WM_RBUTTONUP
            || ev == WM_CONTEXTMENU
        {
            MENU_CLICK.store(1, Ordering::Relaxed);
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Encode a UTF-8 string as a NUL-terminated UTF-16 slice.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Ask the user whether to really quit. Returns true when they say yes.
/// `lang` is the UI language ("zh" or "en") so the dialog matches the app;
/// `owner` is the main window handle so the dialog stays on top of it.
pub fn confirm_quit(lang: &str, owner: isize) -> bool {
    let text = if lang == "zh" {
        wide("确定要退出 ChromiumMemGuard 吗？\n\n选择“否”将最小化到托盘继续运行。")
    } else {
        wide("Quit ChromiumMemGuard?\n\nNo = keep running in the tray.")
    };
    let caption = wide("ChromiumMemGuard");
    unsafe {
        MessageBoxW(
            owner,
            text.as_ptr(),
            caption.as_ptr(),
            MB_YESNO | MB_ICONQUESTION,
        ) == IDYES
    }
}

/// Show a blocking error dialog. Used when the window or WebView cannot be
/// created, so a GUI-subsystem launch does not fail silently (P-19).
pub fn error_box(text: &str) {
    let msg = wide(text);
    let caption = wide("ChromiumMemGuard");
    unsafe {
        MessageBoxW(0, msg.as_ptr(), caption.as_ptr(), 0x00000010); // MB_ICONERROR
    }
}
/// Build the tray icon: the same 32x32 image as the window icon, converted
/// to the BGRA bottom-up layout that CreateIcon expects for 32bpp.
fn build_icon() -> (Vec<u8>, Vec<u8>) {
    let s = 32usize;
    let rgba = crate::gui::app_icon_rgba(s);
    let mut xor_mask = vec![0u8; s * s * 4];
    for row in 0..s {
        for col in 0..s {
            let src = (row * s + col) * 4;
            let dst = ((s - 1 - row) * s + col) * 4;
            // CreateIcon reads the 32bpp XOR mask as RGBA on this build, so
            // keep the source order (no R/B swap) and only flip vertically.
            xor_mask[dst] = rgba[src];
            xor_mask[dst + 1] = rgba[src + 1];
            xor_mask[dst + 2] = rgba[src + 2];
            xor_mask[dst + 3] = rgba[src + 3];
        }
    }
    // AND mask rows are padded to a DWORD; all zeros lets the alpha channel
    // in the XOR mask handle transparency for a 32bpp icon.
    let and_mask = vec![0u8; s * 4];
    (xor_mask, and_mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_data_uses_v1_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<NOTIFYICONDATAW>(), 296);
        assert_eq!(
            empty_nid().cb_size as usize,
            std::mem::size_of::<NOTIFYICONDATAW>()
        );
    }
}
