//! Windows notifications ("toasts") for finished snips, with Edit / Open folder buttons.
//!
//! A portable, unpackaged app may show toasts once its AppUserModelID is described under
//! `HKCU\Software\Classes\AppUserModelId`. Buttons and clicks use protocol activation: Windows
//! opens a `snippy://` link, which starts `snippy.exe <link>`; that launch is handed to the running
//! Snippy's receiver (see `instances.rs`), which follows the link (see `handle_link`). No COM activator or Start-menu shortcut needed.

use crate::capture::CaptureResult;
use crate::{winreg, AppState};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use tauri::Manager;
use windows::core::{HSTRING, PCWSTR};
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{
    NotificationSetting, ToastNotification, ToastNotificationManager,
};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

struct WinRtGuard {
    uninitialize: bool,
    _same_thread: PhantomData<*const ()>,
}

impl WinRtGuard {
    fn enter() -> Self {
        static MTA_ANCHOR: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        MTA_ANCHOR.get_or_init(|| {
            // SAFETY: keeps the process-wide MTA alive while individual worker threads leave it.
            let _ = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() };
        });
        // SAFETY: paired with RoUninitialize on Drop when S_OK or S_FALSE is returned.
        let result = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        Self {
            uninitialize: result
                .map(|()| true)
                .or_else(|e| {
                    if e.code() == RPC_E_CHANGED_MODE {
                        Ok(false)
                    } else {
                        Err(e)
                    }
                })
                .unwrap_or(false),
            _same_thread: PhantomData,
        }
    }
}

impl Drop for WinRtGuard {
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: matches RoInitialize on this thread.
            unsafe { RoUninitialize() };
        }
    }
}

/// Associates this process with `APP_ID` so Windows 10 routes unpackaged toasts consistently.
pub fn set_process_app_id() {
    let id: Vec<u16> = APP_ID.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `id` is NUL-terminated.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(id.as_ptr())) };
}

pub const APP_ID: &str = "com.snippy.tool";
const SCHEME: &str = "snippy";
const APP_ID_KEY: &str = r"Software\Classes\AppUserModelId\com.snippy.tool";
const SCHEME_KEY: &str = r"Software\Classes\snippy";
const ICON: &[u8] = include_bytes!("../icons/128x128.png");

/// Describes Snippy to the notification system and registers the `snippy://` link it activates.
/// Re-run at startup so a moved portable exe stays reachable.
pub fn register(executable: &Path) -> Result<(), String> {
    let icon = notification_icon()?;
    winreg::set_user_string(APP_ID_KEY, Some("DisplayName"), "Snippy")?;
    winreg::set_user_string(APP_ID_KEY, Some("IconUri"), &icon.to_string_lossy())?;
    winreg::set_user_string(SCHEME_KEY, None, "URL:Snippy")?;
    winreg::set_user_string(SCHEME_KEY, Some("URL Protocol"), "")?;
    winreg::set_user_string(
        &format!(r"{SCHEME_KEY}\shell\open\command"),
        None,
        &format!("\"{}\" \"%1\"", executable.to_string_lossy()),
    )
}

pub fn unregister() -> Result<(), String> {
    winreg::delete_user_tree(APP_ID_KEY)?;
    winreg::delete_user_tree(SCHEME_KEY)
}

fn notification_icon() -> Result<PathBuf, String> {
    let path = crate::config::local_data_dir().join("notification-icon.png");
    let current = std::fs::read(&path).ok();
    if current.as_deref() != Some(ICON) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
        }
        std::fs::write(&path, ICON)
            .map_err(|error| format!("Failed to write {}: {error}", path.display()))?;
    }
    Ok(path)
}

/// Shows "Snip saved" (or "Copied") with the picture and Edit / Open folder buttons.
pub fn show_capture(result: &CaptureResult) -> Result<(), String> {
    let path = result.path.as_deref().map(Path::new);
    let title = if path.is_some() {
        "Snip saved"
    } else {
        "Snip copied to clipboard"
    };
    let name = path
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let detail = format!("{} × {}  {name}", result.width, result.height);
    let edit = link("edit", path);
    let mut actions = format!(
        r#"<action content="Edit" activationType="protocol" arguments="{}"/>"#,
        xml(&edit)
    );
    let mut hero = String::new();
    if let Some(path) = path {
        actions.push_str(&format!(
            r#"<action content="Show in folder" activationType="protocol" arguments="{}"/>"#,
            xml(&link("reveal", Some(path)))
        ));
        hero = format!(
            r#"<image placement="hero" src="{}"/>"#,
            xml(&file_uri(path))
        );
    }
    show(&format!(
        r#"<toast launch="{launch}" activationType="protocol"><visual><binding template="ToastGeneric"><text>{title}</text><text>{detail}</text>{hero}</binding></visual><actions>{actions}</actions></toast>"#,
        launch = xml(&edit),
        title = xml(title),
        detail = xml(&detail),
    ))
}

/// Offers a new version (or a new build of this one), with an Update button that installs it.
pub fn show_update(version: &str, rebuild: bool) -> Result<(), String> {
    let title = if rebuild {
        format!("A fixed build of Snippy {version} is available")
    } else {
        format!("Snippy {version} is available")
    };
    show(&format!(
        r#"<toast launch="{update}" activationType="protocol"><visual><binding template="ToastGeneric"><text>{title}</text><text>Install the update now? Snippy restarts on the new build.</text></binding></visual><actions><action content="Update" activationType="protocol" arguments="{update}"/><action content="Later" activationType="system" arguments="dismiss"/></actions></toast>"#,
        update = xml(&link("update", None)),
        title = xml(&title),
    ))
}

pub fn show_failure(error: &str) -> Result<(), String> {
    show_failure_titled("Snip failed", error)
}

fn show_failure_titled(title: &str, error: &str) -> Result<(), String> {
    show(&format!(
        r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
        xml(title),
        xml(error)
    ))
}

fn show(content: &str) -> Result<(), String> {
    let _winrt = WinRtGuard::enter();
    let document = XmlDocument::new().map_err(|e| e.message().to_string())?;
    document
        .LoadXml(&HSTRING::from(content))
        .map_err(|e| format!("Invalid notification: {}", e.message()))?;
    let toast = ToastNotification::CreateToastNotification(&document)
        .map_err(|e| e.message().to_string())?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))
        .map_err(|e| format!("Windows refused the notification: {}", e.message()))?;
    if let Ok(setting) = notifier.Setting() {
        if setting != NotificationSetting::Enabled {
            return Err("Windows notifications are disabled for Snippy".to_owned());
        }
    }
    let shown = notifier
        .Show(&toast)
        .map_err(|e| format!("Windows refused the notification: {}", e.message()));
    shown
}

/// Builds a RFC 8089 `file:` URI for local and UNC Windows paths, escaping `#`, `?`, `%`, spaces
/// and non-ASCII bytes so WinRT toast hero images load reliably.
fn file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let (prefix, rest) = if let Some(unc) = raw.strip_prefix(r"\\") {
        ("file://", unc)
    } else {
        ("file:///", raw.as_ref())
    };
    let mut uri = String::from(prefix);
    for (index, segment) in rest.split(['\\', '/']).enumerate() {
        if index > 0 {
            uri.push('/');
        }
        // Keep Windows drive colon (`C:`) unencoded in the first segment of a local path.
        if index == 0 && prefix == "file:///" && segment.len() == 2 && segment.ends_with(':') {
            uri.push_str(segment);
        } else {
            uri.push_str(&percent_encode(segment));
        }
    }
    uri
}

/// What a `snippy://` link asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAction {
    /// Open the editor on a capture file, or on the latest snip.
    Edit(Option<PathBuf>),
    Reveal(PathBuf),
    /// Install the available update.
    Update,
}

/// Finds a `snippy://` link in the first launch argument (case-insensitive scheme).
pub fn parse_link<S: AsRef<str>>(args: &[S]) -> Option<LinkAction> {
    let link = args.get(1).map(AsRef::as_ref)?;
    let prefix_len = SCHEME.len() + 3;
    if link.len() < prefix_len
        || !link[..SCHEME.len()].eq_ignore_ascii_case(SCHEME)
        || &link[SCHEME.len()..prefix_len] != "://"
    {
        return None;
    }
    let rest = &link[prefix_len..];
    let (verb, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("path="))
        .map(percent_decode)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    match verb.trim_end_matches('/').to_ascii_lowercase().as_str() {
        "edit" => Some(LinkAction::Edit(path)),
        "reveal" => path.map(LinkAction::Reveal),
        "update" => Some(LinkAction::Update),
        _ => None,
    }
}

/// Carries out a link off the UI thread. Paths are re-validated: anything outside the output
/// folder is refused. On a cold launch, if the link cannot be fulfilled (for example an expired
/// "Edit" toast for an unsaved snip), falls back to showing the main window so Snippy is not left
/// hidden without feedback.
pub fn handle_link(app: &tauri::AppHandle, action: LinkAction, cold_launch: bool) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = match action {
            LinkAction::Edit(path) => crate::editor::open(&app, path.as_deref()),
            LinkAction::Reveal(path) => app
                .state::<AppState>()
                .config()
                .and_then(|config| crate::storage::resolve_capture(&path, &config.output.directory))
                .and_then(|path| crate::storage::reveal(&path)),
            LinkAction::Update => {
                // Only install when automatic update checks are enabled, or an update was already
                // discovered in this session, so an unauthenticated WM_COPYDATA cannot trigger an
                // unsolicited update while checks are turned off.
                let allowed = app
                    .state::<AppState>()
                    .config()
                    .map(|config| config.behavior.check_updates)
                    .unwrap_or(false)
                    || crate::updater::offered_version().is_some();
                if !allowed {
                    log::info!("Ignored snippy://update while update checks are turned off");
                    return;
                }
                match crate::updater::install(&app) {
                    Ok(()) => {}
                    Err(error) if error == crate::updater::ALREADY_INSTALLING => {}
                    Err(error) => {
                        log::warn!("Update failed: {error}");
                        if let Err(error) = show_failure_titled("Update failed", &error) {
                            log::warn!("Could not report the failed update: {error}");
                        }
                    }
                }
                Ok(())
            }
        };
        if let Err(error) = result {
            log::warn!("Could not follow the notification link: {error}");
            if cold_launch {
                let _ = crate::overlay::show_main(&app);
            }
        }
    });
}

fn link(verb: &str, path: Option<&Path>) -> String {
    match path {
        Some(path) => format!(
            "{SCHEME}://{verb}?path={}",
            percent_encode(&path.to_string_lossy())
        ),
        None => format!("{SCHEME}://{verb}"),
    }
}

fn percent_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

fn percent_decode(value: &str) -> String {
    fn hex(byte: u8) -> Option<u8> {
        char::from(byte).to_digit(16).map(|digit| digit as u8)
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                decoded.push(high << 4 | low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::{link, parse_link, percent_decode, percent_encode, LinkAction};
    use std::path::{Path, PathBuf};

    #[test]
    fn links_round_trip_paths_with_spaces_and_unicode() {
        let path = Path::new(r"C:\Users\Ann\Pictures\Snippy\Скрин 1 & 2.png");
        let encoded = link("edit", Some(path));
        assert!(!encoded.contains(' '));
        assert_eq!(
            parse_link(&["snippy.exe", encoded.as_str()]),
            Some(LinkAction::Edit(Some(path.to_path_buf())))
        );
        assert_eq!(percent_decode(&percent_encode("a b%")), "a b%");
    }

    #[test]
    fn unknown_or_missing_links_are_ignored() {
        assert_eq!(parse_link(&["snippy.exe"]), None);
        assert_eq!(
            parse_link(&["snippy.exe", "snippy://delete?path=C%3A%5Cx"]),
            None
        );
        assert_eq!(parse_link(&["snippy.exe", "snippy://reveal"]), None);
        assert_eq!(
            parse_link(&["snippy.exe", "snippy://update/"]),
            Some(LinkAction::Update)
        );
        assert_eq!(
            parse_link(&["snippy.exe", "snippy://edit"]),
            Some(LinkAction::Edit(None))
        );
        assert_eq!(
            parse_link(&["snippy.exe", "snippy://reveal?path=C%3A%5Cx.png"]),
            Some(LinkAction::Reveal(PathBuf::from(r"C:\x.png")))
        );
        // A truncated escape is kept literally instead of panicking.
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%4"), "%4");
    }
}
