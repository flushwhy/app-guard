use crate::config::{self, Config, WatchedApp};
use crate::UserEvent;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::thread;
use winit::event_loop::EventLoopProxy;

// ---------------------------------------------------------------------------
// One engine subprocess per watched application
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum EngineEvent {
    Line { kind: String, message: String },
    Exited,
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
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let key = key.to_string();

    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("AG|") {
                let mut parts = rest.splitn(2, '|');
                let kind = parts.next().unwrap_or("").to_string();
                let message = parts.next().unwrap_or("").to_string();
                let _ = proxy.send_event(UserEvent::Engine {
                    key: key.clone(),
                    event: EngineEvent::Line { kind, message },
                });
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
    let _ = std::fs::write(config::stop_file(key), b"stop");
}
