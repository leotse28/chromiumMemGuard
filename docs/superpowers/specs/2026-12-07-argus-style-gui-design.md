# ChromiumMemGuard — Argus-style GUI design

Date: 2026-12-07
Status: approved (user asked for an Argus-like UI and delegated the decision)

## 1. Goal

Turn the existing CLI-only Chromium working-set trimmer into a desktop app that
looks and feels like the open-source [Argus](https://github.com/Ray-lea/Argus)
task manager, while keeping the exact Win32 trimming engine that is already
verified working.

## 2. What Argus gives us, and what we skip

Argus is a Rust + GPUI-Kit native task manager (memory/CPU/GPU/processes,
rules engine, taskbar monitor, ARM64 installer, privileged service). Its UI
stack is a vendored, patched fork of `gpui-pre` that is not published on
crates.io, so it cannot be reused.

Adopted from Argus (the parts a memory tool actually needs):

- dark, dense, single-window layout: header bar, stat cards, toolbar, data
  table, log tail
- live-updating numbers with a small history chart
- foreground process protection surfaced as a visible row state
- one-click "trim" plus an auto-trim toggle with an interval
- a settings panel for thresholds, persisted to `config.json`

Deliberately not built: CPU/GPU panels, service/startup tabs, taskbar monitor,
rules engine, ARM64 packaging, auto-update, tray. The user asked for the
interface and the function, nothing unnecessary.

## 3. Stack

`tao 0.38` (windowing) + `wry 0.58` (WebView2) with the HTML/CSS/JS embedded at
compile time via `include_str!`. This matches the local `rust-desktop-app`
skill workflow and keeps the binary a single portable EXE.

Rationale for not forking Argus: its `gpui-pre` fork is vendored and patched
(`[patch.crates-io]`), so building it means cloning a large repo, patching a
UI framework, and rewriting every panel — none of which is a memory tool.

## 4. Architecture

```
main.rs     CLI parsing; dispatches to GUI (default) or CLI loop
cycle.rs    scan + trim round, shared by CLI and GUI daemon
engine.rs   unchanged Win32 core (OpenProcess / GetProcessMemoryInfo /
            SetProcessWorkingSetSize / EmptyWorkingSet / foreground pid)
ipc.rs      AppState + command handling; JS <-> Rust bridge
gui.rs      tao event loop, window, wry WebView, timer, script pump
assets/     index.html, style.css, app.js
```

Bridge: JS posts `window.ipc.postMessage(JSON.stringify({id, cmd, args}))`
(wry `with_ipc_handler`). The handler runs on a WebView2 worker thread, so it
never touches the WebView directly; it appends a `window.__CG.onResponse(...)`
snippet to a `Mutex<VecDeque<String>>` queue. The tao event loop drains that
queue on the main thread and calls `webview.evaluate_script`.

Daemon: `ControlFlow::WaitUntil(next_tick)`; on `StartCause::ResumeTimeReached`
run one cycle and push its report to the UI. No extra threads, no
`std::thread::sleep` in the UI path.

## 5. Commands

| cmd | args | returns |
| --- | --- | --- |
| `ping` | — | version, build target |
| `scan` | — | process rows + totals |
| `trim` | `{pids?: u32[], idle?: bool}` | rows before/after, freed MB |
| `status` | — | totals, freed, daemon on, config |
| `config` | — | current config |
| `save_config` | `Config` | ok / error |
| `daemon` | `{on: bool}` | daemon state |
| `log` | — | last log lines |

## 6. UI

Header: title, version, daemon pill, dry-run pill.
Stat cards: browser processes, total working set, private bytes, freed this
session.
Toolbar: Scan, Trim idle, Auto-trim toggle, Dry-run toggle, Settings.
Chart: total working set history (canvas line).
Table: process, PID, working set (with bar), private, peak, threads, state
(Foreground / Eligible / Small / Protected), per-row Trim.
Log tail at the bottom.
Settings drawer: min working set, target, interval, protect foreground,
allow foreground, dry run, log cap; Save persists to `config.json`.

## 7. Verification gates

1. `node --check` on every JS asset.
2. `--selftest` mode: the app runs its own DOM + IPC assertions and reports
   through IPC; the event loop prints the JSON and exits non-zero on failure.
3. `cargo build --release` clean, then a real `--once` trim pass to prove the
   engine still works after the refactor.
4. CDP screenshot of the running window for visual confirmation.

## 8. Known traps applied (from the local rust-desktop-app skill)

- `prefers-reduced-motion` override uses `0s`, never `0.01ms`.
- No `scroll-behavior: smooth` (it swallows programmatic `scrollTop`).
- No hidden-mirror element measuring; all layout reads go through rAF.
- JS globals are declared before the object that references them (TDZ trap).
