use crate::config::{self, Config, WatchedApp};
use crate::UserEvent;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::Duration;
use winit::event_loop::EventLoopProxy;

// ---------------------------------------------------------------------------
// One engine subprocess per watched application
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Trend {
    Flat,
    Rising,
    Spike,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusSnapshot {
    pub ram_mb: u32,
    pub baseline_mb: u32,
    pub trend: Trend,
}

#[derive(Debug)]
pub enum EngineEvent {
    Line { kind: String, message: String },
    Exited,
}

pub fn parse_event_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("AG|")?;
    let (kind, message) = rest.split_once('|')?;
    if kind.is_empty() {
        return None;
    }
    Some((kind.to_string(), message.to_string()))
}

pub fn parse_status(message: &str) -> Option<StatusSnapshot> {
    if let Ok(ram_mb) = message.trim().parse::<u32>() {
        return Some(StatusSnapshot {
            ram_mb,
            baseline_mb: 0,
            trend: Trend::Flat,
        });
    }

    let mut ram_mb = None;
    let mut baseline_mb = None;
    let mut trend = None;
    for field in message.split_whitespace() {
        if let Some(value) = field.strip_prefix("ram=") {
            ram_mb = value.parse().ok();
        } else if let Some(value) = field.strip_prefix("baseline=") {
            baseline_mb = value.parse().ok();
        } else if let Some(value) = field.strip_prefix("trend=") {
            trend = Some(match value {
                "flat" => Trend::Flat,
                "rising" => Trend::Rising,
                "spike" => Trend::Spike,
                _ => return None,
            });
        }
    }
    Some(StatusSnapshot {
        ram_mb: ram_mb?,
        baseline_mb: baseline_mb?,
        trend: trend?,
    })
}

pub fn unexpected_exit(status: Option<ExitStatus>, stop_requested: bool) -> bool {
    status.map(|status| !status.success()).unwrap_or(true) || !stop_requested
}

#[derive(Clone, Debug)]
pub struct RestartBackoff {
    limit: u8,
    attempts: u8,
    first_delay: Duration,
}

impl RestartBackoff {
    pub fn new(limit: u8, first_delay: Duration) -> Self {
        Self {
            limit,
            attempts: 0,
            first_delay,
        }
    }

    pub fn next_delay(&mut self) -> Option<Duration> {
        if self.attempts >= self.limit {
            return None;
        }
        let factor = 1u32 << self.attempts.min(10);
        self.attempts += 1;
        Some(
            self.first_delay
                .saturating_mul(factor)
                .min(Duration::from_secs(30)),
        )
    }
}

/// Launch one adaptive engine for an already-running app. All settings are derived
/// from the watched-app record; the user does not need to type a command line.
pub fn start_watch(
    cfg: &Config,
    app: &WatchedApp,
    key: &str,
    proxy: EventLoopProxy<UserEvent>,
) -> std::io::Result<Child> {
    let stop = config::stop_file(key);
    let _ = std::fs::remove_file(&stop);

    let mut args: Vec<String> = vec![
        "--events".into(),
        "--stop-file".into(),
        stop.to_string_lossy().into_owned(),
        "--adaptive".into(),
        "--attach-name".into(),
        app.name.clone(),
    ];
    if let Some(pid) = app.pid {
        args.extend(["--attach-pid".into(), pid.to_string()]);
    }
    if let Some(mb) = app.baseline_mb {
        args.extend(["--baseline".into(), mb.to_string()]);
    }
    if app.auto_restart {
        args.push("--auto-restart".into());
        if !app.command.trim().is_empty() {
            args.extend(["--restart-command".into(), app.command.clone()]);
        }
    }
    // The trailing name is the identity used for Windows name tracking.
    args.extend(["--".into(), app.name.clone()]);

    let mut command = Command::new(config::engine_path(cfg));
    command
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let key = key.to_string();
    let error_key = key.clone();
    let error_proxy = proxy.clone();

    thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            match line {
                Ok(message) if !message.trim().is_empty() => {
                    let _ = error_proxy.send_event(UserEvent::Engine {
                        key: error_key.clone(),
                        event: EngineEvent::Line {
                            kind: "error".into(),
                            message,
                        },
                    });
                }
                Ok(_) => {}
                Err(error) => eprintln!("Could not read engine error output: {error}"),
            }
        }
    });

    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            match line {
                Ok(line) => {
                    if let Some((kind, message)) = parse_event_line(&line) {
                        let _ = proxy.send_event(UserEvent::Engine {
                            key: key.clone(),
                            event: EngineEvent::Line { kind, message },
                        });
                    }
                }
                Err(error) => eprintln!("Could not read engine status output: {error}"),
            }
        }
        let _ = proxy.send_event(UserEvent::Engine {
            key,
            event: EngineEvent::Exited,
        });
    });

    Ok(child)
}

/// Ask the engine to shut down through its own graceful path.
pub fn stop(key: &str) {
    if let Err(error) = std::fs::write(config::stop_file(key), b"stop") {
        eprintln!("Could not ask engine {key} to stop: {error}");
    }
}

pub fn request_stop(key: &str) {
    stop(key);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn status_event_parses_snapshot_and_legacy_memory_value() {
        assert_eq!(
            parse_event_line("AG|status|ram=420 baseline=300 trend=rising"),
            Some(("status".into(), "ram=420 baseline=300 trend=rising".into()))
        );
        assert_eq!(
            parse_event_line("AG|warn|memory is rising"),
            Some(("warn".into(), "memory is rising".into()))
        );
        assert_eq!(parse_event_line("not an event"), None);
        assert_eq!(
            parse_status("ram=420 baseline=300 trend=rising"),
            Some(StatusSnapshot {
                ram_mb: 420,
                baseline_mb: 300,
                trend: Trend::Rising
            })
        );
        assert_eq!(parse_status("420").map(|status| status.ram_mb), Some(420));
    }

    #[test]
    fn restart_backoff_is_bounded_and_stops_after_its_limit() {
        let mut backoff = RestartBackoff::new(3, Duration::from_secs(2));
        assert_eq!(backoff.next_delay(), Some(Duration::from_secs(2)));
        assert_eq!(backoff.next_delay(), Some(Duration::from_secs(4)));
        assert_eq!(backoff.next_delay(), Some(Duration::from_secs(8)));
        assert_eq!(backoff.next_delay(), None);
    }

    #[cfg(unix)]
    #[test]
    fn non_zero_exit_without_stop_request_is_a_crash() {
        let status = Command::new("sh").args(["-c", "exit 7"]).status().unwrap();
        assert!(unexpected_exit(Some(status), false));
    }

    #[cfg(unix)]
    #[test]
    fn stop_request_with_a_clean_exit_is_expected() {
        let status = Command::new("sh").args(["-c", "exit 0"]).status().unwrap();
        assert!(!unexpected_exit(Some(status), true));
    }

    #[cfg(unix)]
    #[test]
    fn stop_file_sentinel_lets_a_child_exit_cleanly() {
        let key = "engine-test-sentinel";
        let stop = config::stop_file(key);
        let _ = std::fs::remove_file(&stop);
        let mut child = Command::new("sh")
            .args([
                "-c",
                &format!("while [ ! -f '{}' ]; do sleep 0.02; done", stop.display()),
            ])
            .spawn()
            .unwrap();
        request_stop(key);
        let status = child.wait().unwrap();
        assert!(status.success());
        let _ = std::fs::remove_file(stop);
    }
}