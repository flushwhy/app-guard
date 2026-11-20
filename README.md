# app-guard

A small native tray app that watches applications you are already running, learns what their normal
memory use looks like, and reclaims memory when growth looks like a leak. No command line and no
thresholds are needed: pick a running app from the tray and it starts watching.

The watchdog itself is OCaml (Stdlib + `unix` only). The tray front-end is Rust and talks to it over
a private `AG|KIND|MESSAGE` event stream on stdout. Both are native executables: no C#, no CLR, no
JVM.

## Using it

1. Put `appguard-tray` (`appguard-tray.exe` on Windows) and the OCaml engine `app_guard.exe` in the
   same folder.
2. Start the tray app. A shield icon appears in the system tray / menu bar.
3. Open **Add running app…** and choose a process. app-guard attaches immediately; you do not need
   to relaunch the app or type a command.
4. Each watched app gets its own submenu showing **Watching — N MB**, plus **Stop watching**,
   **Auto-restart** and **Remove**.

Adding an app enables adaptive mode by default. You do not set a memory limit.

### What “adaptive” means

- The engine ignores the first **3 minutes** after attach while it learns a baseline.
- It keeps a rolling baseline and looks for a sustained upward trend, not just a one-off spike.
- On **Windows**, a leak-shaped growth pattern triggers `EmptyWorkingSet`, which is reversible and
  loses no application state.
- On **Linux and macOS**, there is no safe external per-process trim API. app-guard still detects
  the pattern and raises a notification, but does not trim.
- Actions have a 5-minute cooldown and are capped at 4 per hour.
- Learned baselines are saved back to the config, so a restart of the tray does not start learning
  from zero.

Every action raises an OS toast notification: attach, memory warning, trim, restart, app stopped,
and shutdown. Errors are shown as notifications too.

### Auto-restart is opt-in

Turn on **Auto-restart** in a watched app's submenu only if you are happy for that app to be closed
and reopened automatically.

- When enabled, the **first adaptive action is a restart**, before any trim attempt. Restarting a
  fresh process often clears the growth more effectively than trimming it.
- When disabled (the default), app-guard only trims on Windows and notifies elsewhere.
- When you add an app, app-guard saves the command line that process was started with. The opt-in
  restart re-runs that saved command. If the app was launched by a launcher or with unusual
  arguments, review **Edit config file…** to confirm the saved `command` before enabling restart.

The tray item is labelled **Auto-restart (restarts before trim)** so this behavior is explicit.

Settings are stored in:

- Windows: `%APPDATA%\app-guard\config.json`
- Linux/macOS: `$XDG_CONFIG_HOME/app-guard/config.json`, or `~/.config/app-guard/config.json`

The config also supports **Start at login** (Windows Registry Run key, macOS LaunchAgent, Linux XDG
autostart). If the engine is not next to the tray binary, set `"engine": "/path/to/app_guard.exe"`.

## Watchdog details

| | Linux / macOS | Windows |
|---|---|---|
| memory sample | `ps`, the process plus all its children | `tasklist`, every process with the app's exe name |
| restart | SIGTERM, 10s, SIGKILL | `taskkill /T`, 10s, `taskkill /F /T` |
| adaptive trim | not available: notification only | `EmptyWorkingSet` through PowerShell |

Resilience:

- Windows: if the app started by app-guard hands off to another process (single-instance apps and
  launchers do this), app-guard keeps following it by exe name.
- A restart reuses the saved command line and starts the memory counters from zero.
- Ctrl-C, SIGTERM or **Quit** ask the app to close too, then force-close it after one second so it is
  never left running unsupervised.

The engine still accepts the original CLI flags for manual use. The tray adds internal flags:
`--events` (machine-readable stdout events), `--stop-file` (graceful shutdown), `--adaptive`,
`--attach-name`, `--attach-pid`, `--auto-restart`, `--restart-command`, `--baseline`, `--warmup`,
`--growth-mb`, `--trend-mb` and `--cooldown`. The human-readable log stays on stderr and is hidden
by the tray.

    _build/default/bin/app_guard.exe --trim 2500 --notify 3000 --restart 4000 --for 30 -- Nzxt.exe

## Build

You need opam 2.2+ with dune, and a Rust toolchain (1.85+). On Linux the tray front-end also needs
GTK 3, libappindicator and libxdo development packages.

    dune build
    cargo build --release --manifest-path tray/Cargo.toml
    ./scripts/package.sh          # or: powershell -File scripts/package.ps1

`package.sh` / `package.ps1` copy both binaries into `dist/app-guard-<os>/` along with this README.
The release tray binary is about 490 KB on Windows; the OCaml engine is about 1.5 MB.

`.github/workflows/build.yml` builds all three platforms and uploads the packaged folders.
`./test.sh` is the legacy engine self-check (Linux/macOS): memory restart, crash respawn, shutdown
cleanup.

### Adaptive integration tests

`test/leaky.rs` is a tiny synthetic memory-leaking app. The adaptive harnesses compile it, attach
the engine to it, and assert that attach/baseline/trim (or restart) events really happen:

    powershell -File test/adaptive.ps1    # Windows
    ./test/adaptive.sh                    # Linux / macOS

Both harnesses run two cases: trim-only and opt-in restart. They also verify that the supervised app
is gone after the engine shuts down.
