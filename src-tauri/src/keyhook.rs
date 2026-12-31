//! Win+Shift+S on Windows 10.
//!
//! Windows 11 opens an `ms-screenclip:` link for Win+Shift+S, so the user can make Snippy its
//! default app (see `screenclip.rs`). Windows 10 does not: Explorer registers the chord as its own
//! hotkey when it starts and opens its screen clipping directly, whatever app the links open.
//! Snippy takes it there in one of two ways, both owned by one thread with a message loop:
//!
//! - An ordinary hotkey for the chord, tried first. Windows grants it whenever Explorer does not
//!   hold the chord, for example after the user turned Explorer's own Win+S hotkeys off
//!   (`DisabledHotkeys`, which also turns off Win+S Search) and signed in again. Then no hook runs.
//! - Otherwise a low-level keyboard hook, the way PowerToys remaps shortcuts: it sees Win+Shift+S
//!   before Explorer's hotkey does, swallows the S and starts a snip. Win+S and every other key
//!   pass on. Windows removes a low-level hook without notice when it once answers too late, so
//!   the hook is put back every 2 s (the new one in before the old one comes out) and the hotkey
//!   is tried again.
//!
//! The hook thread only pumps messages; starting the snip and writing the log happen on a separate
//! thread it hands notes to without waiting. A low-level hook is also not called while one of
//! Snippy's own windows has the keyboard unless the app leaves Raw Input alone (`lib.rs` sets
//! `DeviceEventFilter::Always`), and it does not see keys meant for elevated windows when Snippy
//! runs without elevation.

use crate::winreg;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYEVENTF_KEYUP, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_CONTROL,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer,
    SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE,
    WH_KEYBOARD_LL, WM_HOTKEY, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN, WM_TIMER,
};

const VK_S: u32 = b'S' as u32;
const VK_PRINT_SCREEN: u32 = VK_SNAPSHOT.0 as u32;
/// An unassigned key, pressed while Win is down so that releasing Win does not open Start
/// (Explorer opens it when Win goes up with no other key in between). PowerToys uses the same key.
const MASK_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xFF);
/// Marks Snippy's own key presses so the hook lets them through untouched.
const SNIPPY_INPUT: usize = 0x534E_4950;
/// How often the hook is put back and the hotkey tried again.
const REFRESH_MS: u32 = 2000;
/// A refresh this much later than due means the hook thread did not run; it is logged.
const LATE_REFRESH_MS: u32 = 1000;
const HOTKEY_ID: i32 = 0x5353;

const EXPLORER_ADVANCED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
/// Letters whose Win hotkeys Explorer leaves alone, read when Explorer starts.
const DISABLED_HOTKEYS_VALUE: &str = "DisabledHotkeys";

/// How the hook decided the S key's current press; its repeats and release follow that decision.
const S_UP: u8 = 0;
const S_PASSED: u8 = 1;
const S_SWALLOWED: u8 = 2;
/// `KBDLLHOOKSTRUCT.time` of the last swallowed S event, used to expire a stuck `S_SWALLOWED`
/// state if the key-up was missed (e.g. UAC, Win+L, or focus moving to an elevated window).
static LAST_SWALLOWED_MS: AtomicU32 = AtomicU32::new(0);
static PS_LAST_SWALLOWED_MS: AtomicU32 = AtomicU32::new(0);
const SWALLOWED_EXPIRE_MS: u32 = 1000;

/// Which Windows capture keys the worker thread intercepts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Targets {
    pub win_shift_s: bool,
    pub print_screen: bool,
}

impl Targets {
    pub fn any(self) -> bool {
        self.win_shift_s || self.print_screen
    }

    fn label(self) -> &'static str {
        match (self.win_shift_s, self.print_screen) {
            (true, true) => "Win+Shift+S and Print Screen",
            (true, false) => "Win+Shift+S",
            (false, true) => "Print Screen",
            (false, false) => "none",
        }
    }
}

struct Worker {
    targets: Targets,
    thread_id: u32,
    handle: JoinHandle<()>,
}

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static WORKER: Mutex<Option<Worker>> = Mutex::new(None);
static HOOK_WIN_SHIFT_S: AtomicBool = AtomicBool::new(false);
static HOOK_PRINT_SCREEN: AtomicBool = AtomicBool::new(false);
static S_STATE: AtomicU8 = AtomicU8::new(S_UP);
static PS_STATE: AtomicU8 = AtomicU8::new(S_UP);

/// What the hook thread hands to the dispatch thread.
enum Note {
    /// The hook took Win+Shift+S: start a snip.
    Snip,
    /// The chord arrived as Snippy's own hotkey: start a snip.
    Hotkey,
    /// The hook thread did not run for this many ms.
    LateRefresh(u32),
    Text(String),
}

/// The dispatch thread's queue. Unbounded, so a snip request is never dropped and the hook never
/// waits; it only fills while the dispatcher is busy, which it rarely is.
static NOTES: OnceLock<Sender<Note>> = OnceLock::new();

/// Hands a note to the dispatch thread without waiting.
fn note(note: Note) {
    if let Some(notes) = NOTES.get() {
        let _ = notes.send(note);
    }
}

/// Starts the dispatch thread once. Without it a swallowed S would start nothing, so the hook is
/// not installed when this fails.
fn start_dispatcher() -> Result<(), String> {
    if NOTES.get().is_some() {
        return Ok(());
    }
    let (sender, receiver) = channel();
    std::thread::Builder::new()
        .name("win-shift-s-notes".to_owned())
        .spawn(move || {
            for note in receiver {
                dispatch(note);
            }
        })
        .map_err(|error| format!("Could not start taking Win+Shift+S: {error}"))?;
    let _ = NOTES.set(sender);
    Ok(())
}

fn dispatch(note: Note) {
    match note {
        Note::Snip => start_snip(),
        Note::Hotkey => {
            log::info!("Win+Shift+S arrived as a hotkey");
            start_snip();
        }
        Note::LateRefresh(late_ms) => {
            log::warn!("The Win+Shift+S hook thread did not run for {late_ms} ms")
        }
        Note::Text(text) => log::info!("{text}"),
    }
}

/// Whether Windows takes Win+Shift+S itself on this build, so Snippy must take it from Windows.
pub fn needed(build: Option<u32>) -> bool {
    crate::screenclip::before_windows_11(build)
}

/// Whether Snippy is taking Win+Shift+S (its thread is running with that target).
pub fn is_win_shift_s_active() -> bool {
    lock_worker()
        .as_ref()
        .is_some_and(|worker| worker.targets.win_shift_s && !worker.handle.is_finished())
}

/// Whether Snippy is taking Print Screen via the keyboard hook (its thread is running with that target).
pub fn is_print_screen_active() -> bool {
    lock_worker()
        .as_ref()
        .is_some_and(|worker| worker.targets.print_screen && !worker.handle.is_finished())
}

fn lock_worker() -> MutexGuard<'static, Option<Worker>> {
    WORKER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Starts, updates, or stops taking Windows capture keys. Keeping the same targets is a no-op;
/// changing targets waits until the previous hook is gone, so two hooks never run at once.
pub fn set_targets(app: &tauri::AppHandle, targets: Targets) -> Result<(), String> {
    let mut worker = lock_worker();
    if worker
        .as_ref()
        .is_some_and(|worker| worker.handle.is_finished())
    {
        if let Some(ended) = worker.take() {
            let _ = ended.handle.join();
        }
        HOOK_WIN_SHIFT_S.store(false, Ordering::Release);
        HOOK_PRINT_SCREEN.store(false, Ordering::Release);
        log::warn!("The keyboard hook thread had stopped");
    }
    if let Some(running) = worker.as_ref() {
        if running.targets == targets {
            return Ok(());
        }
    }
    if let Some(stopping) = worker.take() {
        if let Err((running, error)) = stop(stopping) {
            // Still running: keep it, so no second hook can start beside it.
            *worker = Some(running);
            return Err(error);
        }
    }
    if targets.any() {
        let _ = APP.set(app.clone());
        *worker = Some(start(targets)?);
        log::info!("Snippy takes {} from Windows", targets.label());
    }
    Ok(())
}

/// Ends the worker and waits for it. Gives the worker back if it could not be told to end.
fn stop(worker: Worker) -> Result<(), (Worker, String)> {
    // SAFETY: posting a message to a thread id has no memory-safety requirements.
    let posted = unsafe { PostThreadMessageW(worker.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    match posted {
        Ok(()) => {
            let _ = worker.handle.join();
            Ok(())
        }
        Err(error) => {
            let label = worker.targets.label();
            Err((
                worker,
                format!("Could not stop taking {label}: {}", error.message()),
            ))
        }
    }
}

/// Starts the worker thread and waits until it holds the requested keys (hotkey and/or hook).
fn start(targets: Targets) -> Result<Worker, String> {
    start_dispatcher()?;
    let (sender, receiver) = channel();
    let label = targets.label();
    let handle = std::thread::Builder::new()
        .name("win-shift-s".to_owned())
        .spawn(move || run(targets, &sender))
        .map_err(|error| format!("Could not start taking {label}: {error}"))?;
    let thread_id = receiver
        .recv()
        .map_err(|_| format!("The {label} thread stopped"))??;
    Ok(Worker {
        targets,
        thread_id,
        handle,
    })
}

fn run(targets: Targets, started: &Sender<Result<u32, String>>) {
    let mut message = MSG::default();
    // SAFETY: these calls have no preconditions. Peeking creates the thread's message queue, so
    // messages posted once `started` is answered are kept. Windows removes a hook that answers
    // late, so this mostly idle thread runs ahead of ordinary work.
    let thread = unsafe {
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        GetCurrentThreadId()
    };
    S_STATE.store(S_UP, Ordering::Release);
    PS_STATE.store(S_UP, Ordering::Release);
    let mut hotkey = targets.win_shift_s && claim_hotkey();
    let need_hook = (targets.win_shift_s && !hotkey) || targets.print_screen;
    HOOK_WIN_SHIFT_S.store(targets.win_shift_s && !hotkey, Ordering::Release);
    HOOK_PRINT_SCREEN.store(targets.print_screen, Ordering::Release);
    let mut hook = None;
    if need_hook {
        match install() {
            Ok(installed) => hook = Some(installed),
            Err(error) => {
                HOOK_WIN_SHIFT_S.store(false, Ordering::Release);
                HOOK_PRINT_SCREEN.store(false, Ordering::Release);
                if hotkey {
                    // SAFETY: `hotkey` was registered on this thread above.
                    unsafe {
                        let _ = UnregisterHotKey(None, HOTKEY_ID);
                    }
                }
                let _ = started.send(Err(error));
                return;
            }
        }
    }
    if targets.win_shift_s {
        note(Note::Text(
            if hotkey {
                "Win+Shift+S: Windows left it free; Snippy holds it as a hotkey"
            } else {
                "Win+Shift+S: Windows holds it; Snippy hooks the keyboard"
            }
            .to_owned(),
        ));
    }
    if targets.print_screen {
        note(Note::Text(
            "Print Screen: Snippy hooks the keyboard".to_owned(),
        ));
    }
    let _ = started.send(Ok(thread));
    // Only run the 2 s refresh timer while a keyboard hook is installed.
    let mut timer = if need_hook {
        // SAFETY: a thread timer without a window posts WM_TIMER to this thread's queue.
        let id = unsafe { SetTimer(None, 0, REFRESH_MS, None) };
        if id == 0 {
            note(Note::Text(
                "No timer for the keyboard hook; a hook Windows drops is not put back".to_owned(),
            ));
        }
        id
    } else {
        0
    };
    let mut last_refresh = now_ms();

    loop {
        // SAFETY: `message` is a valid MSG; GetMessageW returns 0 on WM_QUIT and -1 on failure.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) }.0;
        if result == -1 {
            note(Note::Text(format!(
                "The {} thread stopped: {}",
                targets.label(),
                windows::core::Error::from_win32().message()
            )));
            break;
        }
        if result == 0 {
            break;
        }
        match message.message {
            WM_HOTKEY => note(Note::Hotkey),
            WM_TIMER => {
                let now = now_ms();
                let late_ms = now.wrapping_sub(last_refresh).saturating_sub(REFRESH_MS);
                last_refresh = now;
                if late_ms >= LATE_REFRESH_MS {
                    note(Note::LateRefresh(late_ms));
                }
                if targets.win_shift_s && !hotkey && claim_hotkey() {
                    hotkey = true;
                    HOOK_WIN_SHIFT_S.store(false, Ordering::Release);
                    note(Note::Text(
                        "Win+Shift+S is free now; Snippy holds it as a hotkey".to_owned(),
                    ));
                }
                let still_need_hook = (targets.win_shift_s && !hotkey) || targets.print_screen;
                if !still_need_hook {
                    if let Some(unneeded) = hook.take() {
                        remove(unneeded);
                    }
                    if timer != 0 {
                        // SAFETY: `timer` was created on this thread above.
                        let _ = unsafe { KillTimer(None, timer) };
                        timer = 0;
                    }
                } else {
                    refresh(&mut hook);
                }
            }
            _ => {}
        }
    }
    HOOK_WIN_SHIFT_S.store(false, Ordering::Release);
    HOOK_PRINT_SCREEN.store(false, Ordering::Release);
    // SAFETY: the timer and the hotkey belong to this thread and are released once.
    unsafe {
        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
        if hotkey {
            let _ = UnregisterHotKey(None, HOTKEY_ID);
        }
    }
    if let Some(hook) = hook {
        remove(hook);
    }
    note(Note::Text(format!(
        "Snippy no longer takes {}",
        targets.label()
    )));
}

/// Milliseconds on the system tick clock.
fn now_ms() -> u32 {
    // SAFETY: GetTickCount has no preconditions.
    unsafe { GetTickCount() }
}

fn install() -> Result<HHOOK, String> {
    // SAFETY: the procedure lives for the whole program and the module is this executable.
    unsafe {
        GetModuleHandleW(None)
            .and_then(|module| SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), module, 0))
    }
    .map_err(|error| format!("Could not take Win+Shift+S: {}", error.message()))
}

/// Puts a fresh hook in before removing the old one, so no press falls between the two.
fn refresh(hook: &mut Option<HHOOK>) {
    match install() {
        Ok(fresh) => {
            if let Some(old) = hook.replace(fresh) {
                remove(old);
            }
        }
        Err(error) => note(Note::Text(error)),
    }
}

fn remove(hook: HHOOK) {
    // SAFETY: the hook was installed by this thread and is removed once.
    if let Err(error) = unsafe { UnhookWindowsHookEx(hook) } {
        // Windows evicted the hook, so any key-up while it was gone was missed.
        S_STATE.store(S_UP, Ordering::Release);
        PS_STATE.store(S_UP, Ordering::Release);
        note(Note::Text(format!(
            "Windows had already dropped the keyboard hook: {}",
            error.message()
        )));
    }
}

/// Registers Win+Shift+S as an ordinary hotkey of this thread. Windows grants it only while
/// Explorer does not hold the chord.
fn claim_hotkey() -> bool {
    // SAFETY: a hotkey without a window posts WM_HOTKEY to this thread's queue.
    unsafe { RegisterHotKey(None, HOTKEY_ID, MOD_WIN | MOD_SHIFT | MOD_NOREPEAT, VK_S) }.is_ok()
}

fn start_snip() {
    let Some(app) = APP.get() else { return };
    // `capture::request_start` is thread-safe and immediately spawns the capture worker, so
    // calling it directly here avoids an extra round-trip through the UI message queue.
    crate::start_default_snip(app);
}

/// Whether Explorer's own Win+S hotkeys (Search and Win+Shift+S) are turned off.
pub fn windows_hotkey_off() -> bool {
    winreg::read_user_string(EXPLORER_ADVANCED_KEY, DISABLED_HOTKEYS_VALUE)
        .is_some_and(|letters| letters.chars().any(|c| c.eq_ignore_ascii_case(&'S')))
}

/// Turns Explorer's own Win+S hotkeys off or back on. Explorer reads this when it starts, so it
/// takes effect after the user signs in again. Other letters in the value are kept. Only Windows
/// 10 needs it; elsewhere the request is refused.
pub fn set_windows_hotkey_off(off: bool) -> Result<(), String> {
    static WRITING: Mutex<()> = Mutex::new(());
    if !needed(crate::screenclip::windows_build()) {
        return Err("Only Windows 10 needs Windows' own Win+Shift+S turned off".to_owned());
    }
    let _writing = WRITING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let current = winreg::try_read_user_string(EXPLORER_ADVANCED_KEY, DISABLED_HOTKEYS_VALUE)?
        .unwrap_or_default();
    let letters = with_letter(&current, 'S', off);
    if letters == current {
        return Ok(());
    }
    if letters.is_empty() {
        winreg::delete_user_value(EXPLORER_ADVANCED_KEY, DISABLED_HOTKEYS_VALUE)
    } else {
        winreg::set_user_string(
            EXPLORER_ADVANCED_KEY,
            Some(DISABLED_HOTKEYS_VALUE),
            &letters,
        )
    }
}

fn with_letter(letters: &str, letter: char, present: bool) -> String {
    let mut kept: String = letters
        .chars()
        .filter(|c| !c.eq_ignore_ascii_case(&letter))
        .collect();
    if present {
        kept.push(letter);
    }
    kept
}

/// The modifiers held when a key arrives.
#[derive(Clone, Copy, Default)]
struct Modifiers {
    win: bool,
    shift: bool,
    ctrl: bool,
    alt: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Action {
    PassOn = 0,
    /// Swallow the key and start a snip.
    Snip = 1,
    /// Swallow the key (a repeat or the release of a swallowed press).
    Swallow = 2,
}

/// Decides what to do with one key event. `s_state` is how the S key's current press was decided;
/// its repeats and release follow that first decision, so a press is never half taken.
fn decide(vk: u32, down: bool, ours: bool, held: Modifiers, s_state: &AtomicU8) -> Action {
    if ours || vk != VK_S {
        return Action::PassOn;
    }
    if !down {
        return if s_state.swap(S_UP, Ordering::AcqRel) == S_SWALLOWED {
            Action::Swallow
        } else {
            Action::PassOn
        };
    }
    match s_state.load(Ordering::Acquire) {
        S_SWALLOWED => Action::Swallow,
        S_PASSED => Action::PassOn,
        _ if held.win && held.shift && !held.ctrl && !held.alt => {
            s_state.store(S_SWALLOWED, Ordering::Release);
            Action::Snip
        }
        _ => {
            s_state.store(S_PASSED, Ordering::Release);
            Action::PassOn
        }
    }
}

/// Decides what to do with a Print Screen event. Only bare Print Screen is taken so Alt+PrtScn
/// and Win+PrtScn keep working as in Windows.
fn decide_print_screen(
    vk: u32,
    down: bool,
    ours: bool,
    held: Modifiers,
    ps_state: &AtomicU8,
) -> Action {
    if ours || vk != VK_PRINT_SCREEN {
        return Action::PassOn;
    }
    if !down {
        return if ps_state.swap(S_UP, Ordering::AcqRel) == S_SWALLOWED {
            Action::Swallow
        } else {
            Action::PassOn
        };
    }
    match ps_state.load(Ordering::Acquire) {
        S_SWALLOWED => Action::Swallow,
        S_PASSED => Action::PassOn,
        _ if !held.win && !held.shift && !held.ctrl && !held.alt => {
            ps_state.store(S_SWALLOWED, Ordering::Release);
            Action::Snip
        }
        _ => {
            ps_state.store(S_PASSED, Ordering::Release);
            Action::PassOn
        }
    }
}

fn is_held(key: VIRTUAL_KEY) -> bool {
    // SAFETY: GetAsyncKeyState only reads the key state. The high bit is set while the key is down.
    unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
}

/// The other keys' state when S goes down. Only the key being processed lags behind in
/// GetAsyncKeyState inside the hook; Win, Shift, Ctrl and Alt went down before it.
fn held_modifiers() -> Modifiers {
    Modifiers {
        win: is_held(VK_LWIN) || is_held(VK_RWIN),
        shift: is_held(VK_SHIFT) || is_held(VK_LSHIFT) || is_held(VK_RSHIFT),
        ctrl: is_held(VK_CONTROL),
        alt: is_held(VK_MENU),
    }
}

/// Presses and releases the mask key so that releasing Win afterwards does not open Start.
fn mask_start_menu() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: MASK_KEY,
                dwFlags: flags,
                dwExtraInfo: SNIPPY_INPUT,
                ..Default::default()
            },
        },
    };
    let inputs = [key(Default::default()), key(KEYEVENTF_KEYUP)];
    // SAFETY: the inputs are valid keyboard events and the size is that of INPUT.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        note(Note::Text(
            "Windows refused the key that keeps Start closed after Win+Shift+S".to_owned(),
        ));
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to the event's KBDLLHOOKSTRUCT.
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = wparam.0 as u32;
        let down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
        let ours = event.dwExtraInfo == SNIPPY_INPUT;
        if event.vkCode == VK_S && HOOK_WIN_SHIFT_S.load(Ordering::Acquire) {
            let held = if down && !ours {
                // Recover from a missed key-up (elevated focus, UAC, Win+L):
                // - If `S_PASSED` but Windows reports S is currently up, the previous release was missed.
                // - If `S_SWALLOWED` and it has been longer than any key-repeat interval, or Win+Shift
                //   are no longer held, the swallowed release was missed.
                let state = S_STATE.load(Ordering::Acquire);
                let modifiers = held_modifiers();
                if state == S_PASSED && !is_held(VIRTUAL_KEY(VK_S as u16)) {
                    S_STATE.store(S_UP, Ordering::Release);
                } else if state == S_SWALLOWED {
                    let elapsed = event
                        .time
                        .wrapping_sub(LAST_SWALLOWED_MS.load(Ordering::Acquire));
                    if elapsed > SWALLOWED_EXPIRE_MS || !(modifiers.win && modifiers.shift) {
                        S_STATE.store(S_UP, Ordering::Release);
                    }
                }
                modifiers
            } else {
                Modifiers::default()
            };
            let action = decide(event.vkCode, down, ours, held, &S_STATE);
            match action {
                Action::PassOn => {}
                Action::Swallow => {
                    if down {
                        LAST_SWALLOWED_MS.store(event.time, Ordering::Release);
                    }
                    return LRESULT(1);
                }
                Action::Snip => {
                    LAST_SWALLOWED_MS.store(event.time, Ordering::Release);
                    mask_start_menu();
                    note(Note::Snip);
                    return LRESULT(1);
                }
            }
        } else if event.vkCode == VK_PRINT_SCREEN && HOOK_PRINT_SCREEN.load(Ordering::Acquire) {
            let held = if down && !ours {
                let state = PS_STATE.load(Ordering::Acquire);
                let modifiers = held_modifiers();
                if state == S_PASSED && !is_held(VK_SNAPSHOT) {
                    PS_STATE.store(S_UP, Ordering::Release);
                } else if state == S_SWALLOWED {
                    let elapsed = event
                        .time
                        .wrapping_sub(PS_LAST_SWALLOWED_MS.load(Ordering::Acquire));
                    if elapsed > SWALLOWED_EXPIRE_MS
                        || modifiers.win
                        || modifiers.shift
                        || modifiers.ctrl
                        || modifiers.alt
                    {
                        PS_STATE.store(S_UP, Ordering::Release);
                    }
                }
                modifiers
            } else {
                Modifiers::default()
            };
            let action = decide_print_screen(event.vkCode, down, ours, held, &PS_STATE);
            match action {
                Action::PassOn => {}
                Action::Swallow => {
                    if down {
                        PS_LAST_SWALLOWED_MS.store(event.time, Ordering::Release);
                    }
                    return LRESULT(1);
                }
                Action::Snip => {
                    PS_LAST_SWALLOWED_MS.store(event.time, Ordering::Release);
                    note(Note::Snip);
                    return LRESULT(1);
                }
            }
        }
    }
    // SAFETY: passes the event on unchanged, as every hook must for keys it does not take.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::{
        decide, decide_print_screen, needed, with_letter, Action, Modifiers, S_UP, VK_PRINT_SCREEN,
        VK_S,
    };
    use std::sync::atomic::AtomicU8;

    const WIN_SHIFT: Modifiers = Modifiers {
        win: true,
        shift: true,
        ctrl: false,
        alt: false,
    };
    const NONE: Modifiers = Modifiers {
        win: false,
        shift: false,
        ctrl: false,
        alt: false,
    };

    #[test]
    fn win_shift_s_snips_once_and_its_repeats_and_release_are_swallowed() {
        let state = AtomicU8::new(S_UP);
        assert_eq!(decide(VK_S, true, false, WIN_SHIFT, &state), Action::Snip);
        assert_eq!(
            decide(VK_S, true, false, WIN_SHIFT, &state),
            Action::Swallow
        );
        // The release is swallowed even when Win and Shift went up first.
        assert_eq!(decide(VK_S, false, false, NONE, &state), Action::Swallow);
        assert_eq!(decide(VK_S, true, false, NONE, &state), Action::PassOn);
        assert_eq!(decide(VK_S, false, false, NONE, &state), Action::PassOn);
    }

    #[test]
    fn a_held_s_that_passed_is_not_taken_when_win_and_shift_come_later() {
        let state = AtomicU8::new(S_UP);
        assert_eq!(decide(VK_S, true, false, NONE, &state), Action::PassOn);
        assert_eq!(decide(VK_S, true, false, WIN_SHIFT, &state), Action::PassOn);
        assert_eq!(
            decide(VK_S, false, false, WIN_SHIFT, &state),
            Action::PassOn
        );
        assert_eq!(decide(VK_S, true, false, WIN_SHIFT, &state), Action::Snip);
    }

    #[test]
    fn other_chords_and_keys_pass_through() {
        let state = AtomicU8::new(S_UP);
        let win_s = Modifiers {
            shift: false,
            ..WIN_SHIFT
        };
        let ctrl_win_shift = Modifiers {
            ctrl: true,
            ..WIN_SHIFT
        };
        assert_eq!(decide(VK_S, true, false, win_s, &state), Action::PassOn);
        assert_eq!(decide(VK_S, false, false, win_s, &state), Action::PassOn);
        assert_eq!(
            decide(VK_S, true, false, ctrl_win_shift, &state),
            Action::PassOn
        );
        assert_eq!(decide(VK_S, false, false, NONE, &state), Action::PassOn);
        assert_eq!(
            decide(u32::from(b'A'), true, false, WIN_SHIFT, &state),
            Action::PassOn
        );
        assert_eq!(decide(VK_S, true, true, WIN_SHIFT, &state), Action::PassOn);
    }

    #[test]
    fn only_windows_10_needs_the_takeover() {
        assert!(needed(Some(19045)));
        assert!(!needed(Some(22000)));
        assert!(!needed(Some(26100)));
        assert!(!needed(None));
    }

    #[test]
    fn a_thread_timer_without_a_window_reaches_the_message_loop() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMessageW, KillTimer, PeekMessageW, SetTimer, MSG, PM_NOREMOVE, WM_TIMER,
        };
        let ticks = std::thread::spawn(|| {
            let mut message = MSG::default();
            // SAFETY: as in `run`: a queue, a windowless timer, and a bounded message loop.
            unsafe {
                let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                let timer = SetTimer(None, 0, 50, None);
                let mut ticks = 0;
                while ticks < 3 && GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    if message.message == WM_TIMER {
                        ticks += 1;
                    }
                }
                let _ = KillTimer(None, timer);
                ticks
            }
        })
        .join()
        .expect("timer thread");
        assert_eq!(ticks, 3);
    }

    #[test]
    fn explorer_hotkey_letters_keep_the_others() {
        assert_eq!(with_letter("", 'S', true), "S");
        assert_eq!(with_letter("QE", 'S', true), "QES");
        assert_eq!(with_letter("QsE", 'S', true), "QES");
        assert_eq!(with_letter("QSE", 'S', false), "QE");
        assert_eq!(with_letter("S", 'S', false), "");
    }

    #[test]
    fn bare_print_screen_snips_once_and_swallows_repeats_and_release() {
        let state = AtomicU8::new(S_UP);
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, true, false, NONE, &state),
            Action::Snip
        );
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, true, false, NONE, &state),
            Action::Swallow
        );
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, false, false, NONE, &state),
            Action::Swallow
        );
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, true, false, NONE, &state),
            Action::Snip
        );
    }

    #[test]
    fn modified_or_injected_print_screen_passes_through() {
        let state = AtomicU8::new(S_UP);
        let alt = Modifiers {
            alt: true,
            ..NONE
        };
        let win = Modifiers {
            win: true,
            ..NONE
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..NONE
        };
        let shift = Modifiers {
            shift: true,
            ..NONE
        };
        for held in [alt, win, ctrl, shift] {
            assert_eq!(
                decide_print_screen(VK_PRINT_SCREEN, true, false, held, &state),
                Action::PassOn
            );
            assert_eq!(
                decide_print_screen(VK_PRINT_SCREEN, false, false, NONE, &state),
                Action::PassOn
            );
        }
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, true, true, NONE, &state),
            Action::PassOn
        );
        assert_eq!(
            decide_print_screen(VK_S, true, false, NONE, &state),
            Action::PassOn
        );
    }

    #[test]
    fn held_modified_print_screen_does_not_fire_when_modifier_is_released() {
        let state = AtomicU8::new(S_UP);
        let alt = Modifiers {
            alt: true,
            ..NONE
        };
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, true, false, alt, &state),
            Action::PassOn
        );
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, true, false, NONE, &state),
            Action::PassOn
        );
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, false, false, NONE, &state),
            Action::PassOn
        );
        assert_eq!(
            decide_print_screen(VK_PRINT_SCREEN, true, false, NONE, &state),
            Action::Snip
        );
    }
}
