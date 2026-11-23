use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// ---------------------------------------------------------------------------
// Saved settings
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct WatchedApp {
    /// Exe name used to follow the process (and its children) after attach.
    pub name: String,
    /// PID selected in the process picker; not needed on Windows, used on Unix.
    pub pid: Option<u32>,
    /// Command line captured when the app was added, used only for opt-in restart.
    pub command: String,
    /// Opt-in: adaptive mode may restart this app instead of trimming it.
    pub auto_restart: bool,
    /// Last learned baseline, passed back to the engine on the next start.
    pub baseline_mb: Option<u32>,
    pub enabled: bool,
}

impl Default for WatchedApp {
    fn default() -> Self {
        Self {
            name: String::new(),
            pid: None,
            command: String::new(),
            auto_restart: false,
            baseline_mb: None,
            enabled: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    /// Adaptive app list. No thresholds are needed.
    pub apps: Vec<WatchedApp>,
    /// Legacy manual mode fields, kept so older config files still load.
    pub app: String,
    pub args: Vec<String>,
    pub trim_mb: u32,
    pub notify_mb: u32,
    pub restart_mb: u32,
    pub sustain: u32,
    pub every: u32,
    pub respawn: u32,
    pub start_at_login: bool,
    pub engine: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            apps: Vec::new(),
            app: String::new(),
            args: Vec::new(),
            trim_mb: 0,
            notify_mb: 3000,
            restart_mb: 4000,
            sustain: 30,
            every: 5,
            respawn: 0,
            start_at_login: false,
            engine: None,
        }
    }
}

// ---------------------------------------------------------------------------
// File paths and loading
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ProcessInfo {
    pub name: String,
    pub pid: u32,
    pub mb: u32,
    pub command: String,
}

pub fn path() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(std::env::temp_dir);
    base.join("app-guard").join("config.json")
}

pub fn load() -> Config {
    let text = match std::fs::read_to_string(path()) {
        Ok(t) => t,
        Err(_) => return Config::default(),
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save(cfg: &Config) {
    if let Some(parent) = path().parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(path(), text);
    }
}

/// Dune names the executable `app_guard.exe` on every platform.
pub fn engine_path(cfg: &Config) -> PathBuf {
    if let Some(p) = cfg.engine.as_ref().filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("app_guard.exe")))
        .unwrap_or_else(|| PathBuf::from("app_guard.exe"))
}

fn safe_key(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

pub fn watch_key(app: &WatchedApp) -> String {
    format!("{}:{}", app.pid.unwrap_or(0), safe_key(&app.name))
}

pub fn stop_file(key: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "app-guard-stop-{}-{}.txt",
        std::process::id(),
        safe_key(key)
    ))
}

/// Top running processes, largest first. Used by "Add running app...".
pub fn list_processes() -> Vec<ProcessInfo> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        // Keep the PowerShell command readable. The pieces join into one line.
        let script = concat!(
            "@(Get-CimInstance Win32_Process ",
            "| Sort-Object WorkingSetSize -Descending ",
            "| Select-Object -First 40 ",
            "@{n='name';e={$_.Name}},",
            "@{n='pid';e={$_.ProcessId}},",
            "@{n='mb';e={[int]($_.WorkingSetSize/1MB)}},",
            "@{n='command';e={if($_.CommandLine){$_.CommandLine}else{$_.Name}}}",
            ") | ConvertTo-Json -Compress"
        );
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-Command", script])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000);
        let Ok(out) = c.output() else { return Vec::new() };
        let text = String::from_utf8_lossy(&out.stdout);
        let value: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };
        let items = match value.as_array() {
            Some(a) => a.clone(),
            None => return Vec::new(),
        };
        return items
            .iter()
            .filter_map(|value| {
                Some(ProcessInfo {
                    name: value.get("name")?.as_str()?.to_string(),
                    pid: value.get("pid")?.as_u64()? as u32,
                    mb: value.get("mb")?.as_u64()? as u32,
                    command: value
                        .get("command")
                        .and_then(|text| text.as_str())
                        .unwrap_or("")
                        .to_string(),
                })
            })
            .collect();
    }

    #[cfg(not(windows))]
    {
        let Ok(out) = Command::new("ps")
            .args(["-A", "-o", "pid=,rss=,args="])
            .output()
        else {
            return Vec::new();
        };
        let mut rows: Vec<ProcessInfo> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let mut parts = line.trim_start().splitn(3, char::is_whitespace);
                let pid: u32 = parts.next()?.parse().ok()?;
                let kilobytes: u32 = parts.next()?.parse().ok()?;
                let command = parts.next().unwrap_or("").trim().to_string();
                let name = command
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .rsplit('/')
                    .next()
                    .unwrap_or("")
                    .to_string();

                if name.is_empty() {
                    None
                } else {
                    Some(ProcessInfo {
                        name,
                        pid,
                        mb: kilobytes / 1024,
                        command,
                    })
                }
            })
            .collect();
        rows.sort_by_key(|process| std::cmp::Reverse(process.mb));
        rows.truncate(40);
        rows
    }
}

// ---------------------------------------------------------------------------
// Start at login and config editing
// ---------------------------------------------------------------------------

/// Platform-specific "run at login" toggle, implemented with OS APIs and files only.
pub fn set_autostart(enabled: bool) {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let mut c = std::process::Command::new("reg.exe");
        if enabled {
            let value = format!("\"{}\"", exe.display());
            c.args(["add", key, "/v", "AppGuard", "/t", "REG_SZ", "/d", &value, "/f"]);
        } else {
            c.args(["delete", key, "/v", "AppGuard", "/f"]);
        }
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let _ = c.status();
    }

    #[cfg(target_os = "macos")]
    {
        let agent = dirs::home_dir()
            .map(|h| h.join("Library/LaunchAgents/com.appguard.tray.plist"))
            .unwrap_or_else(|| PathBuf::from("com.appguard.tray.plist"));
        if enabled {
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                 <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
                 <plist version=\"1.0\"><dict>\n\
                 <key>Label</key><string>com.appguard.tray</string>\n\
                 <key>ProgramArguments</key><array><string>{}</string></array>\n\
                 <key>RunAtLoad</key><true/>\n\
                 </dict></plist>\n",
                exe.display()
            );
            let _ = std::fs::create_dir_all(agent.parent().unwrap_or(Path::new(".")));
            let _ = std::fs::write(&agent, xml);
        } else {
            let _ = std::fs::remove_file(&agent);
        }
    }

    #[cfg(target_os = "linux")]
    {
        let entry = dirs::config_dir()
            .map(|d| d.join("autostart/app-guard.desktop"))
            .unwrap_or_else(|| PathBuf::from("app-guard.desktop"));
        if enabled {
            let text = format!(
                "[Desktop Entry]\nType=Application\nName=AppGuard\nExec={}\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            );
            let _ = std::fs::create_dir_all(entry.parent().unwrap_or(Path::new(".")));
            let _ = std::fs::write(&entry, text);
        } else {
            let _ = std::fs::remove_file(&entry);
        }
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let _ = (enabled, exe);
}

pub fn open_in_editor(p: &Path) {
    #[cfg(windows)]
    let result = std::process::Command::new("cmd")
        .args(["/c", "start", "", &format!("\"{}\"", p.display())])
        .spawn();
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(p).spawn();
    #[cfg(target_os = "linux")]
    let result = std::process::Command::new("xdg-open").arg(p).spawn();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let result = (Err(std::io::Error::other("unsupported platform")), 0usize).0;

    if let Err(e) = result {
        eprintln!("could not open {}: {e}", p.display());
    }
}
