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
        let remove = MenuItem::with_id(
            MenuId::new(format!("watch:{index}:remove")),
            "Remove",
            true,
            None,
        );

        submenu.append(&app_status).unwrap();
        submenu.append(&toggle).unwrap();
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

    let handles = MenuHandles {
        status,
        login,
        entries,
        apps,
    };
    (menu, handles)
}

fn refresh(app: &mut App) {
    let watched_count = app.children.len();
    app.handles.status.set_text(&format!(
        "AppGuard: {watched_count} apps watched"
    ));
    app.handles.login.set_checked(app.cfg.start_at_login);

    for watched in app.cfg.apps.iter() {
        let key = config::watch_key(watched);
        let Some(handles) = app.handles.apps.get(&key) else {
            continue;
        };

        let state = app.children.get(&key);
        let status_text = match state.and_then(|item| item.last_mb) {
            Some(megabytes) => format!("Watching, {megabytes} MB used"),
            None if state.is_some() => "Watching, waiting for memory data".to_string(),
            _ => "Stopped".to_string(),
        };

        handles.status.set_text(&status_text);
        handles.toggle.set_text(if state.is_some() {
            "Stop watching"
        } else {
            "Start watching"
        });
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
    notification.appname("AppGuard").summary(title).body(message);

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
        Err(error) => {
            eprintln!("watcher start failed for {}: {error}", watched.name);
            notify(
                "error",
                &format!(
                    "Could not start the watcher for {}: {}",
                    watched.name, error
                ),
            );
        }
    }
}

/// Ask the engine to stop. The watcher is force-closed two seconds later.
fn request_stop(app: &mut App, key: &str) {
    if let Some(state) = app.children.get_mut(key) {
        engine::stop(key);
        state.stopping = Some(Instant::now() + Duration::from_secs(2));
    }
}

/// Ask every engine to stop, then close any watcher that is still running.
fn stop_all(app: &mut App) {
    for key in app.children.keys() {
        engine::stop(key);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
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
        &format!(
            "Auto-restart {setting} for {name}. The next action will {next_action}."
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
                login: CheckMenuItem::with_id(
                    MenuId::new("login"),
                    "Start at login",
                    true,
                    false,
                    None,
                ),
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
        let next = app
            .children
            .values()
            .filter_map(|state| state.stopping)
            .min();
        elwt.set_control_flow(match next {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        });
        if let Some(deadline) = next {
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
