# app-guard

### Adaptive detection and mitigation of leak-shaped memory growth in long-running desktop applications

**Artifact type:** research prototype — native watchdog engine and desktop front-end  
**Platforms:** Windows, Linux, macOS  
**Implementation languages:** OCaml (engine), Rust (front-end)  
**Dependencies:** OCaml Stdlib + `unix`; Rust crates listed in `tray/Cargo.toml`

---

## Abstract

Long-running desktop applications often exhibit gradual, unbounded heap growth that is not detected
by conventional crash-oriented monitoring. We present `app-guard`, a lightweight watchdog that
attaches to an *already running* process, learns a per-application baseline of resident memory use,
and distinguishes sustained growth from transient allocation spikes. When growth crosses an
adaptive threshold, the system applies a reversible mitigation (`EmptyWorkingSet` on Windows),
raises an OS notification, or — under explicit opt-in — restarts the application from its captured
command line. The engine is implemented in OCaml using only the standard library and the `unix`
library; the user interface is a native Rust tray application. Both components are compiled to
native executables with no managed runtime dependency (no CLR, no JVM). An integration harness with
a synthetic leaking workload validates the detection, mitigation, restart, and shutdown paths on
all three target platforms.

---

## 1. Motivation

Conventional process supervision answers the question *"is this process alive?"*. It does not answer
*"is this process slowly consuming more memory than its steady state requires?"*. For interactive
applications that are left open for days, the latter question dominates: the process remains alive
but degrades system responsiveness until the user manually restarts it.

Static memory limits are a poor default for this problem. The appropriate limit depends on the
application, its workload, and its warm-up behaviour; a value chosen at installation time is either
too low (false positives during legitimate load) or too high (no useful warning). `app-guard`
replaces the fixed limit with an *empirical* baseline learned from the observed process and a
trend test that requires growth to be sustained over multiple samples.

A second design constraint is retroactive attachment. Requiring the user to relaunch an application
through a supervisor is often impractical: the application may have been started by a launcher, a
shell, or a session manager, and its original command line may be non-trivial. The system therefore
attaches to a process chosen from a live process list and captures the command line for later
restart.

---

## 2. Design

### 2.1 Architecture

The system is split into two processes:

| Component | Language | Responsibility |
|---|---|---|
| Engine | OCaml (Stdlib + `unix`) | sampling, baseline learning, trend detection, mitigation, restart, shutdown |
| Tray front-end | Rust | process selection, configuration, per-app supervision, event display, OS notifications |

The tray launches one engine subprocess per watched application. Communication is one-way over
stdout using a line-oriented event protocol, `AG|KIND|MESSAGE`. Human-readable diagnostics go to
stderr and are suppressed by the front-end. Shutdown is requested through a sentinel stop file,
which avoids platform-specific IPC and makes the engine independently testable from a shell or a
CI runner.

### 2.2 Attachment model

At attach time the engine records:

* a process identifier, where the platform supplies a stable one;
* the executable name, used as the durable identity on Windows, where a launched application may
  hand off to a different process (single-instance behaviour and launchers);
* the command line, captured from the operating system process table and persisted in the
  configuration file.

On Windows the event stream reports `pid 0` for attached processes because identity is maintained by
executable name rather than by the initial PID. This is intentional and is exercised by the
integration tests.

### 2.3 Adaptive decision procedure

The detector operates on periodic resident-set samples. After a warm-up window (default 180 s) the
engine maintains a rolling baseline. A mitigation is considered when either:

1. the current sample exceeds the baseline by a fixed margin (default 150 MB), or by a relative
   margin (default 25 % of baseline), whichever is larger; or
2. a linear trend over recent samples exceeds a sustained-growth threshold (default 50 MB).

Requiring persistence avoids reacting to short-lived allocation bursts. Two rate limits bound the
impact of false positives: a cooldown between actions (default 300 s) and a ceiling of four actions
per hour. The tunable parameters are exposed as engine flags but are not required for normal
operation; the tray applies the defaults and asks the user for no thresholds.

Learned baselines are written back to the configuration file, so restarting the front-end does not
discard the model and restart learning from zero.

### 2.4 Mitigation actions

The available actions are ordered by invasiveness:

1. **Notify.** Always performed. Every state transition — attach, warning, trim, restart, stop —
   raises a native OS notification (Windows toast, D-Bus notification on Linux, `NSUserNotification`
   on macOS).
2. **Trim.** On Windows, `EmptyWorkingSet` releases resident pages that are not currently needed.
   This is reversible and does not terminate the application or lose its state. There is no safe
   external per-process trim API on Linux or macOS; on those platforms the system reports the
   detection but deliberately takes no memory action.
3. **Restart.** Opt-in only. When enabled, restart is the *first* adaptive action, before any trim:
   a fresh process often relieves growth more effectively than trimming the existing one. The saved
   command line is re-executed. The tray menu label — *Auto-restart (restarts before trim)* — states
   this ordering explicitly.

Toggling restart re-launches only the watcher subprocess; it never restarts the supervised
application by itself.

### 2.5 Shutdown semantics

On Ctrl-C, SIGTERM, or *Quit*, the engine first requests a cooperative close and then force-stops the
supervised application after one second. This prevents a watched application from being left alive
without supervision. Attached Windows processes are covered by the same path even though their PID
is reported as zero; this case was identified by the integration harness and corrected (see §4).

---

## 3. Implementation

### 3.1 Platform mechanisms

| Operation | Linux / macOS | Windows |
|---|---|---|
| memory sample | `ps`, process plus all children | `tasklist`, all processes with the executable name |
| graceful stop | SIGTERM, 10 s, then SIGKILL | `taskkill /T`, 10 s, then `taskkill /F /T` |
| adaptive trim | unavailable — notification only | `EmptyWorkingSet` via PowerShell |
| notification | D-Bus / `NSUserNotification` | Windows toast (`notify-rust`) |
| start at login | XDG autostart / LaunchAgent | Registry Run key |

### 3.2 Reliability measures

* Process identity survives launcher hand-off on Windows by following the executable name.
* A restart reuses the captured command line and resets the sampling counters.
* Graceful and forced shutdown both clean up the stop file and the supervised process.
* Configuration is plain JSON, human-editable through *Edit config file…*.

### 3.3 Configuration

Settings are stored at:

* Windows: `%APPDATA%\app-guard\config.json`
* Linux/macOS: `$XDG_CONFIG_HOME/app-guard/config.json`, or `~/.config/app-guard/config.json`

If the engine is not co-located with the tray binary, set `"engine": "/path/to/app_guard.exe"`.

For reference, the engine flags consumed by the front-end are:

```
--events --stop-file PATH --adaptive --attach-name NAME --attach-pid PID
--auto-restart --restart-command COMMAND --baseline MB --warmup SECONDS
--growth-mb MB --trend-mb MB --cooldown SECONDS --every SECONDS --for SECONDS
```

The original manual flags (`--trim`, `--notify`, `--restart`, `--for`, `--respawn`, `--`) remain
supported:

```
_build/default/bin/app_guard.exe --trim 2500 --notify 3000 --restart 4000 --for 30 -- Nzxt.exe
```

---

## 4. Evaluation

### 4.1 Testbed

`test/leaky.rs` is a synthetic workload that commits a configurable number of megabytes at a
configurable interval and touches each allocation to force page commitment. It provides a
deterministic, observable growth signal against which the detector can be evaluated without
depending on a particular real application's behaviour.

`test/adaptive.ps1` (Windows) and `test/adaptive.sh` (Linux/macOS) compile the workload, start it,
attach the engine, and assert the emitted event sequence. They exercise two cases:

* **C1 — trim-only:** baseline learning, sustained-growth detection, `AG|trim` (or `AG|warn` where
  trimming is unavailable), and stop-file shutdown.
* **C2 — opt-in restart:** the same detection path followed by `AG|restart` and
  `AG|start|restarted ... saved command`; the harness additionally checks that the OS process ID
  changed, confirming that a new process was actually created.

Accelerated parameters (`--warmup 2 --baseline 10 --growth-mb 10 --trend-mb 5 --cooldown 5`) are
used so each case completes in seconds rather than minutes. These alter only the time and size
constants of the decision procedure, not the control flow under test.

### 4.2 Results

Observed on Windows 11 with the compiled engine and workload:

```
== C1: trim-only ==
AG|start|attached to ag-test-leaky.exe (pid 0)
AG|baseline|learned baseline 10 MB
AG|status|33
AG|status|48
AG|status|63
AG|status|78
AG|status|93
AG|trim|93 MB is leak-shaped growth: trimming ag-test-leaky.exe
AG|stop|app-guard stopped

== C2: opt-in restart ==
AG|start|attached to ag-test-leaky.exe (pid 0)
AG|baseline|learned baseline 10 MB
AG|status|33
AG|status|48
AG|status|63
AG|status|78
AG|status|93
AG|restart|93 MB is leak-shaped growth: restarting ag-test-leaky.exe
AG|start|restarted ag-test-leaky.exe from its saved command
AG|status|43
AG|baseline|learned baseline 10 MB
AG|stop|app-guard stopped

ADAPTIVE TESTS PASSED
```

The restart case reported replacement of PID 36148 by PID 40080. Both cases confirmed that the
supervised process was gone after engine shutdown.

### 4.3 Defect found during evaluation

The first harness run exposed a shutdown defect: because attached Windows processes are tracked by
executable name with a reported PID of zero, the shutdown path skipped terminating the supervised
application. The condition in `bin/app_guard.ml` was amended to treat a non-empty `attach_name` as
sufficient evidence that a process must be stopped, after which both cases passed. This is reported
here because it illustrates the value of asserting postconditions (process absence) rather than
only observing event output.

---

## 5. Reproducibility

### 5.1 Build

Requirements: opam 2.2+ with dune; Rust 1.85+; on Linux, GTK 3, libappindicator and libxdo
development packages.

```sh
dune build
cargo build --release --manifest-path tray/Cargo.toml
./scripts/package.sh          # or: powershell -File scripts/package.ps1
```

`package.sh` and `package.ps1` copy both native binaries and this document into
`dist/app-guard-<os>/`. Reference binary sizes on Windows: tray ≈ 490 KB, engine ≈ 1.5 MB.

### 5.2 Tests

```powershell
powershell -NoProfile -File test/adaptive.ps1    # Windows
```

```sh
bash test/adaptive.sh                            # Linux / macOS
./test.sh                                        # legacy engine self-check
```

The legacy self-check covers fixed-threshold memory restart, crash respawn and shutdown cleanup.
CI (`.github/workflows/build.yml`) builds and packages all three platforms and runs the adaptive
integration tests on each.

---

## 6. Limitations and threats to validity

* Resident-set size is an imperfect proxy for an application's live heap; OS paging and sharing can
  influence samples. The trend test mitigates, but does not eliminate, this.
* The evaluation uses a synthetic allocator rather than a representative set of real applications.
  Results demonstrate that the control path works, not the false-positive rate under arbitrary
  workloads.
* External per-process memory reclamation is not available on Linux or macOS; the detector is
  portable but the trim action is platform-specific.
* Automatic restart discards unsaved application state. It is disabled by default and must be
  enabled per application after reviewing the captured command line.
* Windows process identity by executable name can conflate multiple instances of the same binary.
* The release binary has been compiled and exercised locally on Windows only; Linux and macOS code
  paths are covered by CI but were not run in the environment where these results were produced.

---

## 7. Artifact contents

| Path | Description |
|---|---|
| `bin/app_guard.ml` | OCaml watchdog engine |
| `tray/` | Rust tray front-end and configuration model |
| `test/leaky.rs` | synthetic memory-growth workload |
| `test/adaptive.ps1`, `test/adaptive.sh` | integration harnesses |
| `test.sh` | legacy engine self-check |
| `scripts/` | packaging scripts |
| `.github/workflows/build.yml` | cross-platform build, test and release workflow |

---

## Appendix A — Operating the front-end

1. Place `appguard-tray` (`appguard-tray.exe` on Windows) and the OCaml engine `app_guard.exe` in
   the same directory.
2. Start the tray application; a shield icon appears in the system tray or menu bar.
3. Select **Add running app…** and choose a process. Attachment is immediate; no relaunch or
   threshold entry is required.
4. Each watched application has a submenu showing **Watching — N MB**, **Stop watching**,
   **Auto-restart (restarts before trim)** and **Remove**.

## Appendix B — Interpretation of event kinds

| Kind | Meaning |
|---|---|
| `start` | attached to, or restarted, the supervised process |
| `status` | periodic resident-set sample in MB |
| `baseline` | learned baseline established or updated |
| `warn` | leak-shaped growth detected on a platform without trim support |
| `trim` | `EmptyWorkingSet` applied |
| `restart` | opt-in restart initiated |
| `stop` | engine shutting down, supervised process terminated |
