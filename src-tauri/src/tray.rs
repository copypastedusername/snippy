//! System tray icon and menu.

use crate::config::{CaptureMode, Config, Hotkeys};
use crate::{autostart, capture, commands, overlay, AppState};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, Wry};

const MODES: [(CaptureMode, &str); 4] = [
    (CaptureMode::Rectangle, "Rectangular snip"),
    (CaptureMode::Freeform, "Free-form snip"),
    (CaptureMode::Window, "Window snip"),
    (CaptureMode::Fullscreen, "Full-screen snip"),
];

/// Menu items whose text or state follows the configuration.
#[derive(Clone)]
pub struct TrayHandles {
    modes: Vec<(CaptureMode, MenuItem<Wry>)>,
    autostart: CheckMenuItem<Wry>,
    menu: Menu<Wry>,
    /// "Update to Snippy X", at the top of the menu while an update is waiting.
    update: MenuItem<Wry>,
    update_separator: PredefinedMenuItem<Wry>,
    update_shown: bool,
}

pub fn setup(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let config = app.state::<AppState>().config()?;
    let new_snip = MenuItem::with_id(app, "new_snip", "New snip", true, None::<&str>)?;
    let modes = MODES
        .iter()
        .map(|&(mode, label)| {
            let text = shortcut_label(label, shown_binding(&config, mode));
            MenuItem::with_id(app, mode.as_str(), text, true, None::<&str>).map(|item| (mode, item))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let open_folder = MenuItem::with_id(
        app,
        "open_folder",
        "Open screenshots folder",
        true,
        None::<&str>,
    )?;
    let open_settings = MenuItem::with_id(app, "open_settings", "Settings", true, None::<&str>)?;
    let autostart_item = CheckMenuItem::with_id(
        app,
        "autostart",
        "Start with Windows",
        true,
        // Filled in from a worker thread: reading the logon task runs `schtasks`, which must not
        // hold up startup.
        false,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(app, "quit", "Quit Snippy", true, None::<&str>)?;
    let update = MenuItem::with_id(app, "install_update", "Update Snippy", true, None::<&str>)?;
    let update_separator = PredefinedMenuItem::separator(app)?;

    let menu = Menu::new(app)?;
    menu.append(&new_snip)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    for (_, item) in &modes {
        menu.append(item)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&open_folder)?;
    menu.append(&open_settings)?;
    menu.append(&autostart_item)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&quit)?;

    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or_else(|| std::io::Error::other("Application icon is unavailable"))?;
    TrayIconBuilder::new()
        .icon(icon)
        .menu(&menu)
        .tooltip("Snippy")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| on_menu(app, event.id.as_ref()))
        .on_tray_icon_event(|tray, event| {
            let activate = matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            );
            if activate {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;

    *crate::lock(&app.state::<AppState>().tray, "tray")? = Some(TrayHandles {
        modes,
        autostart: autostart_item,
        menu,
        update,
        update_separator,
        update_shown: false,
    });
    Ok(())
}

fn clone_handles(app: &tauri::AppHandle) -> Option<TrayHandles> {
    match crate::lock(&app.state::<AppState>().tray, "tray") {
        Ok(tray) => tray.clone(),
        Err(error) => {
            log::warn!("{error}");
            None
        }
    }
}

/// Shows the current hotkeys next to the capture modes.
pub fn refresh_hotkeys(app: &tauri::AppHandle) {
    let Ok(config) = app.state::<AppState>().config() else {
        return;
    };
    let Some(handles) = clone_handles(app) else {
        return;
    };
    for ((mode, item), (_, label)) in handles.modes.iter().zip(MODES) {
        let text = shortcut_label(label, shown_binding(&config, *mode));
        if let Err(error) = item.set_text(text) {
            log::warn!("Could not update the tray menu: {error}");
        }
    }
}

/// Shows "Update to Snippy X" at the top of the menu while `version` is offered, so an update
/// whose pop-up was missed stays one click away; removes it otherwise.
pub fn refresh_update(app: &tauri::AppHandle, version: Option<String>) {
    // Serialise concurrent background/manual checks without holding `AppState.tray` across menu IPC.
    static UPDATE_MENU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = UPDATE_MENU_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(handles) = clone_handles(app) else {
        return;
    };
    match version {
        Some(version) => {
            if let Err(error) = handles
                .update
                .set_text(format!("Update to Snippy {version}"))
            {
                log::warn!("Could not update the tray menu: {error}");
                return;
            }
            if handles.update_shown {
                return;
            }
            if let Err(error) = handles.menu.insert(&handles.update, 0) {
                log::warn!("Could not update the tray menu: {error}");
                return;
            }
            if let Err(error) = handles.menu.insert(&handles.update_separator, 1) {
                let _ = handles.menu.remove(&handles.update);
                log::warn!("Could not update the tray menu: {error}");
                return;
            }
            if let Ok(mut guard) = crate::lock(&app.state::<AppState>().tray, "tray") {
                if let Some(state) = guard.as_mut() {
                    state.update_shown = true;
                }
            }
        }
        None if handles.update_shown => {
            let removed = handles
                .menu
                .remove(&handles.update)
                .and_then(|()| handles.menu.remove(&handles.update_separator));
            match removed {
                Ok(()) => {
                    if let Ok(mut guard) = crate::lock(&app.state::<AppState>().tray, "tray") {
                        if let Some(state) = guard.as_mut() {
                            state.update_shown = false;
                        }
                    }
                }
                Err(error) => log::warn!("Could not update the tray menu: {error}"),
            }
        }
        None => {}
    }
}

/// Re-reads the logon task (a `schtasks` call) and updates the check mark.
pub fn refresh_autostart(app: &tauri::AppHandle) {
    let enabled = autostart::is_autostart_enabled();
    let Some(handles) = clone_handles(app) else {
        return;
    };
    if let Err(error) = handles.autostart.set_checked(enabled) {
        log::warn!("Could not update the autostart menu state: {error}");
    }
    let _ = app.emit("autostart-changed", enabled);
}

fn on_menu(app: &tauri::AppHandle, id: &str) {
    match id {
        "quit" => app.exit(0),
        "install_update" => {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                // On success Snippy restarts on the new version.
                match crate::updater::install(&app) {
                    Ok(()) => {}
                    Err(error) if error == crate::updater::ALREADY_INSTALLING => {}
                    Err(error) => {
                        log::warn!("The update from the tray was not installed: {error}");
                        crate::elevation::show_error(
                            "Snippy",
                            &format!("The update was not installed: {error}"),
                        );
                    }
                }
            });
        }
        "open_settings" => show_main(app),
        "new_snip" => {
            let mode = app
                .state::<AppState>()
                .config()
                .map(|config| config.capture.default_mode)
                .unwrap_or_default();
            start(app, mode);
        }
        "open_folder" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = commands::open_output_dir(app).await {
                    log::warn!("Could not open the output directory: {error}");
                }
            });
        }
        "autostart" => {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let enable = !autostart::is_autostart_enabled();
                let elevated = app
                    .state::<AppState>()
                    .config()
                    .map(|config| config.behavior.run_as_admin)
                    .unwrap_or(false);
                if let Err(error) = autostart::set_enabled(enable, elevated) {
                    log::warn!("Could not change autostart: {error}");
                }
                refresh_autostart(&app);
            });
        }
        other => match other.parse::<CaptureMode>() {
            Ok(mode) => start(app, mode),
            Err(_) => log::warn!("Unknown tray menu item: {other}"),
        },
    }
}

fn show_main(app: &tauri::AppHandle) {
    if let Err(error) = overlay::show_main(app) {
        log::warn!("Could not show the main window: {error}");
    }
}

fn start(app: &tauri::AppHandle, mode: CaptureMode) {
    if let Err(error) = capture::request_start(app, mode, None) {
        log::warn!("Could not start capture: {error}");
    }
}

/// The hotkey shown next to a mode: none while Snippy's own hotkeys are off ("Use only these
/// keys"), since pressing it would do nothing.
fn shown_binding(config: &Config, mode: CaptureMode) -> &str {
    if config.behavior.windows_shortcuts_only {
        ""
    } else {
        binding(&config.hotkeys, mode)
    }
}

fn binding(hotkeys: &Hotkeys, mode: CaptureMode) -> &str {
    match mode {
        CaptureMode::Rectangle => &hotkeys.rectangle,
        CaptureMode::Freeform => &hotkeys.freeform,
        CaptureMode::Window => &hotkeys.window,
        CaptureMode::Fullscreen => &hotkeys.fullscreen,
    }
}

fn shortcut_label(label: &str, shortcut: &str) -> String {
    if shortcut.trim().is_empty() {
        label.to_owned()
    } else {
        format!("{label}\t{shortcut}")
    }
}
