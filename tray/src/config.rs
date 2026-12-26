use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------------------
// Saved settings
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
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
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Version of the saved settings format. Missing values mean version one.
    pub schema_version: u32,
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
    /// Restart a failed engine a few times with a bounded delay. Off by default.
    pub auto_restart_engine: bool,
    /// Optional updater3000 command. It is only used when explicitly enabled.
    pub updater3000_enabled: bool,
    pub updater3000_command: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: 1,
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
            auto_restart_engine: false,
            updater3000_enabled: false,
            updater3000_command: None,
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

pub struct ConfigLoad {
    pub config: Config,
    pub warnings: Vec<String>,
}

impl Config {
    pub fn from_json(text: &str) -> ConfigLoad {
        let mut warnings = Vec::new();
        let mut value: serde_json::Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                warnings.push(format!(
                    "Could not read settings: {error}. Safe defaults are in use."
                ));
                return ConfigLoad {
                    config: Config::default(),
                    warnings,
                };
            }
        };

        if let Some(object) = value.as_object_mut() {
            let known_keys = [
                "schema_version",
                "apps",
                "app",
                "args",
                "trim_mb",
                "notify_mb",
                "restart_mb",
                "sustain",
                "every",
                "respawn",
                "start_at_login",
                "engine",
                "auto_restart_engine",
                "updater3000_enabled",
                "updater3000_command",
            ];
            let unknown_keys: Vec<String> = object
                .keys()
                .filter(|key| !known_keys.contains(&key.as_str()))
                .cloned()
                .collect();
            for key in unknown_keys {
                object.remove(&key);
                warnings.push(format!("Unknown setting '{key}' was ignored."));
            }

            if let Some(apps) = object
                .get_mut("apps")
                .and_then(serde_json::Value::as_array_mut)
            {
                for (index, app) in apps.iter_mut().enumerate() {
                    if let Some(app) = app.as_object_mut() {
                        let known_app_keys = [
                            "name",
                            "pid",
                            "command",
                            "auto_restart",
                            "baseline_mb",
                            "enabled",
                        ];
                        let unknown_app_keys: Vec<String> = app
                            .keys()
                            .filter(|key| !known_app_keys.contains(&key.as_str()))
                            .cloned()
                            .collect();
                        for key in unknown_app_keys {
                            app.remove(&key);
                            warnings.push(format!(
                                "Unknown setting '{key}' in watched app {} was ignored.",
                                index + 1
                            ));
                        }

                        let invalid_baseline = app
                            .get("baseline_mb")
                            .and_then(serde_json::Value::as_i64)
                            .is_some_and(|value| value < 0)
                            || app
                                .get("baseline_mb")
                                .and_then(serde_json::Value::as_u64)
                                .is_some_and(|value| value > 1_000_000);
                        if invalid_baseline {
                            app.insert("baseline_mb".into(), serde_json::Value::Null);
                            warnings.push(format!(
                                "The saved memory baseline for watched app {} is out of range. It was cleared.",
                                index + 1
                            ));
                        }

                        let invalid_pid = app
                            .get("pid")
                            .and_then(serde_json::Value::as_i64)
                            .is_some_and(|value| value <= 0)
                            || app
                                .get("pid")
                                .and_then(serde_json::Value::as_u64)
                                .is_some_and(|value| value > u32::MAX as u64);
                        if invalid_pid {
                            app.insert("pid".into(), serde_json::Value::Null);
                            warnings.push(format!(
                                "The saved process id for watched app {} is invalid. It was cleared.",
                                index + 1
                            ));
                        }
                    }
                }
            }

            for (key, default) in [
                ("every", Config::default().every),
                ("sustain", Config::default().sustain),
                ("respawn", Config::default().respawn),
                ("trim_mb", Config::default().trim_mb),
                ("notify_mb", Config::default().notify_mb),
                ("restart_mb", Config::default().restart_mb),
            ] {
                let invalid = object
                    .get(key)
                    .and_then(serde_json::Value::as_i64)
                    .is_some_and(|number| number < 0)
                    || object
                        .get(key)
                        .and_then(serde_json::Value::as_u64)
                        .is_some_and(|number| number > u32::MAX as u64);
                if invalid {
                    warnings.push(format!(
                        "The {key} value is out of range. Its safe default is in use."
                    ));
                    object.insert(key.into(), serde_json::json!(default));
                }
            }
        }

        let mut config: Config = match serde_json::from_value(value) {
            Ok(config) => config,
            Err(error) => {
                warnings.push(format!(
                    "Could not read settings: {error}. Safe defaults are in use."
                ));
                return ConfigLoad {
                    config: Config::default(),
                    warnings,
                };
            }
        };

        if config.schema_version != 1 {
            warnings.push(format!(
                "Settings schema version {} is not supported. Version one defaults are in use.",
                config.schema_version
            ));
            config.schema_version = 1;
        }

        if config.every == 0 || config.every > 3600 {
            warnings.push(
                "The polling interval must be between 1 and 3600 seconds. The default is in use."
                    .into(),
            );
            config.every = Config::default().every;
        }
        if config.sustain == 0 || config.sustain > 86_400 {
            warnings.push(
                "The sustain time must be between 1 and 86400 seconds. The default is in use."
                    .into(),
            );
            config.sustain = Config::default().sustain;
        }
        if config.respawn > 20 {
            warnings
                .push("The engine restart limit cannot exceed 20. The default is in use.".into());
            config.respawn = Config::default().respawn;
        }
        for (name, value, default) in [
            ("trim threshold", config.trim_mb, 0),
            ("warning threshold", config.notify_mb, 3000),
            ("restart threshold", config.restart_mb, 4000),
        ] {
            if value > 1_000_000 {
                warnings.push(format!(
                    "The {name} is too large. Its safe default is in use."
                ));
                match name {
                    "trim threshold" => config.trim_mb = default,
                    "warning threshold" => config.notify_mb = default,
                    _ => config.restart_mb = default,
                }
            }
        }

        let mut valid_apps = Vec::new();
        for mut app in config.apps.drain(..) {
            if app.name.trim().is_empty() {
                warnings.push("A watched app has an empty name and was skipped.".into());
            } else {
                if app.baseline_mb.is_some_and(|value| value > 1_000_000) {
                    warnings.push(format!(
                        "The saved memory baseline for {} is out of range. It was cleared.",
                        app.name
                    ));
                    app.baseline_mb = None;
                }
                valid_apps.push(app);
            }
        }
        config.apps = valid_apps;

        if config.updater3000_enabled
            && config
                .updater3000_command
                .as_deref()
                .is_none_or(|command| command.trim().is_empty())
        {
            warnings.push(
                "updater3000 is enabled but has no command. The updater hook is disabled.".into(),
            );
            config.updater3000_enabled = false;
        }

        ConfigLoad { config, warnings }
    }
}

pub fn load() -> Config {
    let file_path = path();
    let text = match std::fs::read_to_string(&file_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Config::default(),
        Err(error) => {
            eprintln!(
                "Could not read {}: {error}. Safe defaults are in use.",
                file_path.display()
            );
            return Config::default();
        }
    };
    let loaded = Config::from_json(&text);
    for warning in loaded.warnings {
        eprintln!("Settings warning: {warning}");
    }
    loaded.config
}

pub fn save(cfg: &Config) {
    let file_path = path();
    if let Some(parent) = file_path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!(
                "Could not create settings folder {}: {error}",
                parent.display()
            );
            return;
        }
    }
    match serde_json::to_string_pretty(cfg) {
        Ok(text) => {
            if let Err(error) = std::fs::write(&file_path, text) {
                eprintln!(
                    "Could not save settings to {}: {error}",
                    file_path.display()
                );
            }
        }
        Err(error) => eprintln!("Could not encode settings: {error}"),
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
        let Ok(out) = c.output() else {
            return Vec::new();
        };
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
            c.args([
                "add", key, "/v", "AppGuard", "/t", "REG_SZ", "/d", &value, "/f",
            ]);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_schema_version_uses_version_one() {
        let loaded = Config::from_json(r#"{"apps":[],"every":5}"#);
        assert_eq!(loaded.config.schema_version, 1);
        assert!(loaded.warnings.is_empty());
    }

    #[test]
    fn unknown_keys_are_reported_and_ignored() {
        let loaded = Config::from_json(r#"{"every":9,"unknown_setting":true}"#);
        assert!(!loaded.warnings.is_empty());
        assert_eq!(loaded.config.every, 9);
    }

    #[test]
    fn malformed_json_is_reported_without_panicking() {
        let loaded = Config::from_json("{ this is not json");
        assert!(!loaded.warnings.is_empty());
        assert_eq!(loaded.config.schema_version, 1);
    }

    #[test]
    fn unknown_watched_app_keys_are_reported_and_ignored() {
        let loaded = Config::from_json(r#"{"apps":[{"name":"editor","unknown_app_option":true}]}"#);
        assert_eq!(loaded.config.apps.len(), 1);
        assert_eq!(loaded.config.apps[0].name, "editor");
        assert!(loaded
            .warnings
            .iter()
            .any(|warning| warning.contains("unknown_app_option")));
    }

    #[test]
    fn invalid_saved_baseline_is_cleared_without_dropping_the_app() {
        let loaded = Config::from_json(r#"{"apps":[{"name":"editor","baseline_mb":1000001}]}"#);
        assert_eq!(loaded.config.apps.len(), 1);
        assert_eq!(loaded.config.apps[0].baseline_mb, None);
        assert!(!loaded.warnings.is_empty());
    }

    #[test]
    fn updater_hook_needs_an_explicit_command() {
        let loaded = Config::from_json(r#"{"updater3000_enabled":true}"#);
        assert!(!loaded.config.updater3000_enabled);
        assert!(!loaded.warnings.is_empty());
    }

    #[test]
    fn invalid_values_are_replaced_with_safe_defaults() {
        let loaded =
            Config::from_json(r#"{"every":0,"sustain":-1,"notify_mb":-4,"apps":[{"name":"  "}]}"#);
        assert!(loaded.warnings.len() >= 4);
        assert_eq!(loaded.config.every, Config::default().every);
        assert_eq!(loaded.config.sustain, Config::default().sustain);
        assert!(loaded.config.apps.is_empty());
    }
}