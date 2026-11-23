#![cfg_attr(windows, windows_subsystem = "windows")]

mod config;
mod engine;

use config::{Config, ProcessInfo, WatchedApp};
use engine::EngineEvent;
use std::collections::HashMap;
use std::process::Child;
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

#[derive(Debug)]
pub enum UserEvent {
    Menu(MenuEvent),
    Engine { key: String, event: EngineEvent },
    RefreshMenu,
}

struct WatchState {
    child: Child,
    stopping: Option<Instant>,
    last_mb: Option<u32>,
}

struct AppMenu {
    status: MenuItem,
    toggle: MenuItem,
    auto_restart: CheckMenuItem,
    #[allow(dead_code)] // keeps the menu item alive
    remove: MenuItem,
}

struct MenuHandles {
    status: MenuItem,
    login: CheckMenuItem,
    entries: Vec<(String, ProcessInfo)>,
    apps: HashMap<String, AppMenu>,
}

struct App {
    cfg: Config,
    children: HashMap<String, WatchState>,
    tray: TrayIcon,
    #[allow(dead_code)] // keeps the native menu alive
    menu: Menu,
    handles: MenuHandles,
    proxy: EventLoopProxy<UserEvent>,
}

fn make_icon() -> Icon {
    // 32x32 RGBA shield-ish mark generated in memory: no asset file to ship.
    let n = 32usize;
    let mut rgba = vec![0u8; n * n * 4];
    for y in 0..n {
        for x in 0..n {
            let inside = (x > 4 && x < 28 && y > 5 && y < 23)
                || (x >= 10 && x <= 22 && y >= 23 && y < 28);
            let border = inside
                && (x <= 6 || x >= 26 || y <= 7 || y >= 21 || (y >= 23 && (x <= 11 || x >= 21)));
            let i = (y * n + x) * 4;
            let (r, g, b, a) = if border {
                (24, 96, 196, 255)
            } else if inside {
                (48, 160, 220, 255)
            } else {
                (0, 0, 0, 0)
            };
            rgba[i..i + 4].copy_from_slice(&[r, g, b, a]);
        }
    }
    Icon::from_rgba(rgba, n as u32, n as u32).expect("valid icon")
}

fn build_menu(cfg: &Config, processes: &[ProcessInfo]) -> (Menu, MenuHandles) {
    let menu = Menu::new();
    let status = MenuItem::with_id(MenuId::new("status"), "AppGuard: 0 watching", false, None);
    menu.append(&status).unwrap();
    menu.append(&PredefinedMenuItem::separator()).unwrap();

    let add = Submenu::with_id(MenuId::new("add"), "Add running app...", true);
    let mut entries = Vec::new();
    for p in processes.iter().take(40) {
        let id = format!("add:{}", p.pid);
        let label = format!("{}  (pid {}) — {} MB", p.name, p.pid, p.mb);
        let item = MenuItem::with_id(MenuId::new(&id), label, true, None);
        add.append(&item).unwrap();
        entries.push((id, p.clone()));
    }
    menu.append(&add).unwrap();
    menu.append(&PredefinedMenuItem::separator()).unwrap();

    let mut apps = HashMap::new();
    for (i, watched) in cfg.apps.iter().enumerate() {
        let key = config::watch_key(watched);
        let title = match watched.pid {
            Some(pid) if pid > 0 => format!("{}  ({pid})", watched.name),
            _ => watched.name.clone(),
        };
        let sub = Submenu::with_id(MenuId::new(format!("watch:{i}")), title, true);
        let app_status = MenuItem::with_id(
            MenuId::new(format!("watch:{i}:status")),
            "Stopped",
            false,
            None,
        );
        let toggle = MenuItem::with_id(
            MenuId::new(format!("watch:{i}:toggle")),
            "Start watching",
            true,
            None,
        );
        let auto_restart = CheckMenuItem::with_id(
            MenuId::new(format!("watch:{i}:restart")),
            "Auto-restart (restarts before trim)",
            true,
            watched.auto_restart,
            None,
        );
        let remove = MenuItem::with_id(
            MenuId::new(format!("watch:{i}:remove")),
            "Remove",
            true,
            None,
        );
        sub.append(&app_status).unwrap();
        sub.append(&toggle).unwrap();
        sub.append(&auto_restart).unwrap();
        sub.append(&PredefinedMenuItem::separator()).unwrap();
        sub.append(&remove).unwrap();
        menu.append(&sub).unwrap();
        apps.insert(
            key,
            AppMenu {
                status: app_status,
                toggle,
                auto_restart,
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
    let quit = MenuItem::with_id(MenuId::new("quit"), "Quit", true, None);
    menu.append(&quit).unwrap();

    (menu, MenuHandles { status, login, entries, apps })
}

fn refresh(app: &mut App) {
    let n = app.children.len();
    app.handles
        .status
        .set_text(&format!("AppGuard: {n} watching"));
    app.handles.login.set_checked(app.cfg.start_at_login);

    for (i, watched) in app.cfg.apps.iter().enumerate() {
        let key = config::watch_key(watched);
        let Some(handles) = app.handles.apps.get(&key) else { continue };
        let state = app.children.get(&key);
        let text = match state.and_then(|s| s.last_mb) {
            Some(mb) => format!("Watching — {mb} MB"),
            None if state.is_some() => "Watching...".to_string(),
            _ => "Stopped".to_string(),
        };
        handles.status.set_text(&text);
        handles
            .toggle
            .set_text(if state.is_some() { "Stop watching" } else { "Start watching" });
        handles.auto_restart.set_checked(watched.auto_restart);
        let _ = i;
    }

    #[cfg(target_os = "macos")]
    app.tray
        .set_title((n > 0).then(|| format!("AG:{n}")));
}

fn rebuild_menu(app: &mut App) {
    let processes = config::list_processes();
    let (menu, handles) = build_menu(&app.cfg, &processes);
    app.tray.set_menu(Some(Box::new(menu.clone())));
    app.menu = menu;
    app.handles = handles;
    refresh(app);
}

fn notify(kind: &str, message: &str) {
    let title = match kind {
        "start" => "AppGuard attached",
        "warn" => "Memory warning",
        "trim" => "Working set trimmed",
        "restart" => "App restarted",
        "respawn" => "Respawning app",
        "giveup" => "App keeps crashing",
        "stop" => "AppGuard stopped",
        "detach" => "App still running",
        "exit" => "App exited",
        _ => "AppGuard",
    };
    let mut n = notify_rust::Notification::new();
    n.appname("AppGuard").summary(title).body(message);
    if let Err(e) = n.show() {
        eprintln!("notification failed: {e}");
    }
}

fn watched_name(app: &App, key: &str) -> String {
    app.cfg
        .apps
        .iter()
        .find(|w| config::watch_key(w) == key)
        .map(|w| w.name.clone())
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
        .find(|w| config::watch_key(w) == key)
        .cloned()
    else {
        return;
    };
    match engine::start_watch(&app.cfg, &watched, key, app.proxy.clone()) {
        Ok(child) => {
            app.children.insert(
                key.to_string(),
                WatchState {
                    child,
                    stopping: None,
                    last_mb: None,
                },
            );
            refresh(app);
        }
        Err(e) => {
            eprintln!("engine start failed for {}: {e}", watched.name);
            notify("error", &format!("Could not start app_guard for {}: {e}", watched.name))
        }
    }
}

fn request_stop(app: &mut App, key: &str) {
    if let Some(state) = app.children.get_mut(key) {
        engine::stop(key);
        state.stopping = Some(Instant::now() + Duration::from_secs(2));
    }
}

fn stop_all(app: &mut App) {
    for key in app.children.keys() {
        engine::stop(key);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let done = app
            .children
            .values_mut()
            .all(|s| s.child.try_wait().ok().flatten().is_some());
        if done {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    for (_, mut state) in app.children.drain() {
        let _ = state.child.kill();
        let _ = state.child.wait();
    }
}

fn handle_menu(app: &mut App, id: &str) {
    if let Some(info) = app
        .handles
        .entries
        .iter()
        .find(|(entry_id, _)| entry_id == id)
        .map(|(_, info)| info.clone())
    {
        let watched = WatchedApp {
            name: info.name,
            pid: Some(info.pid),
            command: info.command,
            auto_restart: false,
            baseline_mb: None,
            enabled: true,
        };
        let key = config::watch_key(&watched);
        if !app.cfg.apps.iter().any(|w| config::watch_key(w) == key) {
            app.cfg.apps.push(watched);
            config::save(&app.cfg);
            rebuild_menu(app);
            start_watch(app, &key);
        }
        return;
    }

    let Some((index, action)) = id.strip_prefix("watch:").and_then(|s| s.split_once(':')) else {
        match id {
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
            _ => {}
        }
        return;
    };
    let Ok(index) = index.parse::<usize>() else { return };
    let Some(watched) = app.cfg.apps.get(index).cloned() else { return };
    let key = config::watch_key(&watched);

    match action {
        "toggle" => {
            if app.children.contains_key(&key) {
                request_stop(app, &key);
            } else {
                start_watch(app, &key);
            }
        }
        "restart" => {
            watched_auto_restart(app, index, &key);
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
    let Some(watched) = app.cfg.apps.get_mut(index) else { return };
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
    notify(
        "info",
        &format!(
            "Auto-restart {} for {}; the next adaptive action will {} instead of trim",
            if enabled { "enabled" } else { "disabled" },
            name,
            if enabled { "restart" } else { "trim" }
        ),
    );
}

fn handle_engine_event(app: &mut App, key: &str, event: EngineEvent) {
    match event {
        EngineEvent::Line { kind, message } => match kind.as_str() {
            "status" => {
                if let Some(state) = app.children.get_mut(key) {
                    state.last_mb = message.parse::<u32>().ok();
                }
                refresh(app);
            }
            "baseline" => {
                if let Some(mb) = message
                    .split_whitespace()
                    .find_map(|word| word.trim_end_matches("MB").parse::<u32>().ok())
                {
                    if let Some(watched) = app
                        .cfg
                        .apps
                        .iter_mut()
                        .find(|w| config::watch_key(w) == key)
                    {
                        watched.baseline_mb = Some(mb);
                        config::save(&app.cfg);
                    }
                }
            }
            _ => notify(&kind, &format!("{}: {}", watched_name(app, key), message)),
        },
        EngineEvent::Exited => {
            app.children.remove(key);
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
                login: CheckMenuItem::with_id(MenuId::new("login"), "Start at login", true, false, None),
                entries: Vec::new(),
                apps: HashMap::new(),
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

    fn window_event(
        &mut self,
        _elwt: &ActiveEventLoop,
        _window_id: WindowId,
        _event: WindowEvent,
    ) {
    }

    fn user_event(&mut self, elwt: &ActiveEventLoop, event: UserEvent) {
        let Some(app) = self.app.as_mut() else { return };
        match event {
            UserEvent::Menu(e) => {
                if e.id == "quit" {
                    stop_all(app);
                    elwt.exit();
                } else {
                    handle_menu(app, e.id.0.as_str());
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
        let next = app.children.values().filter_map(|s| s.stopping).min();
        elwt.set_control_flow(match next {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        });
        if let Some(deadline) = next {
            if Instant::now() >= deadline {
                let keys: Vec<String> = app
                    .children
                    .iter()
                    .filter(|(_, s)| s.stopping.is_some_and(|d| Instant::now() >= d))
                    .map(|(k, _)| k.clone())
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
    if let Err(e) = event_loop.run_app(&mut handler) {
        eprintln!("event loop error: {e}");
    }
}
