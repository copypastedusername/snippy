//! Global hotkeys that start a snip in each capture mode.

use crate::config::CaptureMode;
use crate::{capture, keyhook, AppState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{Emitter, Manager};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

/// The hotkeys Snippy registered, so they can be released one by one. The plugin's
/// `unregister_all` holds its shortcut table locked while it waits for the main thread, and the
/// main thread needs that lock to deliver a pressed hotkey: pressing one at that moment deadlocked
/// the UI. `unregister_multiple` does not hold the lock while waiting.
static REGISTERED: Mutex<Vec<Shortcut>> = Mutex::new(Vec::new());
static PAUSED: AtomicBool = AtomicBool::new(false);

/// Whether global shortcuts are temporarily paused (e.g. while recording a new binding).
pub fn is_paused() -> bool {
    PAUSED.load(Ordering::Acquire)
}

/// Releases every global hotkey, e.g. while the settings page records a new binding.
pub fn unregister(app: &tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let _guard = crate::lock(&state.shortcuts, "shortcut")?;
    PAUSED.store(true, Ordering::Release);
    let hook_result = keyhook::set_targets(app, keyhook::Targets::default());
    let release_result = release_all(app);
    hook_result?;
    release_result
}

fn release_all(app: &tauri::AppHandle) -> Result<(), String> {
    let registered = std::mem::take(&mut *REGISTERED.lock().unwrap_or_else(|p| p.into_inner()));
    if registered.is_empty() {
        return Ok(());
    }
    if let Err(error) = app
        .global_shortcut()
        .unregister_multiple(registered.clone())
    {
        REGISTERED
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend(registered);
        return Err(format!("Failed to unregister global shortcuts: {error}"));
    }
    Ok(())
}

/// Re-registers the hotkeys from the current config. Invalid or unavailable bindings are logged
/// and skipped so one bad binding never disables the others.
pub fn register(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let Ok(_guard) = crate::lock(&state.shortcuts, "shortcut") else {
        log::warn!("Shortcut lock is poisoned; global shortcuts were not registered");
        return;
    };
    PAUSED.store(false, Ordering::Release);
    if let Err(error) = release_all(app) {
        log::warn!("{error}");
    }
    let config = match state.config() {
        Ok(config) => config,
        Err(error) => {
            log::warn!("{error}; global shortcuts were not registered");
            return;
        }
    };
    let behavior = &config.behavior;

    let mut failures = Vec::new();
    let mut mode_bound = Vec::new();
    if behavior.windows_shortcuts_only {
        log::info!("Snippy's own hotkeys are off; only the Windows keys snip");
    } else {
        let hotkeys = &config.hotkeys;
        for (binding, mode) in [
            (&hotkeys.rectangle, CaptureMode::Rectangle),
            (&hotkeys.freeform, CaptureMode::Freeform),
            (&hotkeys.window, CaptureMode::Window),
            (&hotkeys.fullscreen, CaptureMode::Fullscreen),
        ] {
            match bind(app, binding, Some(mode)) {
                Ok(shortcut) => mode_bound.push(shortcut),
                Err(error) => {
                    log::warn!("Skipping {} shortcut '{binding}': {error}", mode.as_str());
                    if !binding.trim().is_empty() {
                        failures.push(format_failure(binding, &error));
                    }
                }
            }
        }
    }

    let win_shift_s_bound = parse(WIN_SHIFT_S)
        .ok()
        .is_some_and(|shortcut| mode_bound.contains(&shortcut));
    let print_screen_bound = parse(PRINT_SCREEN)
        .ok()
        .is_some_and(|shortcut| mode_bound.contains(&shortcut));

    // Explorer holds Win+Shift+S on both Windows 10 and Windows 11. Taking it with `keyhook`
    // (which prefers an ordinary hotkey if Explorer ever leaves it free, otherwise a low-level
    // hook) freezes the screen in <5 ms instead of waiting 300–700 ms for Windows 11's
    // `ms-screenclip:` protocol to spawn a helper process. Both protocol links stay registered as
    // a fallback when Snippy is closed or an elevated window has focus while Snippy is unelevated.
    let hook_win_shift_s = !win_shift_s_bound && behavior.handle_screenclip;
    let print_screen_hotkey_claimed = if print_screen_bound {
        true
    } else if behavior.handle_print_screen
        && crate::screenclip::windows_routes_print_screen() == Some(false)
    {
        claim(app, PRINT_SCREEN)
    } else {
        false
    };
    let hook_print_screen =
        !print_screen_bound && behavior.handle_print_screen && !print_screen_hotkey_claimed;
    let targets = keyhook::Targets {
        win_shift_s: hook_win_shift_s,
        print_screen: hook_print_screen,
    };
    if let Err(error) = keyhook::set_targets(app, targets) {
        log::warn!("{error}");
        let label = match (hook_win_shift_s, hook_print_screen) {
            (true, true) => "Win+Shift+S, Print Screen",
            (true, false) => "Win+Shift+S",
            (false, true) => "Print Screen",
            (false, false) => "Windows shortcuts",
        };
        failures.push(format!("{label} ({error})"));
    }
    let owns_win_shift_s = if win_shift_s_bound {
        true
    } else if hook_win_shift_s {
        keyhook::is_win_shift_s_active()
    } else {
        false
    };
    let owns_print_screen = if print_screen_hotkey_claimed {
        true
    } else if hook_print_screen {
        keyhook::is_print_screen_active()
    } else {
        false
    };
    state
        .screenclip_hotkey
        .store(owns_win_shift_s, Ordering::Release);
    state
        .print_screen_hotkey
        .store(owns_print_screen, Ordering::Release);
    // Always emit so turning on "Use only these keys" or changing a conflicting binding clears
    // any stale error shown from an earlier registration attempt.
    if let Err(error) = app.emit("shortcut-errors", &failures) {
        log::warn!("Could not report hotkey errors: {error}");
    }
}

/// Re-registers shortcuts if Print Screen needs to switch to the keyboard hook or lost its claim
/// (for example after Windows' Print Screen setting changed while Snippy was running).
pub fn resync_print_screen_if_needed(app: &tauri::AppHandle) {
    if is_paused() {
        return;
    }
    let state = app.state::<AppState>();
    let Ok(config) = state.config() else {
        return;
    };
    if !config.behavior.handle_print_screen {
        return;
    }
    let print_screen_bound = !config.behavior.windows_shortcuts_only
        && parse(PRINT_SCREEN).ok().is_some_and(|shortcut| {
            let hotkeys = &config.hotkeys;
            [
                &hotkeys.rectangle,
                &hotkeys.freeform,
                &hotkeys.window,
                &hotkeys.fullscreen,
            ]
            .iter()
            .any(|binding| parse(binding).ok() == Some(shortcut))
        });
    if print_screen_bound {
        return;
    }
    let should_hook = crate::screenclip::windows_routes_print_screen() != Some(false);
    let hooked = keyhook::is_print_screen_active();
    let claimed = state.print_screen_hotkey.load(Ordering::Acquire);
    if (!claimed && !hooked) || (should_hook && !hooked) {
        register(app);
    }
}

/// Formats a shortcut failure for the status bar without leaking raw `HotKey { ... }` debug output.
fn format_failure(binding: &str, error: &str) -> String {
    if error.starts_with("HotKey already registered") {
        binding.to_owned()
    } else {
        format!("{binding} ({error})")
    }
}

const WIN_SHIFT_S: &str = "Super+Shift+S";
const PRINT_SCREEN: &str = "PrintScreen";

/// Registers a key Windows may already hold. Returns whether Snippy now owns it.
fn claim(app: &tauri::AppHandle, binding: &str) -> bool {
    match bind(app, binding, None) {
        Ok(_) => {
            log::info!("Snippy handles {binding} directly");
            true
        }
        Err(error) => {
            log::info!("{binding} is held elsewhere ({error})");
            false
        }
    }
}

/// Binds a hotkey. `None` snips in the default mode configured at the moment of the press.
fn bind(
    app: &tauri::AppHandle,
    binding: &str,
    mode: Option<CaptureMode>,
) -> Result<Shortcut, String> {
    if binding.trim().is_empty() {
        return Err("no key is bound".to_owned());
    }
    let shortcut = parse(binding)?;
    let registered = app
        .global_shortcut()
        .on_shortcut(shortcut, move |app, _shortcut, event| {
            if event.state != ShortcutState::Pressed {
                return;
            }
            let mode = mode.unwrap_or_else(|| {
                app.state::<AppState>()
                    .config()
                    .map(|config| config.capture.default_mode)
                    .unwrap_or_default()
            });
            if let Err(error) = capture::request_start(app, mode, None) {
                log::error!("Shortcut capture failed to start: {error}");
            }
        })
        .map_err(|error| error.to_string());
    if registered.is_ok() {
        REGISTERED
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(shortcut);
    }
    registered.map(|()| shortcut)
}

/// Parses a binding and refuses bare or Shift-only typing keys: a global hook on `S` or `Shift+S`
/// would swallow typing letters in every application. Keys nobody types text with may stand alone.
fn parse(binding: &str) -> Result<Shortcut, String> {
    let shortcut = binding
        .parse::<Shortcut>()
        .map_err(|error| error.to_string())?;
    if (shortcut.mods.is_empty() || shortcut.mods == Modifiers::SHIFT)
        && !may_stand_alone(shortcut.key)
    {
        return Err("a key without Ctrl, Alt or Win would block typing it everywhere".to_owned());
    }
    Ok(shortcut)
}

fn may_stand_alone(key: Code) -> bool {
    matches!(
        key,
        Code::PrintScreen
            | Code::Pause
            | Code::ScrollLock
            | Code::F1
            | Code::F2
            | Code::F3
            | Code::F4
            | Code::F5
            | Code::F6
            | Code::F7
            | Code::F8
            | Code::F9
            | Code::F10
            | Code::F11
            | Code::F12
            | Code::F13
            | Code::F14
            | Code::F15
            | Code::F16
            | Code::F17
            | Code::F18
            | Code::F19
            | Code::F20
            | Code::F21
            | Code::F22
            | Code::F23
            | Code::F24
    )
}

#[cfg(test)]
mod tests {
    use super::{format_failure, parse};

    #[test]
    fn bindings_need_a_modifier_unless_the_key_is_not_for_typing() {
        assert!(parse("Ctrl+Alt+S").is_ok());
        assert!(parse("Ctrl+Shift+S").is_ok());
        assert!(parse("PrintScreen").is_ok());
        assert!(parse("F9").is_ok());
        assert!(parse("Alt+Num1").is_ok());
        assert!(parse("S").is_err());
        assert!(parse("Space").is_err());
        assert!(parse("Ctrl+Bogus").is_err());
        assert!(parse("Super+Shift+S").is_ok());
    }

    #[test]
    fn already_registered_errors_hide_raw_hotkey_debug_dump() {
        assert_eq!(
            format_failure(
                "Ctrl+Alt+S",
                "HotKey already registered: HotKey { mods: Modifiers(CONTROL | ALT), key: KeyS, id: 123 }"
            ),
            "Ctrl+Alt+S"
        );
        assert_eq!(
            format_failure("S", "a key without Ctrl, Alt or Win would block typing it everywhere"),
            "S (a key without Ctrl, Alt or Win would block typing it everywhere)"
        );
    }
}
