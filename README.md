# app-guard

**Adaptive detection and mitigation of leak-shaped memory growth in long-running desktop applications**

**Artifact type:** research prototype  
**Platforms:** Windows, Linux, macOS  
**Engine language:** OCaml (Stdlib + `unix`)  
**Front-end language:** Rust

---

## Quick summary

- **Problem:** a desktop app can stay alive while its memory use keeps growing.
- **Idea:** learn what is normal for that app, then act only on sustained growth.
- **Engine:** a small OCaml watchdog. It uses no managed runtime.
- **Front-end:** a native Rust tray app. It has no command line and no taskbar window.
- **Attach:** pick an app that is already running. No relaunch is needed.
- **Actions:** show an OS notification, trim memory on Windows, or restart the app if you opt in.
- **Tests:** a synthetic leaking app plus scripts that check the engine events on all three platforms.

---

## 1. Abstract

Long-running desktop apps often show slow, unbounded heap growth. Crash-oriented monitoring does not catch this. The app stays alive, but the system becomes slower until someone restarts it by hand.

`app-guard` is a lightweight watchdog for this case. It attaches to a running process. It learns a baseline of normal memory use. It then looks for a sustained upward trend, not a single spike.

When growth crosses an adaptive threshold, the system acts. It always shows a native OS notification. On Windows it can also call `EmptyWorkingSet`, which is reversible and loses no app state. If the user opts in, it can restart the app from a saved command line.

The watchdog is OCaml with only Stdlib and `unix`. The tray front-end is Rust. Both build to native executables. There is no CLR and no JVM.

An integration harness uses a synthetic leaking workload. It checks attach, baseline learning, detection, mitigation, restart and shutdown.

---

## 2. Motivation

Most process supervisors answer one question:

> Is this process alive?

They do not answer this one:

> Is this process slowly using more memory than it needs?

For apps left open for days, the second question matters more. The process stays alive, but it degrades the system.

Fixed memory limits are a weak default. The right limit depends on the app, its workload and its warm-up behaviour. A limit chosen too low causes false alarms. A limit chosen too high never warns.

`app-guard` uses an empirical baseline instead. It learns from the observed process. It also requires growth to persist across several samples.

A second constraint is retroactive attachment. Users often cannot relaunch an app through a supervisor. The app may come from a launcher, a shell or a session manager. Its original command line may be complex. The system therefore attaches to a process chosen from a live list. It captures the command line for later restart.

---

## 3. Design

### 3.1 Architecture

The system has two processes.

| Component | Language | Role |
|---|---|---|
| Engine | OCaml, Stdlib + `unix` | sampling, baseline, trend test, trim, restart, shutdown |
| Tray front-end | Rust | process list, settings, event display, OS notifications |

The tray starts one engine subprocess per watched app.

The engine writes events to stdout. Each line keeps this backwards-compatible form:

```text
AG|KIND|MESSAGE
```

Status events now carry a compact snapshot:

```text
AG|status|ram=420 baseline=300 trend=rising
```

The trend is `flat`, `rising`, or `spike`. The tray still accepts the older numeric status message. Human-readable logs go to stderr, where the tray can show engine errors instead of hiding them.

Shutdown uses a sentinel stop file. This avoids platform-specific IPC. It also lets a test script drive the engine directly.

### 3.2 Attachment

At attach time, the engine records three things:

1. The process id, when the platform gives a stable one.
2. The executable name, used as the durable identity on Windows.
3. The command line, captured from the OS process table.

Windows apps can hand off to another process. Single-instance apps and launchers do this. The engine keeps following the executable name in that case.

On Windows, attach events report `pid 0`. This is intentional. Identity is held by name, not by the first pid. The tests cover this case.

### 3.3 Adaptive decision

The engine samples resident memory on a timer.

After a 180-second warm-up, it keeps a rolling baseline. It considers an action when either test passes:

- current use is more than **150 MB** above baseline, or more than **25 %** of baseline, whichever is larger;
- a linear trend over recent samples exceeds **50 MB** across at least four samples.

A short high-memory burst is reported as a `spike`, not a leak warning or restart. A sustained upward trend is reported as `rising`; only that classification can trigger a warning or restart, and it must still persist for the configured sustain time.

Two rate limits reduce false positives:

- a **5-minute** cooldown between actions;
- at most **4 actions per hour**.

These values are engine defaults. The tray applies them. The user does not enter thresholds.

Learned baselines are saved to the config file. Restarting the tray does not discard them.

### 3.4 Mitigation actions

Actions are ordered from least to most invasive.

1. **Notify.** Always done. Every state change shows a native notification.
2. **Trim.** Windows-only. `EmptyWorkingSet` releases pages that are not needed now. It does not close the app. Linux and macOS have no safe external trim API. There, the engine detects and notifies, but does not trim.
3. **Restart.** Opt-in only. When enabled, restart is the **first** action, before trim. A fresh process often clears growth better than trimming the old one.

The saved command line is used for restart. The tray menu says **Auto-restart (restarts before trim)** so this order is explicit.

Toggling restart only restarts the watcher. It never restarts the supervised app by itself.

### 3.5 Shutdown

On Ctrl-C, SIGTERM or **Quit**, the engine asks the app to close. After one second it force-stops the app if needed.

This prevents a watched app from being left alive without supervision. Attached Windows processes are covered too, even though their reported pid is zero. The integration harness found a defect here and the fix is described in Section 5.3.

---

## 4. Implementation

### 4.1 Platform mechanisms

| Operation | Linux / macOS | Windows |
|---|---|---|
| memory sample | `ps`, app plus children | `tasklist`, all processes with the exe name |
| graceful stop | SIGTERM, 10 s, then SIGKILL | `taskkill /T`, 10 s, then `taskkill /F /T` |
| adaptive trim | not available, notification only | `EmptyWorkingSet` via PowerShell |
| notification | D-Bus / `NSUserNotification` | Windows toast, via `notify-rust` |
| start at login | XDG autostart / LaunchAgent | Registry Run key |

### 4.2 Reliability measures

- Windows process identity survives launcher hand-off.
- Restart reuses the saved command line.
- Restart resets the memory counters.
- Unexpected engine exits are shown in the tray menu with a one-click restart action.
- Optional engine recovery uses three bounded retries with increasing delays. It is off by default.
- Graceful shutdown uses the stop-file sentinel. A configured updater handoff waits for every engine to exit before starting the updater.
- The config file is plain JSON, validated on load, and can be edited in place.

### 4.3 Config file

The config file is stored at:

- Windows: `%APPDATA%\app-guard\config.json`
- Linux / macOS: `$XDG_CONFIG_HOME/app-guard/config.json`, or `~/.config/app-guard/config.json`

Older config files without `schema_version` continue to load as version one. Unknown keys, malformed JSON, empty app names and invalid intervals produce plain-word warnings. Invalid settings use safe defaults where possible.

Optional reliability and updater settings can be added at the top level:

```json
{
  "schema_version": 1,
  "auto_restart_engine": false,
  "updater3000_enabled": false,
  "updater3000_command": "/path/to/updater3000"
}
```

Engine recovery is off by default. When enabled, a crashed engine is retried at most three times with a bounded delay. The tray menu always offers a manual **Restart engine** action after an unexpected exit.

If the engine is not next to the tray binary, set:

```json
"engine": "/path/to/app_guard.exe"
```

The engine flags used by the tray are:

```text
--events --stop-file PATH --adaptive --attach-name NAME --attach-pid PID
--auto-restart --restart-command COMMAND --baseline MB --warmup SECONDS
--growth-mb MB --trend-mb MB --cooldown SECONDS --every SECONDS --for SECONDS
```

The original manual flags still work:

```text
_build/default/bin/app_guard.exe --trim 2500 --notify 3000 --restart 4000 --for 30 -- Nzxt.exe
```

Human-readable logs stay on stderr. The tray forwards engine errors as notifications.

### 4.4 Optional updater3000 handoff

The updater hook is disabled unless both `updater3000_enabled` is `true` and `updater3000_command` names the updater executable. Choosing **Hand off to updater3000** asks every child engine to stop through its existing stop-file sentinel. The tray waits up to ten seconds for clean exits and starts the configured command only after all engines have stopped. If any engine does not stop cleanly, the handoff is cancelled.

This is only a local handoff. It makes no network request and includes no hardcoded TUF root. After an updater3000 repository and trusted TUF root are configured, updater3000 can perform its normal metadata and artifact verification during the handoff.

---

## 5. Evaluation

### 5.1 Testbed

`test/leaky.rs` is a synthetic workload. It commits a set number of megabytes at a set interval. It touches each block so pages are really committed.

This gives a deterministic growth signal. The test does not depend on the behaviour of a particular real app.

Two harnesses exist:

- `test/adaptive.ps1` for Windows;
- `test/adaptive.sh` for Linux and macOS.

Each harness compiles the workload and starts it. It then attaches the engine and checks the event sequence.

Two cases are run:

1. **Trim only.** Checks baseline learning, growth detection, `AG|trim` (or `AG|warn` where trim is unavailable), and stop-file shutdown.
2. **Opt-in restart.** Checks the same detection, then `AG|restart` and `AG|start|restarted ... saved command`. It also checks that the OS process id changed.

Accelerated values are used so each case finishes in seconds:

```text
--warmup 2  --baseline 10  --growth-mb 10  --trend-mb 5  --cooldown 5
```

These change only the time and size constants. The control flow under test is unchanged.

### 5.2 Observed result

Observed on Windows 11:

```text
== trim only ==
AG|start|attached to ag-test-leaky.exe (pid 0)
AG|baseline|learned baseline 10 MB
AG|status|ram=33 baseline=10 trend=flat
AG|status|ram=48 baseline=10 trend=flat
AG|status|ram=63 baseline=10 trend=spike
AG|status|ram=78 baseline=10 trend=rising
AG|status|ram=93 baseline=10 trend=rising
AG|trim|93 MB is leak-shaped growth: trimming ag-test-leaky.exe
AG|stop|app-guard stopped

== opt-in restart ==
AG|start|attached to ag-test-leaky.exe (pid 0)
AG|baseline|learned baseline 10 MB
AG|status|ram=33 baseline=10 trend=flat
AG|status|ram=48 baseline=10 trend=flat
AG|status|ram=63 baseline=10 trend=spike
AG|status|ram=78 baseline=10 trend=rising
AG|status|ram=93 baseline=10 trend=rising
AG|restart|93 MB is leak-shaped growth: restarting ag-test-leaky.exe
AG|start|restarted ag-test-leaky.exe from its saved command
AG|status|ram=43 baseline=10 trend=flat
AG|baseline|learned baseline 10 MB
AG|stop|app-guard stopped

ADAPTIVE TESTS PASSED
```

The restart case replaced pid 36148 with pid 40080. Both cases confirmed that the supervised app was gone after engine shutdown.

### 5.3 Defect found during evaluation

The first harness run found a shutdown defect.

Attached Windows apps are tracked by executable name. Their reported pid is zero. The shutdown path skipped stopping the app because it only checked the pid.

The condition in `bin/app_guard.ml` was changed. A non-empty `attach_name` now also means the app must be stopped. Both cases passed after that change.

This is reported here because the harness checks postconditions, not just event output.

---

## 6. Reproducibility

### 6.1 Build

Requirements:

- opam 2.2+ with dune;
- Rust 1.85+;
- on Linux: GTK 3, libappindicator and libxdo development packages.

```sh
dune build
cargo build --release --manifest-path tray/Cargo.toml
./scripts/package.sh          # or: powershell -File scripts/package.ps1
```

The package scripts copy both native binaries and this file into `dist/app-guard-<os>/`.

Reference sizes on Windows:

- tray: about 490 KB;
- engine: about 1.5 MB.

### 6.2 Tests

```powershell
powershell -NoProfile -File test/adaptive.ps1    # Windows
```

```sh
opam exec -- dune runtest                       # OCaml unit tests
cargo test --manifest-path tray/Cargo.toml       # Rust unit tests
bash test/adaptive.sh                            # Linux / macOS integration tests
./test.sh                                        # legacy engine self-check
```

The unit tests cover trend classification, config validation, status parsing, bounded restart backoff and stop-file shutdown. The legacy self-check covers fixed-threshold restart, crash respawn and shutdown cleanup.

CI is defined in `.github/workflows/build.yml` and `.github/workflows/release.yml`. Both run the Rust and OCaml unit tests. The build workflow gates pushes and pull requests; the release workflow gates version tags before publishing.

---

## 7. Limitations and threats to validity

- Resident set size is only a proxy for live heap use. OS paging and sharing affect samples.
- The trend test reduces false positives. It does not remove them.
- The evaluation uses a synthetic allocator, not real applications. It shows that the control path works. It does not measure the false-positive rate under arbitrary workloads.
- Linux and macOS have no external per-process trim API. Detection is portable. Trimming is not.
- Restart discards unsaved app state. It is off by default. Check the saved command before enabling it.
- On Windows, tracking by executable name can merge several instances of the same binary.
- The release binary was built and run locally on Windows only. Linux and macOS paths are covered by CI, but were not run in the same environment as the results above.

---

## 8. Artifact contents

| Path | Description |
|---|---|
| `bin/app_guard.ml` | OCaml watchdog engine |
| `tray/` | Rust tray front-end and config model |
| `test/leaky.rs` | synthetic memory-growth workload |
| `test/adaptive.ps1`, `test/adaptive.sh` | integration harnesses |
| `test.sh` | legacy engine self-check |
| `scripts/` | packaging scripts |
| `bin/adaptive.ml`, `test/adaptive_unit.ml` | trend classifier and OCaml unit tests |
| `.github/workflows/build.yml`, `.github/workflows/release.yml` | PR and release build/test gates |

---

## Appendix A — Using the front-end

1. Put `appguard-tray` (`appguard-tray.exe` on Windows) and `app_guard.exe` in the same folder.
2. Start the tray app. A shield icon appears in the notification area. There is no taskbar window.
3. Click the shield. If the icon is hidden, open the `^` overflow on Windows 11.
4. Choose **Add a running app...** and pick a process.
5. Each watched app has a submenu with:
   - current RAM, learned baseline and trend;
   - **Stop watching** / **Start watching**;
   - **Restart engine** after an unexpected engine exit;
   - **Auto-restart (restarts before trim)**;
   - **Remove**.

Adding an app attaches immediately. You do not relaunch it and you do not enter a threshold.

Quitting the tray stops every watched app. This is part of the shutdown design.

## Appendix B — Event kinds

| Kind | Meaning |
|---|---|
| `start` | attached to, or restarted, the supervised app |
| `status` | RAM, learned baseline and `flat` / `rising` / `spike` trend snapshot |
| `baseline` | learned baseline set or updated |
| `warn` | growth detected, trim unavailable on this platform |
| `trim` | `EmptyWorkingSet` applied |
| `restart` | opt-in restart started |
| `stop` | engine shutting down, supervised app stopped |