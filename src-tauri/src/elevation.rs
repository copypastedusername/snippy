use std::marker::PhantomData;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, HANDLE, HWND, RPC_E_CHANGED_MODE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TokenElevationType, TokenElevationTypeDefault,
    TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_YESNO, SW_HIDE,
    SW_SHOWNORMAL,
};

struct StaComGuard {
    uninitialize: bool,
    _same_thread: PhantomData<*const ()>,
}

impl StaComGuard {
    fn enter() -> Self {
        // SAFETY: balanced by Drop whenever CoInitializeEx returns S_OK or S_FALSE.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self {
            uninitialize: hr.is_ok() && hr != RPC_E_CHANGED_MODE,
            _same_thread: PhantomData,
        }
    }
}

impl Drop for StaComGuard {
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: pairs CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn process_token() -> Result<OwnedHandle, String> {
    let mut token = HANDLE::default();
    // SAFETY: the pseudo handle of this process and an out-parameter local.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|error| format!("Failed to open the process token: {error}"))?;
    Ok(OwnedHandle(token))
}

pub fn is_elevated() -> Result<bool, String> {
    let token = process_token()?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0_u32;
    // SAFETY: the buffer is a TOKEN_ELEVATION of the size given.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    }
    .map_err(|error| format!("Failed to query token elevation: {error}"))?;
    Ok(elevation.TokenIsElevated != 0)
}

/// Whether this Windows account can run Snippy with administrator rights as itself. An
/// administrator has a full token behind its filtered one (or is elevated already); a standard
/// account has neither, and Windows can only elevate it as another account, whose profile,
/// settings and folders are not this user's.
pub fn is_administrator_account() -> Result<bool, String> {
    let token = process_token()?;
    let mut kind = TOKEN_ELEVATION_TYPE::default();
    let mut returned = 0_u32;
    // SAFETY: the buffer is a TOKEN_ELEVATION_TYPE of the size given.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevationType,
            Some((&mut kind as *mut TOKEN_ELEVATION_TYPE).cast()),
            size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut returned,
        )
    }
    .map_err(|error| format!("Failed to query the token elevation type: {error}"))?;
    // Default means no linked token: a standard account, or an administrator without UAC
    // (then already elevated).
    Ok(kind != TokenElevationTypeDefault || is_elevated()?)
}

/// "Run as administrator" applies to this account (an unknown answer counts as yes, as before).
pub fn can_run_as_administrator() -> bool {
    is_administrator_account().unwrap_or_else(|error| {
        log::warn!("Could not tell whether this account is an administrator: {error}");
        true
    })
}

/// True when this process should attempt an elevated hand-over (`run_as_admin` is on, the account
/// can elevate, and we are not already elevated).
pub fn should_hand_over(config: &crate::config::Config) -> bool {
    config.behavior.run_as_admin
        && can_run_as_administrator()
        && matches!(is_elevated(), Ok(false))
}

/// Hands this start over to an elevated copy when "Run as administrator" is on and this process
/// is not elevated. Returns true when this process should exit.
pub fn hand_over_if_configured(config: &crate::config::Config) -> bool {
    if !config.behavior.run_as_admin {
        return false;
    }
    if !can_run_as_administrator() {
        crate::trace::step("standard account: \"Run as administrator\" does not apply, no prompt");
        return false;
    }
    match is_elevated() {
        Ok(false) => hand_over(),
        Ok(true) => false,
        Err(error) => {
            log::warn!("Could not determine elevation status: {error}");
            false
        }
    }
}

/// Starts an elevated copy: through the logon task when it starts this exe (no prompt), else
/// through a UAC prompt. False when neither started one, so this copy carries on unelevated.
fn hand_over() -> bool {
    match crate::autostart::run_elevated_task_for_this_exe() {
        Ok(true) => return true,
        Ok(false) => crate::trace::step("no logon task for this exe; asking Windows to elevate"),
        Err(error) => crate::trace::step(&format!(
            "logon task unusable ({error}); asking Windows to elevate"
        )),
    }
    match relaunch_elevated() {
        Ok(true) => true,
        Ok(false) => {
            log::warn!("Elevation was declined; continuing without administrator rights");
            false
        }
        Err(error) => {
            log::warn!("Could not relaunch elevated: {error}");
            false
        }
    }
}

pub fn relaunch_elevated() -> Result<bool, String> {
    let _com = StaComGuard::enter();
    let executable = std::env::current_exe()
        .map_err(|error| format!("Failed to determine the executable path: {error}"))?;
    let executable: Vec<u16> = executable
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let verb = wide("runas");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(executable.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `verb` and `executable` are NUL-terminated and live across the synchronous call.
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => Ok(true),
        Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => Ok(false),
        Err(error) => Err(format!("Windows refused to elevate Snippy: {error}")),
    }
}

/// Run a program elevated and wait for it to finish. Used for the one-off privileged operations
/// (registering or deleting the logon task) that a medium-integrity process cannot perform.
pub fn run_elevated_and_wait(program: &str, arguments: &[&str]) -> Result<(), String> {
    match run_elevated_for_code(program, arguments)? {
        0 => Ok(()),
        code => Err(format!("Elevated helper failed with exit code {code}")),
    }
}

/// Runs a program elevated, waits for it and returns its exit code. Declining the UAC prompt is
/// reported as such.
pub fn run_elevated_for_code(program: &str, arguments: &[&str]) -> Result<i32, String> {
    let _com = StaComGuard::enter();
    let program: Vec<u16> = wide(program);
    let parameters: Vec<u16> = wide(&quote_arguments(arguments));
    let verb: Vec<u16> = wide("runas");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|error| {
        // ERROR_CANCELLED: the user said no to the UAC prompt.
        if error.code() == ERROR_CANCELLED.to_hresult() {
            "Administrator rights were not given".to_owned()
        } else {
            format!(
                "Windows refused to elevate {}: {error}",
                info_file(&program)
            )
        }
    })?;
    if info.hProcess.is_invalid() {
        return Err("Elevated helper did not start".to_owned());
    }
    let process = OwnedHandle(info.hProcess);
    // SAFETY: `process.0` is a valid process handle owned by `process`.
    let wait = unsafe { WaitForSingleObject(process.0, 60_000) };
    if wait == WAIT_TIMEOUT {
        return Err("The elevated helper did not finish in time".to_owned());
    }
    if wait != WAIT_OBJECT_0 {
        return Err(format!(
            "Failed while waiting for the elevated helper: {}",
            windows::core::Error::from_win32()
        ));
    }
    let mut code = 0_u32;
    unsafe { GetExitCodeProcess(process.0, &mut code) }
        .map_err(|error| format!("Could not read the elevated exit code: {error}"))?;
    Ok(code as i32)
}

/// A native Yes/No question, for problems that occur before any WebView exists.
pub fn ask_yes_no(title: &str, text: &str) -> bool {
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings are NUL-terminated and outlive the modal call.
    let answer = unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONWARNING,
        )
    };
    answer == IDYES
}

/// Like `ask_yes_no`, but No is the default button, for questions whose Yes is destructive.
pub fn ask_yes_no_default_no(title: &str, text: &str) -> bool {
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings are NUL-terminated and outlive the modal call.
    let answer = unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        )
    };
    answer == IDYES
}

/// A native error message, for problems that occur before any WebView exists.
pub fn show_error(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings are NUL-terminated and outlive the modal call.
    unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn info_file(program: &[u16]) -> String {
    String::from_utf16_lossy(&program[..program.len().saturating_sub(1)])
}

/// Quotes arguments following Windows `CommandLineToArgvW` / MSVC CRT rules so trailing
/// backslashes and embedded quotes cannot break out of an argument.
fn quote_arguments(arguments: &[&str]) -> String {
    arguments
        .iter()
        .map(|argument| quote_argument(argument))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_argument(argument: &str) -> String {
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in argument.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                quoted.push('\\');
            }
            quoted.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                quoted.push('\\');
            }
            backslashes = 0;
            quoted.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::quote_arguments;

    #[test]
    fn quotes_trailing_backslashes_and_embedded_quotes_safely() {
        assert_eq!(
            quote_arguments(&[r"C:\Temp\", r#"a\"b"#, "/F"]),
            r#""C:\Temp\\" "a\\\"b" "/F""#
        );
    }
}
