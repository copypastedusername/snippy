//! A never-shown window with its own thread and message loop, for Windows messages that only reach
//! a window (launch hand-overs, session and display notifications).

use std::sync::mpsc;
use std::thread::JoinHandle;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetMessageW, PostMessageW, RegisterClassExW,
    TranslateMessage, MSG, WINDOW_EX_STYLE, WM_APP, WNDCLASSEXW, WNDPROC, WS_OVERLAPPED,
};

/// Message posted to request clean destruction of the hidden window on its owning thread.
pub const WM_SHUTDOWN: u32 = WM_APP + 1;

/// Keeps a handle to the hidden window so the caller can shut it down cleanly on exit.
pub struct HiddenWindow {
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl HiddenWindow {
    pub fn hwnd(&self) -> Option<HWND> {
        (self.hwnd != 0).then_some(HWND(self.hwnd as *mut _))
    }

    pub fn close(mut self) {
        if self.hwnd != 0 {
            // SAFETY: posting our shutdown message to the window created by `spawn`.
            let _ = unsafe {
                PostMessageW(HWND(self.hwnd as *mut _), WM_SHUTDOWN, WPARAM(0), LPARAM(0))
            };
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Creates the window on a thread named `thread`, calls `on_created` with it on that thread before
/// returning, then runs its message loop; `on_closed` runs if that loop ever ends. Returns once
/// `on_created` has finished, or why the window could not be created.
///
/// It is a top-level window rather than a message-only one: message-only windows miss broadcasts
/// such as `WM_DISPLAYCHANGE`, and other processes cannot find them by class and title.
pub fn spawn(
    thread: &str,
    class: &'static str,
    title: &'static str,
    procedure: WNDPROC,
    on_created: impl FnOnce(HWND) + Send + 'static,
    on_closed: impl FnOnce(HWND) + Send + 'static,
) -> Result<HiddenWindow, String> {
    let (created, outcome) = mpsc::channel();
    let handle = std::thread::Builder::new()
        .name(thread.to_owned())
        .spawn(move || match create(class, title, procedure) {
            Ok(window) => {
                on_created(window);
                let _ = created.send(Ok(window.0 as isize));
                run_message_loop();
                on_closed(window);
            }
            Err(error) => {
                let _ = created.send(Err(error));
            }
        })
        .map_err(|error| format!("Could not start the {thread} thread: {error}"))?;
    let hwnd = outcome
        .recv()
        .map_err(|_| format!("The {thread} thread stopped before creating its window"))??;
    Ok(HiddenWindow {
        hwnd,
        thread: Some(handle),
    })
}

fn create(class: &str, title: &str, procedure: WNDPROC) -> Result<HWND, String> {
    let class = wide(class);
    let title = wide(title);
    // SAFETY: the class and title are NUL-terminated and outlive both calls; the window belongs
    // to the calling thread, which runs its message loop afterwards.
    unsafe {
        let instance =
            GetModuleHandleW(None).map_err(|error| format!("GetModuleHandleW failed: {error}"))?;
        let window_class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: procedure,
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(&window_class) == 0 {
            let error = windows::core::Error::from_win32();
            if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(format!("RegisterClassExW failed: {error}"));
            }
        }
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            instance,
            None,
        )
        .map_err(|error| format!("CreateWindowExW failed: {error}"))
    }
}

fn run_message_loop() {
    let mut message = MSG::default();
    loop {
        // SAFETY: the standard loop for the windows this thread created.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) }.0;
        match result {
            0 => return, // WM_QUIT
            -1 => {
                log::warn!(
                    "A hidden window's message loop failed: {}",
                    windows::core::Error::from_win32()
                );
                return;
            }
            _ => {
                // SAFETY: `message` was just filled in by GetMessageW.
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
