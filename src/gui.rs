// src/gui.rs
// Native window shell: tao window + wry WebView2 hosting the embedded UI.
// The event loop also drives the auto-trim timer and pumps JS snippets back
// into the page (IPC responses and daemon ticks).

use crate::api;
use crate::config::Config;
use crate::ipc::{self, AppState, Pending};
use crate::logger::Logger;
use crate::tray;
use crate::util;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::WindowExtWindows;
use tao::window::{Icon, WindowBuilder};
use wry::WebViewBuilder;

/// True while the close-button confirm dialog is up, so a second X click
/// cannot open a second dialog (and a second thread) on top of it.
static CLOSE_DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

enum LoopEvent {
    /// Timer tick: drain queued JS and advance the auto-trim timer.
    Tick,
    /// The close-button confirm dialog answered: true = quit, false = hide.
    CloseResult(bool),
    /// A tray icon click: show the context menu on the main thread.
    ShowMenu,
}

/// Build the single-page UI by inlining the CSS and JS assets.
fn build_html() -> String {
    let html = include_str!("../assets/index.html");
    let css = include_str!("../assets/style.css");
    let js = include_str!("../assets/app.js");
    html.replace("__STYLE__", css).replace("__APP_JS__", js)
}

/// Generate the app's icon as 32-bit RGBA (top-down). Shared by the window
/// icon and the tray icon so they are pixel-identical: a blue rounded square
/// with three white bars (a memory-chart motif).
pub(crate) fn app_icon_rgba(s: usize) -> Vec<u8> {
    let mut rgba = vec![0u8; s * s * 4];
    let radius = s as f64 * 0.22;
    for y in 0..s {
        for x in 0..s {
            let cx = (x as f64 + 0.5).clamp(radius, s as f64 - radius);
            let cy = (y as f64 + 0.5).clamp(radius, s as f64 - radius);
            let dx = x as f64 + 0.5 - cx;
            let dy = y as f64 + 0.5 - cy;
            if dx * dx + dy * dy > radius * radius {
                continue;
            }
            let t = (x + y) as f64 / (2.0 * s as f64);
            let idx = (y * s + x) * 4;
            rgba[idx] = (0x2f as f64 + (0x3b - 0x2f) as f64 * t) as u8;
            rgba[idx + 1] = (0x6f as f64 + (0x82 - 0x6f) as f64 * t) as u8;
            rgba[idx + 2] = (0xed as f64 + (0xf6 - 0xed) as f64 * t) as u8;
            rgba[idx + 3] = 0xff;
        }
    }
    let bar_w = (s as f64 * 0.13).round() as usize;
    let gap = (s as f64 * 0.08).round() as usize;
    let total = bar_w * 3 + gap * 2;
    let x0 = ((s - total) as f64 / 2.0).round() as usize;
    let bottom = (s as f64 * 0.78).round() as usize;
    let heights = [0.34, 0.5, 0.42].map(|h| (s as f64 * h).round() as usize);
    for (b, &bh) in heights.iter().enumerate() {
        let bx = x0 + b * (bar_w + gap);
        let by = bottom.saturating_sub(bh);
        for y in by..bottom {
            for x in bx..(bx + bar_w).min(s) {
                let idx = (y * s + x) * 4;
                rgba[idx] = 0xff;
                rgba[idx + 1] = 0xff;
                rgba[idx + 2] = 0xff;
                rgba[idx + 3] = 0xff;
            }
        }
    }
    rgba
}

fn app_icon() -> Option<Icon> {
    Icon::from_rgba(app_icon_rgba(32), 32, 32).ok()
}

/// Run the desktop UI. In `selftest` mode the page runs its own assertions and
/// the process exits with 0/1 as soon as the verdict comes back through IPC.
pub fn run(cfg: Config, logger: Arc<Logger>, selftest: bool, api_port: u16) {
    let started = Instant::now();
    let mut selftest_sent = false;
    let ui_ready = Arc::new(AtomicBool::new(false));
    // Set when we first asked the page whether it was ready. Some WebView2
    // builds never deliver the script callback, so after a few seconds we stop
    // waiting for the answer and just fire the test.
    let mut selftest_probed: Option<Instant> = None;
    let pending: Pending = Arc::new(Mutex::new(VecDeque::new()));
    let state = Arc::new(AppState::new(cfg, pending));

    let event_loop = EventLoopBuilder::with_user_event().build();
    let proxy = event_loop.create_proxy();
    // tao's ControlFlow::WaitUntil does not reliably wake this Windows build
    // (the loop parks after the startup burst and no timer fires), so drive the
    // loop from a timer thread. One second is enough for the IPC queue and the
    // daemon timer (minimum interval is 5 s), and keeps idle wakeups low (P-14).
    std::thread::spawn({
        let proxy = proxy.clone();
        move || loop {
            std::thread::sleep(Duration::from_millis(1000));
            if proxy.send_event(LoopEvent::Tick).is_err() {
                break;
            }
        }
    });

    // Local HTTP API so an agent (or a script) can drive and inspect the app
    // without touching the GUI.
    if api::start(Arc::clone(&state), Arc::clone(&logger), api_port).is_none() {
        logger.info("api: not started (no loopback port available)");
    }

    // The tray callbacks only set flags; turn them into loop events from a
    // timer thread so they reach the main thread. The menu itself is shown on
    // the main thread (TrackPopupMenu must run on the foreground thread).
    std::thread::spawn({
        let proxy = proxy.clone();
        move || loop {
            std::thread::sleep(Duration::from_millis(300));
            if tray::take_menu_click() {
                // A click opens the menu; only an explicit "Quit" really exits.
                if proxy.send_event(LoopEvent::ShowMenu).is_err() {
                    break;
                }
            }
        }
    });
    let builder = WindowBuilder::new()
        .with_title("ChromiumMemGuard")
        .with_inner_size(tao::dpi::LogicalSize::new(1180.0, 780.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(880.0, 560.0))
        .with_resizable(true);
    let window = match builder.with_window_icon(app_icon()).build(&event_loop) {
        Ok(w) => w,
        Err(e) => {
            let msg = format!("Cannot create the main window: {e}");
            logger.info(&msg);
            tray::error_box(&msg);
            return;
        }
    };

    let webview = match WebViewBuilder::new()
        .with_html(build_html())
        .with_background_color((16, 20, 26, 255))
        .with_ipc_handler(ipc::make_handler(Arc::clone(&state), Arc::clone(&logger)))
        .build(&window)
    {
        Ok(w) => w,
        Err(e) => {
            let msg = format!(
                "Cannot create the WebView2 view: {e}\n\nInstall the Microsoft Edge WebView2 Runtime and try again."
            );
            logger.info(&msg);
            tray::error_box(&msg);
            return;
        }
    };

    event_loop.run(move |event, _target, control_flow| {
        match event {
            // Closing the window only hides it: the guard keeps working from
            // the tray, and only the tray menu's Quit really exits.
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                // A synchronous MessageBoxW here would block the main thread
                // that also pumps the WebView2 window, so the window shows
                // "not responding" while the dialog is up. Show it on a helper
                // thread instead and route the answer back through the proxy.
                if CLOSE_DIALOG_OPEN.swap(true, Ordering::SeqCst) {
                    // A dialog is already up; ignore the extra close request.
                } else {
                    let lang = util::lock(&state.config).language.clone();
                    let owner = window.hwnd();
                    let proxy = proxy.clone();
                    std::thread::spawn(move || {
                        let quit = tray::confirm_quit(&lang, owner);
                        CLOSE_DIALOG_OPEN.store(false, Ordering::SeqCst);
                        let _ = proxy.send_event(LoopEvent::CloseResult(quit));
                    });
                }
            }

            // The close-button dialog answered; either really quit or hide.
            Event::UserEvent(LoopEvent::CloseResult(quit)) => {
                if quit {
                    logger.info("quit confirmed from the close button");
                    tray::hide();
                    *control_flow = ControlFlow::Exit;
                } else {
                    window.set_visible(false);
                    logger.info("window hidden to tray; the guard keeps running");
                }
            }

            // A tray click opens the menu on the main thread. TrackPopupMenu
            // runs its own modal loop that keeps pumping the main window, so
            // the UI stays responsive (it does not disable the owner).
            Event::UserEvent(LoopEvent::ShowMenu) => {
                let lang = util::lock(&state.config).language.clone();
                match tray::show_menu(&lang) {
                    tray::MENU_QUIT => {
                        logger.info("quit from the tray menu");
                        tray::hide();
                        *control_flow = ControlFlow::Exit;
                    }
                    tray::MENU_SHOW => {
                        window.set_visible(true);
                        window.set_focus();
                    }
                    _ => {}
                }
            }

            Event::NewEvents(_) | Event::UserEvent(LoopEvent::Tick) => {
                // Shell_NotifyIcon needs a running message pump, so register the
                // tray icon from inside the loop rather than before it starts.
                crate::tray::show_once(window.hwnd());
                wake(
                    &webview,
                    &state,
                    selftest,
                    started,
                    &mut selftest_sent,
                    &mut selftest_probed,
                    &ui_ready,
                );
                if state.tick_due() {
                    state.mark_tick();
                    // Run the round off the UI thread so scanning/trimming
                    // never freezes the window (P-10). The cycle lock keeps it
                    // serialized with IPC scan/trim (P-16).
                    let cfg = util::lock(&state.config).clone();
                    let state_bg = Arc::clone(&state);
                    let logger_bg = Arc::clone(&logger);
                    std::thread::spawn(move || {
                        if let Some(_guard) = util::try_lock(&state_bg.cycle_lock) {
                            let report = crate::cycle::run_cycle(
                                &cfg,
                                &logger_bg,
                                cfg.allow_foreground,
                                None,
                            );
                            *util::lock(&state_bg.last_report) = Some(report.clone());
                            let s = serde_json::to_string(&report).unwrap_or_default();
                            state_bg.push_js(format!("window.__CG && window.__CG.onTick({s});"));
                        } else {
                            logger_bg.info("daemon: previous round still running; skipped");
                        }
                    });
                }
            }

            Event::MainEventsCleared => {
                *control_flow = ControlFlow::Wait;
            }

            _ => {}
        }
    });
}

/// One timer wake-up: run JS queued by the IPC worker thread, then drive the
/// self test. Must be called on the thread that owns the webview.
fn wake(
    webview: &wry::WebView,
    state: &AppState,
    selftest: bool,
    started: Instant,
    selftest_sent: &mut bool,
    probed: &mut Option<Instant>,
    ui_ready: &Arc<AtomicBool>,
) {
    for js in state.take_pending() {
        let _ = webview.evaluate_script(&js);
    }
    if !selftest {
        return;
    }

    if let Some(raw) = util::lock(&state.selftest).take() {
        let ok = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("ok").and_then(|b| b.as_bool()))
            .unwrap_or(false);
        eprintln!("selftest: {raw}");
        // Remove the tray icon before exiting so no ghost icon is left (P-27).
        crate::tray::hide();
        std::process::exit(if ok { 0 } else { 1 });
    }
    if *selftest_sent {
        if started.elapsed() > Duration::from_secs(25) {
            eprintln!("selftest: timed out waiting for the verdict");
            crate::tray::hide();
            std::process::exit(1);
        }
        return;
    }
    if started.elapsed() < Duration::from_millis(900) {
        return;
    }
    let give_up_waiting = match *probed {
        Some(t) => t.elapsed() > Duration::from_secs(4),
        None => false,
    };
    if ui_ready.load(Ordering::Relaxed) || give_up_waiting {
        *selftest_sent = true;
        let _ = webview
            .evaluate_script("window.__CG && window.__CG.selftest && window.__CG.selftest();");
    } else {
        if probed.is_none() {
            *probed = Some(Instant::now());
        }
        let _ = webview.evaluate_script_with_callback(
            "JSON.stringify({ready: typeof window.__CG === 'object' && typeof window.__CG.selftest === 'function'})",
            {
                let flag = Arc::clone(ui_ready);
                move |out: String| {
                    let ready = serde_json::from_str::<serde_json::Value>(&out)
                        .ok()
                        .and_then(|v| v.get("ready").and_then(|b| b.as_bool()))
                        .unwrap_or(false);
                    if ready {
                        flag.store(true, Ordering::Relaxed);
                    }
                }
            },
        );
    }
}
