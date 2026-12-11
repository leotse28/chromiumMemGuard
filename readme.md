# ChromiumMemGuard

A Windows desktop app that lowers the working-set memory of idle Chromium-family
browsers (Chrome, Edge, Brave, Chromium, Opera, Vivaldi, Arc, Yandex, UC Browser,
QQ Browser, Sogou Explorer, Baidu, 360, Thorium, Waterfox, Folks).

It enumerates browser processes, measures each one's working set, and calls
`SetProcessWorkingSetSize` + `EmptyWorkingSet` (`psapi.dll`) to evict idle pages.
The process that owns the foreground window and its direct browser child
processes (including the active renderer) are skipped by default, so the page you
are looking at stays responsive.

The UI is a native window (tao + WebView2) with the HTML/CSS/JS embedded at
compile time, so the deliverable is one portable `.exe`.

**Version: 0.2.1**

## What's new in 0.2.1

- **File icon and version metadata now appear in Explorer.** `build.rs` embeds
  `assets/icon.ico` through `winres`; on GNU/MinGW targets it also links
  `resource.o` directly, because GNU linkers drop a static resource library with
  no exported symbols. The exe reports `ChromiumMemGuard` / `0.2.1`.
- **Config is validated on load.** Invalid values are logged and skipped; the
  loader falls through to the next candidate or defaults instead of using a
  broken config.
- **`--allow-foreground` now applies to the GUI.** `--allow-foreground`,
  `--interval`, and `--target` modify settings but no longer force headless
  mode on their own; use `--once`, `--status`, `--dry-run`, or `--cli` for
  console mode.
- **Poisoned locks recover.** A panicked guard no longer disables the daemon
  cycle or the IPC guard permanently.
- **Log size changes take effect immediately.** Saving settings updates the
  logger limit; rotation reads only the file tail instead of loading the whole
  log into memory.
- **Tray registration retries.** A failed `Shell_NotifyIcon` is retried after
  5 seconds instead of being attempted once.
- **Reports are deduplicated by sequence.** `RoundReport.seq` prevents two
  reports produced in the same second from being treated as one.
- **Target working set is described as a soft goal.** The OS decides how much
  can actually be evicted; the UI no longer implies the process is forced to
  the target value.
- **Builds stay inside the project.** `target/` is fixed by
  `.cargo/config.toml`, and `rust-toolchain.toml` pins the MSVC host toolchain
  so the release build is reproducible on any machine.

## Build

Prerequisites:

- Rust stable with the MSVC host toolchain (`rust-toolchain.toml` pins
  `stable-x86_64-pc-windows-msvc`).
- Visual Studio Build Tools with the "Desktop development with C++" workload
  (the MSVC linker and the C runtime).
- Microsoft Edge WebView2 Runtime (installed on Windows 10/11 by default).

From this directory:

```powershell
cargo build --release --offline
```

Output: `target\release\chromium-mem-guard.exe` (debug:
`target\debug\chromium-mem-guard.exe`). The exe is self-contained:
WebView2Loader is linked statically, so no companion DLL is needed.

`.cargo/config.toml` keeps all build output under `target\` inside the project.

## Run

```powershell
target\release\chromium-mem-guard.exe                # open the desktop UI
target\release\chromium-mem-guard.exe --once        # console: one scan/trim pass
target\release\chromium-mem-guard.exe --status      # console: report only
target\release\chromium-mem-guard.exe --once --dry-run
target\release\chromium-mem-guard.exe --selftest     # UI self test, exits 0/1
```

`--once`, `--status`, `--dry-run`, and `--cli` switch the program into
headless mode; `--gui` forces the window. `--allow-foreground`, `--interval`,
and `--target` modify settings but do not switch modes on their own. `-v` only
adds logging and does not switch modes.

### UI

- **Stat cards**: browser process count, total working set, private bytes, bytes
  freed this session.
- **Chart**: total working set history, redrawn on every round.
- **Table**: process, PID, working set (with relative bar), private bytes, peak,
  thread count, state (`foreground` / `protected` / `idle candidate` /
  `below minimum` / `trimmed N MB`), and a per-row **Trim** button. Peak and
  Threads are sortable.
- **Toolbar**: Scan, Trim idle, Start/Stop auto-trim, Settings.
- **Settings drawer**: minimum working set, target working set, scan interval,
  protect foreground, allow foreground. Save merges the submitted fields into
  the current `config.json`, so fields not shown in the drawer keep their values.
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
then an OS-chosen port). The bound address and a per-start token are written to
`api.txt` next to the executable (or the current directory if that path is
read-only):

```json
{ "addr": "http://127.0.0.1:8787", "token": "<random per start>" }
```

Every endpoint except `/api/help` and `/api/ping` requires the token in an
`X-Auth-Token` header (or `?token=`). The server also rejects non-loopback
`Host` headers and cross-origin `Origin` headers, and POST bodies must use
`Content-Type: application/json`. Responses are `{"ok":true,"data":...}` or
`{"ok":false,"error":"..."}`.

| method | path | purpose |
|--------|------|---------|
| GET | `/api/ping` | `{ok, data:{addr, api, name, version}}` (no token) |
| GET | `/api/status` | current guard status |
| GET | `/api/config` | current config |
| GET | `/api/log` | recent log lines |
| GET | `/api/dom` | page DOM snapshot |
| GET | `/api/help` | endpoint help (no token) |
| POST | `/api/cmd/<name>` | run a UI command (`scan`, `trim`, `daemon`, `save_config`, `clear_log`, …) |
| POST | `/api/call` | `{"script": "<expression>"}` → evaluate a JS expression in the page |

`POST /api/cmd/trim` requires either `{"all": true}` or `{"pids": [1234]}`;
an empty or malformed payload returns 400 instead of trimming everything.
`POST /api/cmd/save_config` merges the submitted fields into the current config.

```powershell
$info = Get-Content api.txt -Raw | ConvertFrom-Json
Invoke-RestMethod "$($info.addr)/api/status" -Headers @{ "X-Auth-Token" = $info.token }
```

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

All keys are optional; the on-disk format is camelCase (old snake_case files
are still accepted). Defaults:

```json
{
  "minWorkingSetMb": 64,
  "targetWorkingSetMb": 16,
  "protectForeground": true,
  "intervalSecs": 30,
  "dryRun": false,
  "allowForeground": false,
  "maxLogBytes": 5242880,
  "language": "zh"
}
```

`minWorkingSetMb` is the eligibility threshold: a process is trimmed only when
its working set is at least this value. **Lower = more aggressive** (more
processes qualify); higher = more conservative. `targetWorkingSetMb` is a soft
goal used for planning/logging; the actual amount evicted depends on the OS.
`intervalSecs` must be at least 5; `maxLogBytes` must be 0 (no cap) or at least
65536. Invalid values are rejected on save.

## Logging

`guard.log` is written next to the executable (or in the current directory when
that path is read-only) and mirrored to stderr. Timestamps use local time. The
UI shows the tail of it.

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
src/util.rs     shared lock helper (poison recovery)
assets/         index.html, style.css, app.js (embedded at build time)
scripts/        gen_icon.js (regenerates assets/icon.ico)
```

## Notes

- Trimming evicts working-set pages; the OS may re-fault them later. Effects
  show up as lower memory/commit size in Task Manager.
- `targetWorkingSetMb` is advisory: the app calls the documented trim form
  `SetProcessWorkingSetSize(h, (SIZE_T)-1, (SIZE_T)-1)` followed by
  `EmptyWorkingSet`; the OS decides how many pages can be evicted.
- Some browser helper processes are protected and are simply skipped.
- The exe embeds its icon and version info via `winres`. On GNU/MinGW targets
  `build.rs` additionally links `resource.o` directly, because GNU linkers drop
  a static resource library with no exported symbols.
- Admin rights are needed to touch protected processes.
- On exit a benign `Failed to unregister class Chrome_WidgetWin_0` message may
  appear in stderr; the exit code stays 0.
