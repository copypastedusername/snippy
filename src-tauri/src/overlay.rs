use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use tauri::webview::PageLoadEvent;
use tauri::window::Color;
use tauri::{Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl};
use windows::Win32::Foundation::RECT;
use windows::Win32::Foundation::{BOOL, HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_TRANSITIONS_FORCEDISABLED,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsWindowVisible, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
};

pub const MAIN: &str = "main";
pub const OVERLAY: &str = "overlay";
pub const FLYOUT: &str = "flyout";

/// Flyout size in logical pixels; scaled by the DPI of the monitor it appears on.
/// Wide enough for all five action buttons in JetBrains Mono without clipping.
const FLYOUT_SIZE: (i64, i64) = (424, 156);
/// The update offer is a single row: the app name and version jump beside Later and Update.
const UPDATE_FLYOUT_SIZE: (i64, i64) = (424, 92);
const FLYOUT_MARGIN: i64 = 16;

const DISABLE_CONTEXT_MENU: &str =
    "document.addEventListener('contextmenu',event=>event.preventDefault(),{capture:true});";

/// `--bg-base` of ui/styles/theme.css, painted before a page renders so nothing flashes white.
/// Snippy has one, dark, theme.
pub const BACKGROUND: Color = Color(0x20, 0x20, 0x20, 0xff);
/// Windows-drawn parts of a window (title bar, borders, system menus) are dark too.
pub const NATIVE_THEME: Option<tauri::Theme> = Some(tauri::Theme::Dark);
/// The main page reports its first render through `main_ready`; this is the latest it may take.
const MAIN_READY_TIMEOUT: Duration = Duration::from_secs(3);

/// Set while a startup show of the main window waits for the page's first render.
static MAIN_PENDING: AtomicBool = AtomicBool::new(false);
/// Set once the main page has rendered. The page can finish before setup asks to show the window,
/// so its report must be remembered rather than lost.
static MAIN_PAGE_READY: AtomicBool = AtomicBool::new(false);
/// Set once the pre-warmed overlay has been hidden (or taken over by a real snip).
static OVERLAY_PREWARM_DONE: AtomicBool = AtomicBool::new(false);
/// Generation counter incremented on every prepare/hide so late placement checks ignore old snips.
static OVERLAY_GENERATION: AtomicU64 = AtomicU64::new(0);
/// Generation counter incremented on every flyout show/hide so a queued show cannot resurrect it.
static FLYOUT_GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn create_windows(app: &tauri::App) -> Result<(), String> {
    // One WebView2 profile for every window, next to the rest of Snippy's machine-local data,
    // so the app never scatters folders named after the bundle identifier.
    let profile = crate::config::local_data_dir().join("webview");

    // Windows 11 draws the shadow and rounded corners of an undecorated window without a frame.
    // Windows 10 only gives it a shadow with a 1 px frame in the accent colour, partly hidden
    // under the page, so the main window has no shadow there.
    let windows_11 = crate::screenclip::windows_build().is_some_and(|build| build >= 22000);
    let main = tauri::WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
        .title("Snippy")
        .theme(NATIVE_THEME)
        .background_color(BACKGROUND)
        .inner_size(560.0, 460.0)
        // The page draws its own title bar (ui/index.html); a fixed, non-maximizable window keeps
        // that layout exact. The shadow restores the Windows 11 rounded corners.
        .decorations(false)
        .shadow(windows_11)
        .resizable(false)
        .maximizable(false)
        .center()
        .visible(false)
        .data_directory(profile.clone())
        // When WebView2 starts and finishes loading the page, for the startup trace.
        .on_page_load(|_, payload| {
            crate::trace::step(&format!("main page load: {:?}", payload.event()));
        })
        .build()
        .map_err(|error| format!("Failed to create the main window: {error}"))?;
    if windows_11 {
        remove_border(&main);
    }
    // Reopen on the screen it was last on (centred when that screen is gone).
    crate::placement::restore(&main);

    let overlay =
        tauri::WebviewWindowBuilder::new(app, OVERLAY, WebviewUrl::App("overlay.html".into()))
            .title("Snippy Overlay")
            .inner_size(1.0, 1.0)
            .position(-10_000.0, -10_000.0)
            .decorations(false)
            // No resize borders or shadow: both keep a hidden frame that pushes the content
            // 8 px right and 1 px down, so the frozen screenshot would not line up with the screen.
            .resizable(false)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible(true)
            .focused(false)
            .data_directory(profile.clone())
            .initialization_script(DISABLE_CONTEXT_MENU)
            .on_page_load(move |window, payload| {
                if payload.event() == PageLoadEvent::Finished
                    && !OVERLAY_PREWARM_DONE.swap(true, Ordering::AcqRel)
                    && !window
                        .state::<crate::AppState>()
                        .capturing
                        .load(Ordering::Acquire)
                {
                    if let Err(error) = window.hide() {
                        log::warn!("Could not hide the pre-warmed overlay: {error}");
                    }
                }
            })
            .build()
            .map_err(|error| format!("Failed to create the overlay window: {error}"))?;
    disable_transitions(&overlay);

    match tauri::WebviewWindowBuilder::new(app, FLYOUT, WebviewUrl::App("flyout.html".into()))
        .title("Snippy Capture")
        .inner_size(FLYOUT_SIZE.0 as f64, FLYOUT_SIZE.1 as f64)
        .transparent(true)
        .decorations(false)
        .resizable(false)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .focused(false)
        .data_directory(profile)
        .initialization_script(DISABLE_CONTEXT_MENU)
        .build()
    {
        Ok(flyout) => disable_transitions(&flyout),
        Err(error) => log::warn!("Flyout window is unavailable: {error}"),
    }
    Ok(())
}

/// Drops the 1 px outline Windows 11 draws around the window, which follows the accent colour
/// when "Show accent colour on title bars and window borders" is on. Shadow and corners stay.
fn remove_border(window: &tauri::WebviewWindow) {
    let Ok(raw) = window.hwnd() else {
        return;
    };
    let none = DWMWA_COLOR_NONE;
    // SAFETY: the window handle is live and the attribute value is a u32 of the size given.
    if let Err(error) = unsafe {
        DwmSetWindowAttribute(
            HWND(raw.0),
            DWMWA_BORDER_COLOR,
            (&none as *const u32).cast(),
            size_of::<u32>() as u32,
        )
    } {
        log::warn!("Could not remove the window border: {error}");
    }
}

fn disable_transitions(window: &tauri::WebviewWindow) {
    let Ok(raw) = window.hwnd() else {
        return;
    };
    let disabled = BOOL::from(true);
    if let Err(error) = unsafe {
        DwmSetWindowAttribute(
            HWND(raw.0),
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disabled as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        )
    } {
        log::warn!("Could not disable window transitions: {error}");
    }
}

pub fn hide_visible_snippy_windows(app: &tauri::AppHandle) -> bool {
    OVERLAY_PREWARM_DONE.store(true, Ordering::Release);
    OVERLAY_GENERATION.fetch_add(1, Ordering::AcqRel);
    FLYOUT_GENERATION.fetch_add(1, Ordering::AcqRel);

    let hide_all = |handle: &tauri::AppHandle| -> bool {
        let mut hidden_any = false;
        for label in [MAIN, OVERLAY, FLYOUT] {
            let Some(window) = handle.get_webview_window(label) else {
                continue;
            };
            if label == FLYOUT {
                hidden_any |= hide_natively(&window);
                continue;
            }
            if window.is_visible().unwrap_or(false) {
                hidden_any = true;
                if label == OVERLAY {
                    let _ = window.set_always_on_top(false);
                }
                if let Err(error) = window.hide() {
                    log::warn!("Could not hide {label} before capture: {error}");
                }
            }
        }
        hidden_any
    };

    // Hide every window synchronously on the UI thread before `HIDE_SETTLE` begins, so BitBlt
    // cannot race queued hides and capture Snippy's own main window or flyout.
    let (tx, rx) = mpsc::channel();
    let main_app = app.clone();
    if app
        .run_on_main_thread(move || {
            let _ = tx.send(hide_all(&main_app));
        })
        .is_ok()
    {
        rx.recv_timeout(Duration::from_millis(500))
            .unwrap_or(false)
    } else {
        hide_all(app)
    }
}

fn overlay_window(app: &tauri::AppHandle) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window(OVERLAY)
        .ok_or_else(|| "Overlay window is unavailable".to_owned())
}

/// Sizes the hidden overlay over the virtual screen and asks its page to load the new frame. The
/// page calls `overlay_ready` once the frame is painted, which then shows the window; showing it
/// earlier would flash the previous capture.
pub fn prepare_overlay(
    app: &tauri::AppHandle,
    origin: (i32, i32),
    size: (u32, u32),
) -> Result<(), String> {
    OVERLAY_PREWARM_DONE.store(true, Ordering::Release);
    let generation = OVERLAY_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let overlay = overlay_window(app)?;
    *INTENDED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(RECT {
        left: origin.0,
        top: origin.1,
        right: origin.0 + size.0 as i32,
        bottom: origin.1 + size.1 as i32,
    });
    // Run position, size, and `keep_placed` sequentially on the main thread so Tauri's queued
    // calls never overwrite `keep_placed` and `overlay-refresh` only fires after sizing completes.
    let (tx, rx) = mpsc::channel();
    let placed_window = overlay.clone();
    overlay
        .run_on_main_thread(move || {
            let result = (|| -> Result<(), String> {
                let place = |w: &tauri::WebviewWindow| {
                    w.set_position(PhysicalPosition::new(origin.0, origin.1))
                        .map_err(|error| format!("Failed to position overlay: {error}"))
                };
                place(&placed_window)?;
                placed_window
                    .set_size(PhysicalSize::new(size.0, size.1))
                    .map_err(|error| format!("Failed to size overlay: {error}"))?;
                place(&placed_window)?;
                if OVERLAY_GENERATION.load(Ordering::Acquire) == generation {
                    keep_placed(&placed_window, "prepared");
                }
                Ok(())
            })();
            let _ = tx.send(result);
        })
        .map_err(|error| format!("Failed to schedule overlay placement: {error}"))?;
    rx.recv_timeout(Duration::from_secs(3))
        .map_err(|_| "Timed out positioning the overlay".to_owned())??;
    app.emit("overlay-refresh", ())
        .map_err(|error| format!("Failed to refresh overlay: {error}"))
}

pub fn overlay_visible(app: &tauri::AppHandle) -> bool {
    overlay_window(app)
        .ok()
        .and_then(|overlay| overlay.is_visible().ok())
        .unwrap_or(false)
}

pub fn reveal_overlay(app: &tauri::AppHandle) -> Result<(), String> {
    let overlay = overlay_window(app)?;
    let generation = OVERLAY_GENERATION.load(Ordering::Acquire);
    overlay
        .set_always_on_top(true)
        .map_err(|error| format!("Failed to make overlay topmost: {error}"))?;
    overlay
        .show()
        .map_err(|error| format!("Failed to show overlay: {error}"))?;
    let focused = overlay
        .set_focus()
        .map_err(|error| format!("Failed to focus overlay: {error}"));
    let shown_window = overlay.clone();
    let _ = overlay.run_on_main_thread(move || {
        if OVERLAY_GENERATION.load(Ordering::Acquire) == generation {
            keep_placed(&shown_window, "shown");
        }
    });
    // Windows may still move or rescale the window a moment later (displays waking up, a DPI
    // change), so look again shortly after.
    let late = overlay.clone();
    let _ = std::thread::Builder::new()
        .name("snippy-overlay-placement".to_owned())
        .spawn(move || {
            for delay in OVERLAY_RECHECKS {
                std::thread::sleep(delay);
                if OVERLAY_GENERATION.load(Ordering::Acquire) != generation
                    || !late.is_visible().unwrap_or(false)
                {
                    return;
                }
                let check_window = late.clone();
                let _ = late.run_on_main_thread(move || {
                    if OVERLAY_GENERATION.load(Ordering::Acquire) == generation
                        && check_window.is_visible().unwrap_or(false)
                    {
                        keep_placed(&check_window, "settled");
                    }
                });
            }
        });
    focused
}

/// Where the overlay must be (physical pixels): the whole captured desktop. Kept per snip.
static INTENDED: std::sync::Mutex<Option<RECT>> = std::sync::Mutex::new(None);
/// When to look again after showing the overlay.
const OVERLAY_RECHECKS: [Duration; 2] = [Duration::from_millis(150), Duration::from_millis(700)];

/// Puts the overlay window exactly over the captured desktop if Windows (or a DPI rescale) left
/// it elsewhere. After waking displays, Windows can move windows onto one monitor, and a window
/// rescaled for one monitor's DPI shrinks: the overlay then squeezed all monitors into one. The
/// page follows the window's size, so a corrected window shows the frame right again.
fn keep_placed(window: &tauri::WebviewWindow, moment: &str) {
    let Some(target) = *INTENDED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
    else {
        return;
    };
    let Ok(raw) = window.hwnd() else {
        return;
    };
    let hwnd = HWND(raw.0);
    // A move can cross a DPI boundary and be rescaled once more, so try a few times.
    for attempt in 0..3 {
        let mut actual = RECT::default();
        // SAFETY: the handle belongs to this live window; the call only reads its rectangle.
        if unsafe { GetWindowRect(hwnd, &mut actual) }.is_err() || actual == target {
            return;
        }
        log::warn!(
            "Snip overlay {moment} at {},{} {}x{} instead of {},{} {}x{}; placing it again (try {})",
            actual.left,
            actual.top,
            actual.right - actual.left,
            actual.bottom - actual.top,
            target.left,
            target.top,
            target.right - target.left,
            target.bottom - target.top,
            attempt + 1
        );
        // SAFETY: as above; the call only moves and sizes this window.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                target.left,
                target.top,
                target.right - target.left,
                target.bottom - target.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
}

pub fn hide_overlay(app: &tauri::AppHandle) -> Result<(), String> {
    OVERLAY_GENERATION.fetch_add(1, Ordering::AcqRel);
    *INTENDED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    let Some(overlay) = app.get_webview_window(OVERLAY) else {
        return Ok(());
    };
    let topmost_result = overlay.set_always_on_top(false);
    let hide_result = overlay.hide();
    // The page drops its copies of the frame (tens of MB on large desktops) until the next snip.
    if let Err(error) = app.emit("overlay-reset", ()) {
        log::warn!("Could not reset the overlay page: {error}");
    }
    topmost_result.map_err(|error| format!("Failed to release overlay topmost state: {error}"))?;
    hide_result.map_err(|error| format!("Failed to hide overlay: {error}"))
}

pub fn show_flyout(app: &tauri::AppHandle) -> Result<(), String> {
    place_flyout(app, FLYOUT_SIZE)
}

/// Shows the flyout at the compact size of the update offer.
pub fn show_update_flyout(app: &tauri::AppHandle) -> Result<(), String> {
    place_flyout(app, UPDATE_FLYOUT_SIZE)
}

fn place_flyout(app: &tauri::AppHandle, size: (i64, i64)) -> Result<(), String> {
    let Some(flyout) = app.get_webview_window(FLYOUT) else {
        log::warn!("Flyout was not created; skipping capture notification");
        return Ok(());
    };
    let cursor = crate::screen::cursor_position();
    let monitor = unsafe {
        MonitorFromPoint(
            POINT {
                x: cursor.0,
                y: cursor.1,
            },
            MONITOR_DEFAULTTONEAREST,
        )
    };
    if monitor.is_invalid() {
        return Err("Could not find a monitor for the flyout".to_owned());
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return Err("Could not read the flyout monitor work area".to_owned());
    }
    let mut dpi_x = 96_u32;
    let mut dpi_y = 96_u32;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
        dpi_x = 96;
        dpi_y = 96;
    }
    let width = size.0 * i64::from(dpi_x) / 96;
    let height = size.1 * i64::from(dpi_y) / 96;
    let margin = FLYOUT_MARGIN * i64::from(dpi_x) / 96;
    let x = (i64::from(info.rcWork.right) - width - margin).max(i64::from(info.rcWork.left));
    let y = (i64::from(info.rcWork.bottom) - height - margin).max(i64::from(info.rcWork.top));
    // Size, place and show on the window's own thread, in that order: from a worker, Tauri would
    // queue the size and position while the native show ran at once.
    let generation = FLYOUT_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let shown = flyout.clone();
    flyout
        .run_on_main_thread(move || {
            if FLYOUT_GENERATION.load(Ordering::Acquire) != generation {
                return;
            }
            // Move onto the target monitor first: a size set before the move would be rescaled when
            // the window crosses to a monitor with another DPI. Then size and place it for good.
            let position = PhysicalPosition::new(x as i32, y as i32);
            let placed = shown
                .set_position(position)
                .and_then(|()| shown.set_size(PhysicalSize::new(width as u32, height as u32)))
                .and_then(|()| shown.set_position(position));
            if let Err(error) = placed {
                log::warn!("Could not place the flyout: {error}");
            }
            if FLYOUT_GENERATION.load(Ordering::Acquire) != generation {
                return;
            }
            if let Err(error) = show_without_focus(&shown, generation) {
                log::warn!("{error}");
            }
        })
        .map_err(|error| format!("Failed to show flyout: {error}"))
}

/// Shows a window without activating it, the way notifications appear: the window the user works
/// in keeps the keyboard. Clicking the window still activates it.
///
/// Because the flyout is created with `.visible(false)`, wry starts WebView2's controller with
/// `IsVisible = false` and never updates it on a raw Win32 `ShowWindow`. We therefore toggle both
/// `ICoreWebView2Controller::SetIsVisible(true)` and `SetWindowPos(HWND_TOPMOST, SWP_SHOWWINDOW |
/// SWP_NOACTIVATE)` inside `with_webview`, which also raises the flyout above topmost viewers.
fn show_without_focus(window: &tauri::WebviewWindow, generation: u64) -> Result<(), String> {
    let raw = window
        .hwnd()
        .map_err(|error| format!("Failed to show flyout: {error}"))?;
    let hwnd_raw = raw.0 as isize;
    window
        .with_webview(move |webview| {
            if FLYOUT_GENERATION.load(Ordering::Acquire) != generation {
                return;
            }
            // SAFETY: `with_webview` runs on the UI thread with a live WebView2 controller and HWND.
            unsafe {
                let _ = webview.controller().SetIsVisible(true);
                let _ = SetWindowPos(
                    HWND(hwnd_raw as *mut _),
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        })
        .map_err(|error| format!("Failed to show flyout webview: {error}"))
}

pub fn hide_flyout(app: &tauri::AppHandle) -> Result<(), String> {
    FLYOUT_GENERATION.fetch_add(1, Ordering::AcqRel);
    if let Some(flyout) = app.get_webview_window(FLYOUT) {
        let target = flyout.clone();
        if flyout
            .run_on_main_thread(move || {
                let _ = hide_natively(&target);
            })
            .is_err()
        {
            hide_natively(&flyout);
        }
    }
    Ok(())
}

/// Hides a window shown with `show_without_focus`. Tauri did not see that show, so its own
/// `hide` would think the window is already hidden and do nothing. Returns whether it was visible.
pub fn hide_natively(window: &tauri::WebviewWindow) -> bool {
    let Ok(raw) = window.hwnd() else {
        return false;
    };
    let hwnd = HWND(raw.0);
    // SAFETY: the handle belongs to this live window; these calls only read or change visibility.
    let was_visible = unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            false
        } else {
            let _ = ShowWindow(hwnd, SW_HIDE);
            true
        }
    };
    let generation = FLYOUT_GENERATION.load(Ordering::Acquire);
    let _ = window.with_webview(move |webview| {
        if FLYOUT_GENERATION.load(Ordering::Acquire) != generation {
            return;
        }
        // SAFETY: `with_webview` runs on the UI thread with a live WebView2 controller.
        unsafe {
            let _ = webview.controller().SetIsVisible(false);
        }
    });
    was_visible
}

/// Shows the main window once its page has rendered (`main_ready`), or after a timeout if the page
/// never reports, so a slow or broken page cannot keep the window hidden.
pub fn show_main_when_ready(app: &tauri::AppHandle) {
    MAIN_PENDING.store(true, Ordering::SeqCst);
    if MAIN_PAGE_READY.load(Ordering::SeqCst) {
        reveal_pending_main(app);
        return;
    }
    let worker = app.clone();
    let spawned = std::thread::Builder::new()
        .name("snippy-main-reveal".to_owned())
        .spawn(move || {
            std::thread::sleep(MAIN_READY_TIMEOUT);
            if MAIN_PENDING.load(Ordering::Acquire) {
                log::warn!("The main page did not report ready in time; showing it anyway");
                crate::trace::step(
                    "main page did not report ready in 3 s; showing the window anyway",
                );
                reveal_pending_main(&worker);
            }
        });
    if let Err(error) = spawned {
        log::warn!("Could not start the main window timer ({error}); showing it now");
        reveal_pending_main(app);
    }
}

/// Called by the main page after its first render.
pub fn main_ready(app: &tauri::AppHandle) {
    MAIN_PAGE_READY.store(true, Ordering::SeqCst);
    reveal_pending_main(app);
}

/// Shows the main window if a startup show is waiting for it (exactly once).
fn reveal_pending_main(app: &tauri::AppHandle) {
    if MAIN_PENDING.swap(false, Ordering::SeqCst) {
        match show_main(app) {
            Ok(()) => crate::trace::step("main window shown: startup complete"),
            Err(error) => {
                log::warn!("Could not show the main window: {error}");
                crate::trace::step(&format!("could not show the main window: {error}"));
            }
        }
    }
}

pub fn show_main(app: &tauri::AppHandle) -> Result<(), String> {
    MAIN_PENDING.store(false, Ordering::Release);
    let main = app
        .get_webview_window(MAIN)
        .ok_or_else(|| "Main window is unavailable".to_owned())?;
    // Run show -> unminimize -> keep_on_screen -> focus sequentially on the UI thread so
    // `keep_on_screen` never reads `(-32000, -32000)` before a queued `unminimize` runs.
    let target = main.clone();
    main.run_on_main_thread(move || {
        if let Err(error) = target.show() {
            log::warn!("Failed to show main window: {error}");
        }
        if let Err(error) = target.unminimize() {
            log::warn!("Failed to restore main window: {error}");
        }
        crate::placement::keep_on_screen(&target);
        if let Err(error) = target.set_focus() {
            log::warn!("Failed to focus main window: {error}");
        }
    })
    .map_err(|error| format!("Failed to schedule main window reveal: {error}"))
}
