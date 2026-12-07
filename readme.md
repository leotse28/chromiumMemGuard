# ChromiumMemGuard

A Windows desktop app that lowers the working-set memory of idle Chromium-family
browsers (Chrome, Edge, Brave, Chromium, Opera, Vivaldi, Arc, Yandex, QQ Browser,
Sogou, Baidu, Thorium, Waterfox, Folks).

It enumerates browser processes, measures each one's working set, and calls
`SetProcessWorkingSetSize` + `EmptyWorkingSet` (`psapi.dll`) to evict idle pages.
The process that owns the foreground window is skipped by default, so the page you
are looking at stays responsive.

The UI is a native window (tao + WebView2) with the HTML/CSS/JS embedded at
compile time, so the deliverable is one portable `.exe`.

## Build

The toolchain lives at `%USERPROFILE%\.cargo\bin` (stable 1.100.1, MSVC linker).
From this directory:

```powershell
cargo build --release
```

Output: `target\release\chromium-mem-guard.exe`.

## Run

```powershell
target\release\chromium-mem-guard.exe                # open the desktop UI
target\release\chromium-mem-guard.exe --once        # console: one scan/trim pass
target\release\chromium-mem-guard.exe --status      # console: report only
target\release\chromium-mem-guard.exe --once --dry-run
target\release\chromium-mem-guard.exe --selftest     # UI self test, exits 0/1
```

Any console flag (`--once`, `--status`, `--dry-run`, `--allow-foreground`,
`--interval`, `--target`, `-v`) switches the program into headless mode; `--cli`
forces it, `--gui` forces the window.

### UI

- **Stat cards**: browser process count, total working set, private bytes, bytes
  freed this session.
- **Chart**: total working set history, redrawn on every round.
- **Table**: process, PID, working set (with relative bar), private bytes, peak,
  thread count, state (`foreground` / `idle candidate` / `below minimum` /
  `trimmed N MB`), and a per-row **Trim** button.
- **Toolbar**: Scan, Trim idle, Start/Stop auto-trim, Dry-run toggle, Settings.
- **Settings drawer**: minimum working set, target working set, scan interval,
  protect foreground, allow foreground, dry run. Save writes `config.json`.
- **Log tail**: the last 200 engine lines, mirrored from `guard.log`.

## System tray

Closing the window (X) does **not** quit the app. It shows a confirm dialog
("确定要退出 ChromiumMemGuard 吗？" / "Quit ChromiumMemGuard?", matching the UI
language):

- **Yes** — really quit.
- **No** — hide the window to the system tray; the guard keeps running.

While hidden, the app stays in the notification area with the same icon as the
program (a blue rounded square with three white memory bars). Clicking the tray
icon opens a small menu:

- **显示主窗口 / Show window** — bring the window back.
- **退出 / Quit** — really exit.

A single click never quits the app by accident; only the explicit **退出 / Quit**
menu item does. The window stays responsive while the menu is open.

## Local HTTP API

The GUI also exposes a small HTTP API on `127.0.0.1` so scripts (or an AI agent)
can drive and inspect the app without touching the window. It is enabled by
default and binds to `127.0.0.1:8787` (walking forward up to 20 ports if taken,
then an OS-chosen port). The bound address is written to `api.txt` next to the
executable.

| method | path | purpose |
|--------|------|---------|
| GET | `/api/ping` | `{addr, api, name, version}` |
| GET | `/api/status` | current guard status |
| GET | `/api/config` | current config |
| GET | `/api/log` | recent log lines |
| GET | `/api/dom` | page DOM snapshot |
| GET | `/api/help` | endpoint help |
| POST | `/api/cmd/<name>` | run a UI command (`scan`, `trim`, `daemon`, `save_config`, `clear_log`, …) |
| POST | `/api/call` | `{"script": "..."}` → evaluate JS in the page and return the value |

Override the port with `--api-port <port>`.

## Command-line flags

| flag | meaning |
|------|---------|
| `--gui` | open the desktop UI (the default with no other flag) |
| `--cli` | stay in the console |
| `--selftest` | run the UI self test and exit |
| `--once` | single scan/trim pass, then exit |
| `--status` | report current working sets, no modification |
| `--dry-run` | log planned trims only |
| `--allow-foreground` | also trim the foreground process |
| `--interval <secs>` | override the scan interval (min 5s) |
| `--target <MB>` | override per-process target working set |
| `--api-port <port>` | override the HTTP API port (default 8787) |
| `-v` / `--verbose` | extra logging |

## Configuration

`config.json` is read from the first existing location:

1. `%CGUARD_CONFIG%`
2. a `config.json` next to the executable
3. `%APPDATA%\ChromiumMemGuard\config.json`

All keys are optional; defaults:

```json
{
  "min_working_set_mb": 64,
  "target_working_set_mb": 16,
  "protect_foreground": true,
  "interval_secs": 30,
  "dry_run": false,
  "allow_foreground": false,
  "max_log_bytes": 5242880
}
```

`min_working_set_mb` keeps small helper processes untouched.

## Logging

`guard.log` is written next to the executable (or in the current directory when
that path is read-only) and mirrored to stderr. The UI shows the tail of it.

## Layout

```
src/main.rs     entry point: CLI parsing, GUI/CLI dispatch
src/gui.rs      tao window + wry WebView2, event loop, auto-trim timer, tray events
src/tray.rs     system tray (raw Win32): icon, close-to-tray, context menu
src/api.rs      local HTTP API for scripts / agents
src/ipc.rs      JS <-> Rust command bridge, page-eval, shared app state
src/cycle.rs    one scan/trim round, shared by console and UI
src/engine.rs   Win32 core: enumeration, measurement, trimming
src/config.rs   config.json loading and saving
src/logger.rs   file/stderr logger with an in-memory tail
assets/         index.html, style.css, app.js (embedded at build time)
scripts/        gen_icon.js (regenerates assets/icon.ico)
```

## Notes

- Trimming evicts working-set pages; the OS may re-fault them later. Effects
  show up as lower memory/commit size in Task Manager.
- Some browser helper processes are protected and are simply skipped.
- Admin rights are needed to touch protected processes.
- On exit a benign `Failed to unregister class Chrome_WidgetWin_0` message may
  appear in stderr; the exit code stays 0.
