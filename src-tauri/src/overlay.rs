use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tauri::webview::PageLoadEvent;
use tauri::window::Color;
use tauri::{Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
    DWMWA_TRANSITIONS_FORCEDISABLED,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, IsWindowVisible,
    SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST, HWND_TOPMOST, LWA_ALPHA,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, WINDOWPLACEMENT, WS_EX_LAYERED,
    WS_EX_TRANSPARENT, WS_MAXIMIZE,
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
const SHELL_WAIT_LIMIT: Duration = Duration::from_secs(20);
const SHELL_POLL_INTERVAL: Duration = Duration::from_millis(250);
const SHELL_SETTLE_DELAY: Duration = Duration::from_millis(750);
const WEBVIEW_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(3),
    Duration::from_secs(4),
];
const FLYOUT_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(500), Duration::from_millis(1500)];
const TRANSIENT_WEBVIEW_HRESULTS: [&str; 6] = [
    "0x80070490", // ERROR_NOT_FOUND: elevated WebView2 vs Explorer/Shell race at logon
    "0x80070005", // E_ACCESSDENIED: transient WebView2 profile lock
    "0x80070020", // ERROR_SHARING_VIOLATION: profile/runtime file lock
    "0x800706ba", // RPC_S_SERVER_UNAVAILABLE during early logon
    "0x800706be", // RPC_S_CALL_FAILED during early logon
    "0x8007139f", // ERROR_INVALID_STATE while DWM/WebView2 is still starting
];

/// Set while a startup show of the main window waits for the page's first render.
static MAIN_PENDING: AtomicBool = AtomicBool::new(false);
/// Set once the main page has rendered. The page can finish before setup asks to show the window,
/// so its report must be remembered rather than lost.
static MAIN_PAGE_READY: AtomicBool = AtomicBool::new(false);
/// Set once the pre-warmed overlay has been hidden (or taken over by a real snip).
static OVERLAY_PREWARM_DONE: AtomicBool = AtomicBool::new(false);
/// Generation counter incremented on every prepare/hide so late placement checks ignore old snips.
static OVERLAY_GENERATION: AtomicU64 = AtomicU64::new(0);
/// True only once the overlay has finished compositing and been revealed opaquely on screen.
/// While staged at alpha 0 during `prepare_overlay`, this remains false so `capture.rs`'s
/// `OVERLAY_READY_TIMEOUT` still guards against a stalled WebView2 page.
static OVERLAY_REVEALED: AtomicBool = AtomicBool::new(false);
/// Thread ID of Tauri's main UI thread (recorded in `create_windows`), so helpers called from
/// either sync commands (UI thread) or background workers never deadlock on `run_on_main_thread`.
static MAIN_THREAD_ID: AtomicU32 = AtomicU32::new(0);
/// Generation counter incremented on every flyout show/hide so a queued show cannot resurrect it.
static FLYOUT_GENERATION: AtomicU64 = AtomicU64::new(0);

fn is_main_thread() -> bool {
    let main = MAIN_THREAD_ID.load(Ordering::Acquire);
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    main != 0 && unsafe { GetCurrentThreadId() } == main
}

/// Runs `task` synchronously on the UI thread: directly inline when already on the UI thread,
/// otherwise queued via `run_on_main_thread` and awaited up to `timeout`.
fn run_on_main_sync<T, F>(
    app: &tauri::AppHandle,
    timeout: Duration,
    what: &str,
    task: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    if is_main_thread() {
        return Ok(task());
    }
    let (tx, rx) = mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(task());
    })
    .map_err(|error| format!("Failed to schedule {what}: {error}"))?;
    rx.recv_timeout(timeout)
        .map_err(|_| format!("Timed out waiting for {what}"))
}

fn desktop_shell_ready() -> bool {
    // SAFETY: `FindWindowW` only queries whether the taskbar window exists.
    matches!(
        unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) },
        Ok(hwnd) if !hwnd.is_invalid()
    )
}

/// During passwordless auto-logon, Task Scheduler can start an elevated Snippy before
/// `explorer.exe` finishes registering the desktop shell. Wait only when `Shell_TrayWnd` is
/// missing so normal launches pay 0 ms.
pub fn wait_for_desktop_shell() {
    if desktop_shell_ready() {
        return;
    }
    crate::trace::step("waiting for Windows desktop shell (Shell_TrayWnd)");
    log::info!("Waiting for Windows desktop shell before creating tray and WebView2 windows");
    let deadline = Instant::now() + SHELL_WAIT_LIMIT;
    while Instant::now() < deadline {
        std::thread::sleep(SHELL_POLL_INTERVAL);
        if desktop_shell_ready() {
            std::thread::sleep(SHELL_SETTLE_DELAY);
            crate::trace::step("Windows desktop shell is ready");
            return;
        }
    }
    crate::trace::step("Windows desktop shell did not appear within 20 s; continuing");
    log::warn!("Windows desktop shell (Shell_TrayWnd) did not appear within 20 s; continuing");
}

fn is_transient_webview_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    TRANSIENT_WEBVIEW_HRESULTS
        .iter()
        .any(|code| lower.contains(code))
}

fn retry_with_delays<T, F, S>(
    delays: &[Duration],
    is_retryable: impl Fn(&str) -> bool,
    mut attempt: F,
    mut sleep: S,
) -> Result<T, String>
where
    F: FnMut(usize) -> Result<T, String>,
    S: FnMut(Duration, usize, &str),
{
    let mut index = 0_usize;
    loop {
        match attempt(index) {
            Ok(value) => return Ok(value),
            Err(error) if index < delays.len() && is_retryable(&error) => {
                let delay = delays[index];
                index += 1;
                sleep(delay, index, &error);
            }
            Err(error) => return Err(error),
        }
    }
}

fn build_window_with_retry<F>(
    label: &str,
    delays: &[Duration],
    mut build: F,
) -> Result<tauri::WebviewWindow, String>
where
    F: FnMut() -> Result<tauri::WebviewWindow, String>,
{
    retry_with_delays(
        delays,
        is_transient_webview_error,
        |_| build(),
        |delay, retry, error| {
            crate::trace::step(&format!(
                "creating {label} window hit transient WebView2 error; retry {retry}/{} in {} ms",
                delays.len(),
                delay.as_millis()
            ));
            log::warn!(
                "Creating {label} window failed (retry {retry}/{} in {} ms): {error}",
                delays.len(),
                delay.as_millis()
            );
            std::thread::sleep(delay);
        },
    )
}

pub fn create_windows(app: &tauri::App) -> Result<(), String> {
    // SAFETY: `GetCurrentThreadId` has no preconditions; `setup` always runs on the UI thread.
    MAIN_THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
    // One WebView2 profile for every window, next to the rest of Snippy's machine-local data,
    // so the app never scatters folders named after the bundle identifier.
    let profile = crate::config::local_data_dir().join("webview");

    // Windows 11 draws the shadow and rounded corners of an undecorated window without a frame.
    // Windows 10 only gives it a shadow with a 1 px frame in the accent colour, partly hidden
    // under the page, so the main window has no shadow there.
    let windows_11 = crate::screenclip::windows_build().is_some_and(|build| build >= 22000);
    let main = build_window_with_retry(MAIN, &WEBVIEW_RETRY_DELAYS, || {
        tauri::WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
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
            .map_err(|error| format!("Failed to create the main window: {error}"))
    })?;
    if windows_11 {
        remove_border(&main);
    }
    // Reopen on the screen it was last on (centred when that screen is gone).
    crate::placement::restore(&main);

    let overlay = build_window_with_retry(OVERLAY, &WEBVIEW_RETRY_DELAYS, || {
        tauri::WebviewWindowBuilder::new(app, OVERLAY, WebviewUrl::App("overlay.html".into()))
            .title("Snippy Overlay")
            .inner_size(1.0, 1.0)
            .position(-10_000.0, -10_000.0)
            .decorations(false)
            // No resize borders, shadow, or maximize box: resize borders/shadow shift content by
            // 8 px, and a maximize box lets Windows maximize the hidden overlay to one monitor
            // when displays wake from sleep.
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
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
                    let generation = OVERLAY_GENERATION.load(Ordering::Acquire);
                    hide_overlay_on_main(&window, generation);
                }
            })
            .build()
            .map_err(|error| format!("Failed to create the overlay window: {error}"))
    })?;
    disable_transitions(&overlay);

    match build_window_with_retry(FLYOUT, &FLYOUT_RETRY_DELAYS, || {
        tauri::WebviewWindowBuilder::new(app, FLYOUT, WebviewUrl::App("flyout.html".into()))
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
            .data_directory(profile.clone())
            .initialization_script(DISABLE_CONTEXT_MENU)
            .build()
            .map_err(|error| error.to_string())
    }) {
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
    OVERLAY_REVEALED.store(false, Ordering::Release);
    let overlay_gen = OVERLAY_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    FLYOUT_GENERATION.fetch_add(1, Ordering::AcqRel);

    let hide_all = move |handle: &tauri::AppHandle| -> bool {
        let mut hidden_any = false;
        for label in [MAIN, OVERLAY, FLYOUT] {
            let Some(window) = handle.get_webview_window(label) else {
                continue;
            };
            if label == FLYOUT {
                hidden_any |= hide_natively(&window);
                continue;
            }
            if label == OVERLAY {
                hidden_any |= hide_overlay_on_main(&window, overlay_gen);
                continue;
            }
            if window.is_visible().unwrap_or(false) {
                hidden_any = true;
                if let Err(error) = window.hide() {
                    log::warn!("Could not hide {label} before capture: {error}");
                }
            }
        }
        hidden_any
    };

    // Hide every window synchronously on the UI thread before `HIDE_SETTLE` begins, so BitBlt
    // cannot race queued hides and capture Snippy's own main window or flyout.
    let main_app = app.clone();
    run_on_main_sync(app, Duration::from_millis(500), "hiding Snippy windows", move || {
        hide_all(&main_app)
    })
    .unwrap_or_else(|_| hide_all(app))
}

fn overlay_window(app: &tauri::AppHandle) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window(OVERLAY)
        .ok_or_else(|| "Overlay window is unavailable".to_owned())
}

/// Clears any stale `WS_MAXIMIZE` style or maximized/minimized `WINDOWPLACEMENT` that Windows may
/// have assigned to the hidden overlay across display sleep/wake transitions, without showing it.
fn clear_maximized_state(hwnd: HWND, target: RECT) {
    // SAFETY: `hwnd` is a live window owned by this thread.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        if (style & WS_MAXIMIZE.0 as isize) != 0 {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_MAXIMIZE.0 as isize));
        }
        let mut wp = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if GetWindowPlacement(hwnd, &mut wp).is_ok()
            && (wp.showCmd == SW_SHOWMAXIMIZED.0 as u32 || wp.showCmd == SW_SHOWMINIMIZED.0 as u32)
        {
            wp.showCmd = SW_HIDE.0 as u32;
            wp.rcNormalPosition = target;
            let _ = SetWindowPlacement(hwnd, &wp);
        }
    }
}

/// Switches the overlay window into its invisible, click-through staging state (`WS_EX_LAYERED`
/// with `alpha = 0` and `WS_EX_TRANSPARENT`). Unlike `SW_HIDE` or `DWMWA_CLOAK`, Chromium treats
/// this window as visible, so WebView2 wakes its GPU compositor and commits the full frame to DWM
/// before anything appears on screen.
fn set_overlay_staged_invisible(hwnd: HWND) {
    // SAFETY: `hwnd` is a live window owned by this thread.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let staged = ex | WS_EX_LAYERED.0 as isize | WS_EX_TRANSPARENT.0 as isize;
        if staged != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, staged);
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
    }
}

/// Flips the staged overlay from invisible (`alpha = 0`, click-through) to fully opaque (`alpha =
/// 255`) and interactive in a single DWM frame without recreating WebView2's DirectComposition
/// surface.
fn set_overlay_opaque_interactive(hwnd: HWND) {
    // SAFETY: `hwnd` is a live window owned by this thread.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let next = (ex | WS_EX_LAYERED.0 as isize) & !(WS_EX_TRANSPARENT.0 as isize);
        if next != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
    }
}

/// Strips staging extended styles once the overlay is hidden so idle memory/DWM overhead is zero.
fn clear_overlay_staging_styles(hwnd: HWND) {
    // SAFETY: `hwnd` is a live window owned by this thread.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let cleaned = ex & !(WS_EX_LAYERED.0 as isize | WS_EX_TRANSPARENT.0 as isize);
        if cleaned != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, cleaned);
        }
    }
}

/// Syncs WebView2's controller bounds and visibility with the host overlay HWND.
fn sync_overlay_webview(window: &tauri::WebviewWindow, width: i32, height: i32, generation: u64) {
    let _ = window.with_webview(move |webview| {
        if OVERLAY_GENERATION.load(Ordering::Acquire) != generation {
            return;
        }
        // SAFETY: `with_webview` runs on the UI thread with a live WebView2 controller.
        unsafe {
            let controller = webview.controller();
            let mut bounds = Default::default();
            if controller.Bounds(&mut bounds).is_ok() {
                bounds.left = 0;
                bounds.top = 0;
                bounds.right = width.max(1);
                bounds.bottom = height.max(1);
                let _ = controller.SetBounds(bounds);
            }
            let _ = controller.SetIsVisible(true);
            let _ = controller.NotifyParentWindowPositionChanged();
        }
    });
}

/// Hides the overlay natively on the UI thread (matching `prepare_overlay`'s native show) and
/// pauses its WebView2 controller. Returns whether the window was visible.
fn hide_overlay_on_main(window: &tauri::WebviewWindow, generation: u64) -> bool {
    let Ok(raw) = window.hwnd() else {
        return false;
    };
    let hwnd = HWND(raw.0);
    // SAFETY: `hwnd` belongs to this live window on the UI thread.
    let was_visible = unsafe {
        let visible = IsWindowVisible(hwnd).as_bool();
        let _ = SetWindowPos(
            hwnd,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        if visible {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        visible
    };
    clear_overlay_staging_styles(hwnd);
    let _ = window.with_webview(move |webview| {
        if OVERLAY_GENERATION.load(Ordering::Acquire) != generation {
            return;
        }
        // SAFETY: `with_webview` runs on the UI thread with a live WebView2 controller.
        unsafe {
            let _ = webview.controller().SetIsVisible(false);
        }
    });
    was_visible
}

/// Begins staging the overlay over the virtual screen in an invisible (`alpha = 0`, click-through)
/// state with WebView2 marked visible, returning a receiver that resolves once the UI thread has
/// placed and woken it. Callers can run `winlist` enumeration in parallel and then pass the
/// receiver to `finish_prepare_overlay`.
pub fn begin_stage_overlay(
    app: &tauri::AppHandle,
    origin: (i32, i32),
    size: (u32, u32),
) -> Result<mpsc::Receiver<Result<(), String>>, String> {
    OVERLAY_PREWARM_DONE.store(true, Ordering::Release);
    OVERLAY_REVEALED.store(false, Ordering::Release);
    let generation = OVERLAY_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let overlay = overlay_window(app)?;
    let target = RECT {
        left: origin.0,
        top: origin.1,
        right: origin.0 + size.0 as i32,
        bottom: origin.1 + size.1 as i32,
    };
    *INTENDED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(target);

    let (tx, rx) = mpsc::channel();
    let placed_window = overlay.clone();
    let stage = move || -> Result<(), String> {
        if OVERLAY_GENERATION.load(Ordering::Acquire) != generation {
            return Ok(());
        }
        let raw = placed_window
            .hwnd()
            .map_err(|error| format!("Overlay window handle unavailable: {error}"))?;
        let hwnd = HWND(raw.0);
        clear_maximized_state(hwnd, target);
        set_overlay_staged_invisible(hwnd);
        let width = target.right - target.left;
        let height = target.bottom - target.top;
        // SAFETY: `hwnd` is a live window owned by this UI thread; alpha is already 0.
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                target.left,
                target.top,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
            )
            .map_err(|error| format!("Failed to stage overlay window: {error}"))?;
        }
        if OVERLAY_GENERATION.load(Ordering::Acquire) == generation {
            keep_placed(&placed_window, "prepared");
            sync_overlay_webview(&placed_window, width, height, generation);
        }
        Ok(())
    };
    if is_main_thread() {
        let _ = tx.send(stage());
    } else {
        app.run_on_main_thread(move || {
            let _ = tx.send(stage());
        })
        .map_err(|error| format!("Failed to schedule overlay placement: {error}"))?;
    }
    Ok(rx)
}

/// Waits for `begin_stage_overlay` to finish placing/waking the overlay and emits `overlay-refresh`.
pub fn finish_prepare_overlay(
    app: &tauri::AppHandle,
    staged: mpsc::Receiver<Result<(), String>>,
) -> Result<(), String> {
    staged
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| "Timed out positioning the overlay".to_owned())??;
    app.emit("overlay-refresh", ())
        .map_err(|error| format!("Failed to refresh overlay: {error}"))
}

pub fn overlay_visible(app: &tauri::AppHandle) -> bool {
    OVERLAY_REVEALED.load(Ordering::Acquire)
        && overlay_window(app)
            .ok()
            .and_then(|overlay| overlay.is_visible().ok())
            .unwrap_or(false)
}

pub fn reveal_overlay(app: &tauri::AppHandle) -> Result<(), String> {
    let overlay = overlay_window(app)?;
    let generation = OVERLAY_GENERATION.load(Ordering::Acquire);
    let shown_window = overlay.clone();
    run_on_main_sync(
        app,
        Duration::from_secs(3),
        "overlay reveal",
        move || -> Result<(), String> {
        if OVERLAY_GENERATION.load(Ordering::Acquire) != generation {
            return Ok(());
        }
        let raw = shown_window
            .hwnd()
            .map_err(|error| format!("Overlay window handle unavailable: {error}"))?;
        let hwnd = HWND(raw.0);
        keep_placed(&shown_window, "shown");
        // Wait one DWM vsync so the DirectComposition frame committed by WebView2 before
        // `overlay_ready` is latched before the window becomes opaque.
        // SAFETY: `DwmFlush` has no pointer/handle preconditions.
        let _ = unsafe { DwmFlush() };
        if OVERLAY_GENERATION.load(Ordering::Acquire) != generation {
            return Ok(());
        }
        set_overlay_opaque_interactive(hwnd);
        // SAFETY: `hwnd` is a live window owned by this UI thread.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);
        }
        OVERLAY_REVEALED.store(true, Ordering::Release);
        if let Err(error) = shown_window.set_focus() {
            log::warn!("Failed to focus overlay: {error}");
        }
        Ok(())
    })??;

    // Windows may still move or rescale the window a moment later (displays waking up, a DPI
    // change), so look again shortly after.
    let late = overlay.clone();
    let _ = std::thread::Builder::new()
        .name("snippy-overlay-placement".to_owned())
        .spawn(move || {
            for delay in OVERLAY_RECHECKS {
                std::thread::sleep(delay);
                if OVERLAY_GENERATION.load(Ordering::Acquire) != generation
                    || !OVERLAY_REVEALED.load(Ordering::Acquire)
                {
                    return;
                }
                let check_window = late.clone();
                let _ = late.run_on_main_thread(move || {
                    if OVERLAY_GENERATION.load(Ordering::Acquire) == generation
                        && OVERLAY_REVEALED.load(Ordering::Acquire)
                    {
                        keep_placed(&check_window, "settled");
                    }
                });
            }
        });
    Ok(())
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
        let width = target.right - target.left;
        let height = target.bottom - target.top;
        // SAFETY: as above; the call only moves and sizes this window.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                target.left,
                target.top,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        let _ = window.with_webview(move |webview| {
            // SAFETY: `with_webview` runs on the UI thread with a live WebView2 controller.
            unsafe {
                let controller = webview.controller();
                let mut bounds = Default::default();
                if controller.Bounds(&mut bounds).is_ok() {
                    bounds.left = 0;
                    bounds.top = 0;
                    bounds.right = width.max(1);
                    bounds.bottom = height.max(1);
                    let _ = controller.SetBounds(bounds);
                }
                let _ = controller.NotifyParentWindowPositionChanged();
            }
        });
    }
}

pub fn hide_overlay(app: &tauri::AppHandle) -> Result<(), String> {
    OVERLAY_REVEALED.store(false, Ordering::Release);
    let generation = OVERLAY_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    *INTENDED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    let Some(overlay) = app.get_webview_window(OVERLAY) else {
        return Ok(());
    };
    let target = overlay.clone();
    if run_on_main_sync(app, Duration::from_millis(500), "hiding overlay", move || {
        let _ = hide_overlay_on_main(&target, generation);
    })
    .is_err()
    {
        let _ = hide_overlay_on_main(&overlay, generation);
    }
    // The page drops its copies of the frame (tens of MB on large desktops) until the next snip.
    if let Err(error) = app.emit("overlay-reset", ()) {
        log::warn!("Could not reset the overlay page: {error}");
    }
    Ok(())
}

/// Writes `pixels` straight into a read-only WebView2 `ICoreWebView2SharedBuffer` and posts it to
/// `window`'s script context with `metadata_json`, avoiding Tauri's HTTP IPC copies. Must be
/// called on the UI thread (returns `false` when the WebView2 runtime lacks SharedBuffer support).
pub(crate) fn post_shared_buffer_on_main(
    window: &tauri::WebviewWindow,
    pixels: &[u8],
    metadata_json: &str,
) -> bool {
    if pixels.is_empty() {
        return false;
    }
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Environment12, ICoreWebView2_17, COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
    };
    use windows_core::{Interface, PCWSTR};

    let posted = Arc::new(AtomicBool::new(false));
    let posted_flag = Arc::clone(&posted);
    let ptr = pixels.as_ptr() as usize;
    let len = pixels.len();
    let metadata: Vec<u16> = metadata_json.encode_utf16().chain(Some(0)).collect();

    let call = window.with_webview(move |webview| {
        // SAFETY: `with_webview` runs synchronously on the UI thread while `pixels` is borrowed
        // on this same stack frame; we close our host handle immediately after posting, and JS
        // keeps its own independent mapping until `chrome.webview.releaseBuffer`.
        unsafe {
            let Ok(env12) = webview.environment().cast::<ICoreWebView2Environment12>() else {
                return;
            };
            let Ok(core) = webview.controller().CoreWebView2() else {
                return;
            };
            let Ok(wv17) = core.cast::<ICoreWebView2_17>() else {
                return;
            };
            let Ok(shared) = env12.CreateSharedBuffer(len as u64) else {
                return;
            };
            let mut dest: *mut u8 = std::ptr::null_mut();
            if shared.Buffer(&mut dest).is_ok() && !dest.is_null() {
                std::ptr::copy_nonoverlapping(ptr as *const u8, dest, len);
                if wv17
                    .PostSharedBufferToScript(
                        &shared,
                        COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
                        PCWSTR(metadata.as_ptr()),
                    )
                    .is_ok()
                {
                    posted_flag.store(true, Ordering::Release);
                }
            }
            let _ = shared.Close();
        }
    });
    call.is_ok() && posted.load(Ordering::Acquire)
}

/// Pushes the active capture frame straight from `AppState::session` into the overlay's WebView2
/// shared memory without cloning it. Returns `false` if unavailable (JS falls back to IPC).
pub fn push_overlay_frame(app: &tauri::AppHandle, session_id: u64) -> bool {
    let handle = app.clone();
    run_on_main_sync(
        app,
        Duration::from_secs(2),
        "pushing overlay shared buffer",
        move || {
            let Some(overlay) = handle.get_webview_window(OVERLAY) else {
                return false;
            };
            let state = handle.state::<crate::AppState>();
            let Ok(guard) = state.session.lock() else {
                return false;
            };
            let Some(session) = guard.as_ref().filter(|session| session.id == session_id) else {
                return false;
            };
            let width = session.frame.rgba.width();
            let height = session.frame.rgba.height();
            let metadata = format!(
                r#"{{"kind":"overlay","session":{session_id},"width":{width},"height":{height}}}"#
            );
            post_shared_buffer_on_main(&overlay, session.frame.rgba.as_raw(), &metadata)
        },
    )
    .unwrap_or(false)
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
    let flyout_monitor = app
        .state::<crate::AppState>()
        .config()
        .map(|config| config.behavior.flyout_monitor)
        .unwrap_or_default();
    let monitor = match flyout_monitor {
        crate::config::FlyoutMonitor::Primary => unsafe {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        },
        crate::config::FlyoutMonitor::Capture => {
            let cursor = crate::screen::cursor_position();
            unsafe {
                MonitorFromPoint(
                    POINT {
                        x: cursor.0,
                        y: cursor.1,
                    },
                    MONITOR_DEFAULTTONEAREST,
                )
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_webview_error_matches_logon_hresults_and_ignores_permanent_errors() {
        let crash = r#"Failed to create the main window: runtime error: failed to create webview: WebView2 error: WindowsError(Error { code: HRESULT(0x80070490), message: "Элемент не найден." })"#;
        assert!(is_transient_webview_error(crash));
        assert!(is_transient_webview_error("HRESULT(0X80070490)"));
        assert!(is_transient_webview_error("HRESULT(0x80070005)"));
        assert!(is_transient_webview_error("HRESULT(0x80070020)"));
        assert!(is_transient_webview_error("HRESULT(0x800706BA)"));
        assert!(is_transient_webview_error("HRESULT(0x800706be)"));
        assert!(is_transient_webview_error("HRESULT(0x8007139F)"));

        assert!(!is_transient_webview_error("WindowLabelAlreadyExists"));
        assert!(!is_transient_webview_error("HRESULT(0x80070002)"));
    }

    #[test]
    fn retry_with_delays_recovers_from_transient_errors_and_stops_immediately_on_fatal_ones() {
        let delays = [Duration::from_millis(10), Duration::from_millis(20)];

        let mut slept = Vec::new();
        let recovered = retry_with_delays(
            &delays,
            is_transient_webview_error,
            |attempt| {
                if attempt < 2 {
                    Err("HRESULT(0x80070490)".to_owned())
                } else {
                    Ok("ready")
                }
            },
            |delay, retry, _| slept.push((retry, delay)),
        );
        assert_eq!(recovered, Ok("ready"));
        assert_eq!(
            slept,
            vec![(1, Duration::from_millis(10)), (2, Duration::from_millis(20))]
        );

        let mut fatal_slept = 0_usize;
        let fatal: Result<(), String> = retry_with_delays(
            &delays,
            is_transient_webview_error,
            |_| Err("WindowLabelAlreadyExists".to_owned()),
            |_, _, _| fatal_slept += 1,
        );
        assert_eq!(fatal, Err("WindowLabelAlreadyExists".to_owned()));
        assert_eq!(fatal_slept, 0);

        let mut attempts = 0_usize;
        let exhausted: Result<(), String> = retry_with_delays(
            &delays,
            is_transient_webview_error,
            |attempt| {
                attempts += 1;
                Err(format!("HRESULT(0x80070490) #{attempt}"))
            },
            |_, _, _| {},
        );
        assert_eq!(attempts, 3);
        assert_eq!(exhausted, Err("HRESULT(0x80070490) #2".to_owned()));
    }
}
