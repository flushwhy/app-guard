#![cfg_attr(windows, windows_subsystem = "windows")]

mod config;
mod engine;

use config::{Config, ProcessInfo, WatchedApp};
use engine::EngineEvent;
use std::collections::HashMap;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

// ---------------------------------------------------------------------------
// Events and state
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum UserEvent {
    Menu(MenuEvent),
    Engine { key: String, event: EngineEvent },
    RefreshMenu,
}

struct WatchState {
    child: Child,
    stopping: Option<Instant>,
    snapshot: Option<engine::StatusSnapshot>,
    stop_seen: bool,
}

struct AppMenu {
    status: MenuItem,
    toggle: MenuItem,
    auto_restart: CheckMenuItem,
    restart_engine: MenuItem,
    #[allow(dead_code)] // keeps the menu item alive
    remove: MenuItem,
}

struct MenuHandles {
    status: MenuItem,
    login: CheckMenuItem,
    entries: Vec<(String, ProcessInfo)>,
    apps: HashMap<String, AppMenu>,
    updater: MenuItem,
}

struct App {
    cfg: Config,
    children: HashMap<String, WatchState>,
    crashed: HashMap<String, String>,
    restart_backoff: HashMap<String, engine::RestartBackoff>,
    restart_due: HashMap<String, Instant>,
    tray: TrayIcon,
    #[allow(dead_code)] // keeps the native menu alive
    menu: Menu,
    handles: MenuHandles,
    proxy: EventLoopProxy<UserEvent>,
}

// ---------------------------------------------------------------------------
// Tray icon and menus
// ---------------------------------------------------------------------------

fn make_icon() -> Icon {
    // A 32x32 RGBA shield drawn in memory, so no image file needs to be shipped.
    let size = 32usize;
    let mut pixels = vec![0u8; size * size * 4];

    for row in 0..size {
        for column in 0..size {
            let inside_shield = (column > 4 && column < 28 && row > 5 && row < 23)
                || (column >= 10 && column <= 22 && row >= 23 && row < 28);

            let on_border = inside_shield
                && (column <= 6
                    || column >= 26
                    || row <= 7
                    || row >= 21
                    || (row >= 23 && (column <= 11 || column >= 21)));

            let color = if on_border {
                [24, 96, 196, 255]
            } else if inside_shield {
                [48, 160, 220, 255]
            } else {
                [0, 0, 0, 0]
            };

            let start = (row * size + column) * 4;
            pixels[start..start + 4].copy_from_slice(&color);
        }
    }

    Icon::from_rgba(pixels, size as u32, size as u32).expect("valid icon")
}

fn build_menu(cfg: &Config, processes: &[ProcessInfo]) -> (Menu, MenuHandles) {
    let menu = Menu::new();

    let status = MenuItem::with_id(
        MenuId::new("status"),
        "AppGuard: 0 apps watched",
        false,
        None,
    );
    menu.append(&status).unwrap();
    menu.append(&PredefinedMenuItem::separator()).unwrap();

    let add = Submenu::with_id(MenuId::new("add"), "Add a running app...", true);
    let mut entries = Vec::new();

    for process in processes.iter().take(40) {
        let id = format!("add:{}", process.pid);
        let label = format!(
            "{}  (pid {}) — {} MB",
            process.name, process.pid, process.mb
        );
        let item = MenuItem::with_id(MenuId::new(&id), label, true, None);
        add.append(&item).unwrap();
        entries.push((id, process.clone()));
    }
    menu.append(&add).unwrap();
    menu.append(&PredefinedMenuItem::separator()).unwrap();

    let mut apps = HashMap::new();

    for (index, watched) in cfg.apps.iter().enumerate() {
        let key = config::watch_key(watched);
        let title = match watched.pid {
            Some(pid) if pid > 0 => format!("{}  ({pid})", watched.name),
            _ => watched.name.clone(),
        };

        let submenu = Submenu::with_id(MenuId::new(format!("watch:{index}")), title, true);

        let app_status = MenuItem::with_id(
            MenuId::new(format!("watch:{index}:status")),
            "Stopped",
            false,
            None,
        );
        let toggle = MenuItem::with_id(
            MenuId::new(format!("watch:{index}:toggle")),
            "Start watching",
            true,
            None,
        );
        let auto_restart = CheckMenuItem::with_id(
            MenuId::new(format!("watch:{index}:restart")),
            "Auto-restart (restarts before trim)",
            true,
            watched.auto_restart,
            None,
        );
        let restart_engine = MenuItem::with_id(
            MenuId::new(format!("watch:{index}:restart_engine")),
            "Restart engine",
            false,
            None,
        );
        let remove = MenuItem::with_id(
            MenuId::new(format!("watch:{index}:remove")),
            "Remove",
            true,
            None,
        );

        submenu.append(&app_status).unwrap();
        submenu.append(&toggle).unwrap();
        submenu.append(&restart_engine).unwrap();
        submenu.append(&auto_restart).unwrap();
        submenu.append(&PredefinedMenuItem::separator()).unwrap();
        submenu.append(&remove).unwrap();
        menu.append(&submenu).unwrap();
        apps.insert(
            key,
            AppMenu {
                status: app_status,
                toggle,
                auto_restart,
                restart_engine,
                remove,
            },
        );
    }

    menu.append(&PredefinedMenuItem::separator()).unwrap();
    let edit = MenuItem::with_id(MenuId::new("edit"), "Edit config file...", true, None);
    menu.append(&edit).unwrap();
    let login = CheckMenuItem::with_id(
        MenuId::new("login"),
        "Start at login",
        true,
        cfg.start_at_login,
        None,
    );
    menu.append(&login).unwrap();
    let updater = MenuItem::with_id(
        MenuId::new("update"),
        "Hand off to updater3000",
        cfg.updater3000_enabled,
        None,
    );
    menu.append(&updater).unwrap();
    let quit = MenuItem::with_id(MenuId::new("quit"), "Quit", true, None);
    menu.append(&quit).unwrap();

    let handles = MenuHandles {
        status,
        login,
        entries,
        apps,
        updater,
    };
    (menu, handles)
}

fn refresh(app: &mut App) {
    let watched_count = app.children.len();
    app.handles
        .status
        .set_text(&format!("AppGuard: {watched_count} apps watched"));
    app.handles.login.set_checked(app.cfg.start_at_login);
    app.handles
        .updater
        .set_enabled(app.cfg.updater3000_enabled && app.cfg.updater3000_command.is_some());

    for watched in app.cfg.apps.iter() {
        let key = config::watch_key(watched);
        let Some(handles) = app.handles.apps.get(&key) else {
            continue;
        };

        let state = app.children.get(&key);
        let status_text = if let Some(reason) = app.crashed.get(&key) {
            format!("Engine crashed: {reason}")
        } else if let Some(snapshot) = state.and_then(|item| item.snapshot) {
            let trend = match snapshot.trend {
                engine::Trend::Flat => "flat",
                engine::Trend::Rising => "rising",
                engine::Trend::Spike => "spike",
            };
            format!(
                "RAM {} MB · base {} MB · {trend}",
                snapshot.ram_mb, snapshot.baseline_mb
            )
        } else if state.is_some() {
            "Watching · waiting for memory data".to_string()
        } else {
            "Stopped".to_string()
        };

        handles.status.set_text(&status_text);
        handles.toggle.set_text(if state.is_some() {
            "Stop watching"
        } else {
            "Start watching"
        });
        handles
            .restart_engine
            .set_enabled(state.is_none() && app.crashed.contains_key(&key));
        handles.auto_restart.set_checked(watched.auto_restart);
    }

    #[cfg(target_os = "macos")]
    app.tray
        .set_title((watched_count > 0).then(|| format!("AG:{watched_count}")));
}

fn rebuild_menu(app: &mut App) {
    let processes = config::list_processes();
    let (menu, handles) = build_menu(&app.cfg, &processes);
    app.tray.set_menu(Some(Box::new(menu.clone())));
    app.menu = menu;
    app.handles = handles;
    refresh(app);
}

// ---------------------------------------------------------------------------
// Notifications and app helpers
// ---------------------------------------------------------------------------

fn notify(kind: &str, message: &str) {
    let title = match kind {
        "start" => "AppGuard is now watching",
        "warn" => "Memory warning",
        "trim" => "Memory trimmed",
        "restart" => "App restarted",
        "respawn" => "App is starting again",
        "giveup" => "App keeps crashing",
        "stop" => "AppGuard has stopped",
        "detach" => "App is still running",
        "exit" => "App exited",
        _ => "AppGuard",
    };

    let mut notification = notify_rust::Notification::new();
    notification
        .appname("AppGuard")
        .summary(title)
        .body(message);

    if let Err(error) = notification.show() {
        eprintln!("notification failed: {error}");
    }
}

fn watched_name(app: &App, key: &str) -> String {
    app.cfg
        .apps
        .iter()
        .find(|watched| config::watch_key(watched) == key)
        .map(|watched| watched.name.clone())
        .unwrap_or_else(|| key.to_string())
}

fn start_watch(app: &mut App, key: &str) {
    if app.children.contains_key(key) {
        return;
    }
    let Some(watched) = app
        .cfg
        .apps
        .iter()
        .find(|item| config::watch_key(item) == key)
        .cloned()
    else {
        return;
    };
    match engine::start_watch(&app.cfg, &watched, key, app.proxy.clone()) {
        Ok(child) => {
            app.crashed.remove(key);
            app.restart_due.remove(key);
            app.children.insert(
                key.to_string(),
                WatchState {
                    child,
                    stopping: None,
                    snapshot: None,
                    stop_seen: false,
                },
            );
            refresh(app);
        }
        Err(error) => {
            app.crashed.insert(key.to_string(), error.to_string());
            eprintln!("watcher start failed for {}: {error}", watched.name);
            notify(
                "error",
                &format!(
                    "Could not start the watcher for {}: {}",
                    watched.name, error
                ),
            );
            refresh(app);
        }
    }
}

/// Ask the engine to stop. The watcher is force-closed two seconds later.
fn request_stop(app: &mut App, key: &str) {
    if let Some(state) = app.children.get_mut(key) {
        engine::request_stop(key);
        state.stopping = Some(Instant::now() + Duration::from_secs(7));
    }
}

/// Ask every engine to stop, then close any watcher that is still running.
fn stop_all(app: &mut App) {
    for key in app.children.keys() {
        engine::request_stop(key);
    }
    let deadline = Instant::now() + Duration::from_secs(7);
    while Instant::now() < deadline {
        let all_stopped = app
            .children
            .values_mut()
            .all(|state| state.child.try_wait().ok().flatten().is_some());
        if all_stopped {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    for (_, mut state) in app.children.drain() {
        let _ = state.child.kill();
        let _ = state.child.wait();
    }
}

fn engines_stopped_cleanly(app: &mut App) -> Result<bool, String> {
    let mut all_stopped = true;

    for (key, state) in app.children.iter_mut() {
        match state.child.try_wait() {
            Ok(Some(status)) if status.success() => {}
            Ok(Some(status)) => {
                return Err(format!(
                    "Engine {key} exited with code {}. updater3000 was not started.",
                    status.code().unwrap_or(-1)
                ));
            }
            Ok(None) => all_stopped = false,
            Err(error) => {
                return Err(format!(
                    "Could not check whether engine {key} stopped: {error}. updater3000 was not started."
                ));
            }
        }
    }

    Ok(all_stopped)
}

fn handoff_to_updater(app: &mut App) -> Result<(), String> {
    if !app.cfg.updater3000_enabled {
        return Err("The updater3000 hook is not enabled in the settings.".into());
    }
    let command = app
        .cfg
        .updater3000_command
        .as_deref()
        .filter(|command| !command.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "The updater3000 command is not configured.".to_string())?;

    for key in app.children.keys() {
        engine::request_stop(key);
    }

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if engines_stopped_cleanly(app)? {
            break;
        }
        if Instant::now() >= deadline {
            return Err(
                "One or more app-guard engines did not stop within ten seconds. updater3000 was not started."
                    .into(),
            );
        }
        thread::sleep(Duration::from_millis(100));
    }

    for (key, mut state) in app.children.drain() {
        let _ = state.child.wait();
        let _ = std::fs::remove_file(config::stop_file(&key));
    }
    Command::new(&command)
        .spawn()
        .map_err(|error| format!("Could not start updater3000: {error}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Menu actions
// ---------------------------------------------------------------------------

fn handle_menu(app: &mut App, menu_id: &str) {
    if let Some(process_info) = app
        .handles
        .entries
        .iter()
        .find(|(entry_id, _)| entry_id == menu_id)
        .map(|(_, info)| info.clone())
    {
        let watched = WatchedApp {
            name: process_info.name,
            pid: Some(process_info.pid),
            command: process_info.command,
            auto_restart: false,
            baseline_mb: None,
            enabled: true,
        };
        let key = config::watch_key(&watched);
        if !app
            .cfg
            .apps
            .iter()
            .any(|item| config::watch_key(item) == key)
        {
            app.cfg.apps.push(watched);
            config::save(&app.cfg);
            rebuild_menu(app);
            start_watch(app, &key);
        }
        return;
    }

    let Some((index, action)) = menu_id
        .strip_prefix("watch:")
        .and_then(|rest| rest.split_once(':'))
    else {
        match menu_id {
            "edit" => {
                config::save(&app.cfg);
                config::open_in_editor(&config::path());
            }
            "login" => {
                app.cfg.start_at_login = !app.cfg.start_at_login;
                config::set_autostart(app.cfg.start_at_login);
                config::save(&app.cfg);
                rebuild_menu(app);
            }
            "refresh" => rebuild_menu(app),
            "update" => {
                if let Err(error) = handoff_to_updater(app) {
                    notify("error", &error);
                }
            }
            _ => {}
        }
        return;
    };
    let Ok(index) = index.parse::<usize>() else {
        return;
    };
    let Some(watched) = app.cfg.apps.get(index).cloned() else {
        return;
    };
    let key = config::watch_key(&watched);

    match action {
        "toggle" => {
            if app.children.contains_key(&key) {
                request_stop(app, &key);
            } else {
                app.crashed.remove(&key);
                app.restart_due.remove(&key);
                app.restart_backoff.insert(
                    key.clone(),
                    engine::RestartBackoff::new(3, Duration::from_secs(2)),
                );
                start_watch(app, &key);
            }
        }
        "restart" => {
            watched_auto_restart(app, index, &key);
        }
        "restart_engine" => {
            app.crashed.remove(&key);
            app.restart_due.remove(&key);
            app.restart_backoff.insert(
                key.clone(),
                engine::RestartBackoff::new(3, Duration::from_secs(2)),
            );
            start_watch(app, &key);
        }
        "remove" => {
            request_stop(app, &key);
            app.cfg.apps.remove(index);
            config::save(&app.cfg);
            rebuild_menu(app);
        }
        _ => {}
    }
}

fn watched_auto_restart(app: &mut App, index: usize, key: &str) {
    let Some(watched) = app.cfg.apps.get_mut(index) else {
        return;
    };
    watched.auto_restart = !watched.auto_restart;
    let enabled = watched.auto_restart;
    let name = watched.name.clone();
    config::save(&app.cfg);
    refresh(app);
    if let Some(mut state) = app.children.remove(key) {
        // Force-restart only the watcher. A graceful stop would also close the
        // supervised app, which the user did not ask for when toggling a setting.
        let _ = state.child.kill();
        let _ = state.child.wait();
        start_watch(app, key);
    }
    let setting = if enabled { "enabled" } else { "disabled" };
    let next_action = if enabled { "restart" } else { "trim" };
    notify(
        "info",
        &format!("Auto-restart {setting} for {name}. The next action will {next_action}."),
    );
}

fn handle_engine_event(app: &mut App, key: &str, event: EngineEvent) {
    match event {
        EngineEvent::Line { kind, message } => match kind.as_str() {
            "status" => {
                if let Some(state) = app.children.get_mut(key) {
                    state.snapshot = engine::parse_status(&message);
                }
                refresh(app);
            }
            "stop" => {
                if let Some(state) = app.children.get_mut(key) {
                    state.stop_seen = true;
                }
            }
            "baseline" => {
                if let Some(megabytes) = message
                    .split_whitespace()
                    .find_map(|word| word.trim_end_matches("MB").parse::<u32>().ok())
                {
                    if let Some(watched) = app
                        .cfg
                        .apps
                        .iter_mut()
                        .find(|item| config::watch_key(item) == key)
                    {
                        watched.baseline_mb = Some(megabytes);
                        config::save(&app.cfg);
                    }
                }
            }
            _ => notify(&kind, &format!("{}: {}", watched_name(app, key), message)),
        },
        EngineEvent::Exited => {
            let expected_stop = app
                .children
                .get(key)
                .is_some_and(|state| state.stop_seen || state.stopping.is_some())
                || config::stop_file(key).exists();
            let mut exit_status = app
                .children
                .get_mut(key)
                .and_then(|state| state.child.try_wait().ok().flatten());
            if exit_status.is_none() {
                if let Some(state) = app.children.get_mut(key) {
                    let _ = state.child.kill();
                    exit_status = state.child.wait().ok();
                }
            }
            let crashed = engine::unexpected_exit(exit_status, expected_stop);
            app.children.remove(key);
            let _ = std::fs::remove_file(config::stop_file(key));

            if crashed {
                let reason = match exit_status {
                    Some(status) if !status.success() => {
                        format!("exit code {}", status.code().unwrap_or(-1))
                    }
                    Some(_) => "engine exited without a stop request".to_string(),
                    None => "engine stopped unexpectedly".to_string(),
                };
                app.crashed.insert(key.to_string(), reason.clone());
                notify(
                    "giveup",
                    &format!(
                        "{}: {reason}. Choose Restart engine to try again.",
                        watched_name(app, key)
                    ),
                );

                if app.cfg.auto_restart_engine {
                    let backoff = app
                        .restart_backoff
                        .entry(key.to_string())
                        .or_insert_with(|| engine::RestartBackoff::new(3, Duration::from_secs(2)));
                    if let Some(delay) = backoff.next_delay() {
                        app.restart_due
                            .insert(key.to_string(), Instant::now() + delay);
                        notify(
                            "respawn",
                            &format!(
                                "{}: retrying in {} seconds.",
                                watched_name(app, key),
                                delay.as_secs()
                            ),
                        );
                    } else {
                        notify(
                            "giveup",
                            &format!(
                                "{}: automatic engine restart limit reached.",
                                watched_name(app, key)
                            ),
                        );
                    }
                }
            } else {
                app.crashed.remove(key);
                app.restart_due.remove(key);
            }
            refresh(app);
        }
    }
}

struct TrayApp {
    app: Option<App>,
    proxy: EventLoopProxy<UserEvent>,
}

impl ApplicationHandler<UserEvent> for TrayApp {
    fn resumed(&mut self, _elwt: &ActiveEventLoop) {
        if self.app.is_some() {
            return;
        }
        let cfg = config::load();
        let mut app = App {
            cfg,
            children: HashMap::new(),
            crashed: HashMap::new(),
            restart_backoff: HashMap::new(),
            restart_due: HashMap::new(),
            tray: TrayIconBuilder::new()
                .with_icon(make_icon())
                .with_tooltip("AppGuard")
                .with_menu(Box::new(Menu::new()))
                // We refresh the process list and open the menu explicitly on click,
                // so the native auto-popup would race with that refresh.
                .with_menu_on_left_click(false)
                .with_menu_on_right_click(false)
                .build()
                .expect("tray icon"),
            menu: Menu::new(),
            handles: MenuHandles {
                status: MenuItem::with_id(MenuId::new("status"), "AppGuard", false, None),
                login: CheckMenuItem::with_id(
                    MenuId::new("login"),
                    "Start at login",
                    true,
                    false,
                    None,
                ),
                entries: Vec::new(),
                apps: HashMap::new(),
                updater: MenuItem::with_id(
                    MenuId::new("update"),
                    "Hand off to updater3000",
                    false,
                    None,
                ),
            },
            proxy: self.proxy.clone(),
        };
        rebuild_menu(&mut app);
        let keys: Vec<String> = app
            .cfg
            .apps
            .iter()
            .filter(|w| w.enabled)
            .map(config::watch_key)
            .collect();
        for key in keys {
            start_watch(&mut app, &key);
        }
        self.app = Some(app);
    }

    fn window_event(&mut self, _elwt: &ActiveEventLoop, _window_id: WindowId, _event: WindowEvent) {
    }

    fn user_event(&mut self, elwt: &ActiveEventLoop, event: UserEvent) {
        let Some(app) = self.app.as_mut() else { return };
        match event {
            UserEvent::Menu(menu_event) => {
                if menu_event.id == "quit" {
                    stop_all(app);
                    elwt.exit();
                } else {
                    handle_menu(app, menu_event.id.0.as_str());
                }
            }
            UserEvent::Engine { key, event } => handle_engine_event(app, &key, event),
            UserEvent::RefreshMenu => {
                // Refresh only when the tray icon is clicked, so the process list is current.
                rebuild_menu(app);
                // Native click-to-open is disabled above; open the refreshed menu here.
                #[cfg(any(windows, target_os = "macos"))]
                app.tray.show_menu();
            }
        }
    }

    fn about_to_wait(&mut self, elwt: &ActiveEventLoop) {
        let Some(app) = self.app.as_mut() else { return };
        let next_stop = app
            .children
            .values()
            .filter_map(|state| state.stopping)
            .min();
        let next_restart = app.restart_due.values().copied().min();
        let next = next_stop.into_iter().chain(next_restart).min();
        elwt.set_control_flow(match next {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        });
        let due_restarts: Vec<String> = app
            .restart_due
            .iter()
            .filter(|(_, deadline)| Instant::now() >= **deadline)
            .map(|(key, _)| key.clone())
            .collect();
        for key in due_restarts {
            app.restart_due.remove(&key);
            app.crashed.remove(&key);
            start_watch(app, &key);
        }
        if let Some(deadline) = next_stop {
            if Instant::now() >= deadline {
                let keys: Vec<String> = app
                    .children
                    .iter()
                    .filter(|(_, state)| {
                        state
                            .stopping
                            .is_some_and(|deadline| Instant::now() >= deadline)
                    })
                    .map(|(key, _)| key.clone())
                    .collect();
                for key in keys {
                    if let Some(mut state) = app.children.remove(&key) {
                        let _ = state.child.kill();
                        let _ = state.child.wait();
                    }
                }
                refresh(app);
            }
        }
    }

    fn exiting(&mut self, _elwt: &ActiveEventLoop) {
        if let Some(app) = self.app.as_mut() {
            stop_all(app);
        }
    }
}

// ---------------------------------------------------------------------------
// Start-up
// ---------------------------------------------------------------------------

fn main() {
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .expect("event loop");

    let menu_proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    }));

    let tray_proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |event| {
        // Ignore hover/move/leave: a process scan on every mouse event makes the UI unusable.
        if matches!(
            event,
            TrayIconEvent::Click { .. } | TrayIconEvent::DoubleClick { .. }
        ) {
            let _ = tray_proxy.send_event(UserEvent::RefreshMenu);
        }
    }));

    let mut handler = TrayApp {
        app: None,
        proxy: event_loop.create_proxy(),
    };
    if let Err(error) = event_loop.run_app(&mut handler) {
        eprintln!("event loop error: {error}");
    }
}