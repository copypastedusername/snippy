//! Remembers where the main window was, so it reopens on the same screen instead of the centre.
//!
//! The position is machine-specific (it depends on the monitor layout), so it lives in the local
//! data folder, not in the roaming config. A saved position is used only while a monitor is still
//! there; the window is pulled fully into that monitor's work area. With no monitor at that spot
//! (unplugged, layout changed) the saved position is forgotten and the window is centred, both at
//! start and when the window is shown again from the tray.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{PhysicalPosition, PhysicalSize};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONULL,
};

/// Moves arrive continuously while dragging; the position is written once it settles.
const SAVE_DELAY: Duration = Duration::from_millis(600);
/// Windows parks minimised windows around (-32000, -32000); never remember that.
const MINIMIZED_COORDINATE: i32 = -30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Placement {
    x: i32,
    y: i32,
}

static LATEST: Mutex<Option<Placement>> = Mutex::new(None);
static FILE_IO: Mutex<()> = Mutex::new(());
static SAVE_SCHEDULED: AtomicBool = AtomicBool::new(false);

fn path() -> PathBuf {
    crate::config::local_data_dir().join("window.json")
}

/// Puts the window where it was last time, if that place is still on a monitor.
pub fn restore(window: &tauri::WebviewWindow) {
    let Some(saved) = std::fs::read(path())
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Placement>(&bytes).ok())
    else {
        return;
    };
    let Ok(size) = window.outer_size() else {
        return;
    };
    let Some(work_area) = work_area_at(saved, size) else {
        log::info!("The screen Snippy was last on is gone; centring the window");
        forget();
        return;
    };
    let target = fit_into(saved, size, work_area);
    if let Err(error) = window.set_position(PhysicalPosition::new(target.x, target.y)) {
        log::warn!("Could not restore the window position: {error}");
        return;
    }
    // Crossing to a monitor with a different DPI rescales the window; re-fit with its actual size.
    keep_on_screen(window);
}

/// Before the window is shown: if the screen it sits on has gone away (while it was hidden in the
/// tray), centre it and forget the saved position; if it hangs off its screen, pull it back in.
pub fn keep_on_screen(window: &tauri::WebviewWindow) {
    let (Ok(position), Ok(size)) = (window.outer_position(), window.outer_size()) else {
        return;
    };
    if position.x <= MINIMIZED_COORDINATE || position.y <= MINIMIZED_COORDINATE {
        return;
    }
    let at = Placement {
        x: position.x,
        y: position.y,
    };
    let moved = match work_area_at(at, size) {
        Some(area) => {
            let fitted = fit_into(at, size, area);
            if fitted == at {
                return;
            }
            window.set_position(PhysicalPosition::new(fitted.x, fitted.y))
        }
        None => {
            log::info!("The main window's screen is gone; centring it");
            forget();
            window.center()
        }
    };
    if let Err(error) = moved {
        log::warn!("Could not move the main window onto a screen: {error}");
    }
}

fn forget() {
    let _io = FILE_IO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *LATEST
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    match std::fs::remove_file(path()) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => log::warn!("Could not forget the window position: {error}"),
    }
}

/// Records a move of the main window; written to disk once the window stops moving.
pub fn remember(position: PhysicalPosition<i32>) {
    if position.x <= MINIMIZED_COORDINATE || position.y <= MINIMIZED_COORDINATE {
        return;
    }
    *LATEST
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Placement {
        x: position.x,
        y: position.y,
    });
    if SAVE_SCHEDULED.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(SAVE_DELAY);
        SAVE_SCHEDULED.store(false, Ordering::Release);
        let _io = FILE_IO
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let latest = *LATEST
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(placement) = latest {
            save(placement);
        }
    });
}

fn save(placement: Placement) {
    let path = path();
    let result = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            serde_json::to_vec(&placement)
                .map_err(std::io::Error::other)
                .and_then(|json| {
                    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
                    std::fs::write(&temp, json)?;
                    if let Err(error) = std::fs::rename(&temp, &path) {
                        let _ = std::fs::remove_file(&temp);
                        return Err(error);
                    }
                    Ok(())
                })
        });
    if let Err(error) = result {
        log::warn!("Could not remember the window position: {error}");
    }
}

/// The work area of the monitor intersecting the window rectangle, if any.
fn work_area_at(at: Placement, size: PhysicalSize<u32>) -> Option<RECT> {
    let rect = RECT {
        left: at.x,
        top: at.y,
        right: at.x.saturating_add(i32::try_from(size.width).unwrap_or(i32::MAX)),
        bottom: at.y.saturating_add(i32::try_from(size.height).unwrap_or(i32::MAX)),
    };
    // SAFETY: plain Win32 queries; `info` is sized as the API requires.
    unsafe {
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcWork)
    }
}

/// Moves the window just enough to be fully inside `area` (top-left wins if it is too big).
fn fit_into(at: Placement, size: PhysicalSize<u32>, area: RECT) -> Placement {
    let width = i32::try_from(size.width).unwrap_or(i32::MAX);
    let height = i32::try_from(size.height).unwrap_or(i32::MAX);
    let clamp = |value: i32, low: i32, high: i32, extent: i32| {
        value.min(high.saturating_sub(extent)).max(low)
    };
    Placement {
        x: clamp(at.x, area.left, area.right, width),
        y: clamp(at.y, area.top, area.bottom, height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    const SIZE: PhysicalSize<u32> = PhysicalSize {
        width: 560,
        height: 460,
    };

    #[test]
    fn a_window_inside_the_work_area_stays_put() {
        let at = Placement { x: 300, y: 200 };
        assert_eq!(fit_into(at, SIZE, AREA), at);
    }

    #[test]
    fn a_window_hanging_off_an_edge_is_pulled_back_in() {
        assert_eq!(
            fit_into(Placement { x: 1700, y: 900 }, SIZE, AREA),
            Placement { x: 1360, y: 580 }
        );
        assert_eq!(
            fit_into(Placement { x: -50, y: -10 }, SIZE, AREA),
            Placement { x: 0, y: 0 }
        );
    }

    #[test]
    fn a_window_bigger_than_the_area_keeps_its_top_left_visible() {
        let small = RECT {
            left: 100,
            top: 50,
            right: 500,
            bottom: 400,
        };
        assert_eq!(
            fit_into(Placement { x: 300, y: 300 }, SIZE, small),
            Placement { x: 100, y: 50 }
        );
    }

    #[test]
    fn far_away_positions_have_no_monitor() {
        assert!(work_area_at(
            Placement {
                x: 900_000,
                y: 900_000
            },
            SIZE
        )
        .is_none());
    }

    #[test]
    fn saved_placements_round_trip_and_garbage_is_ignored() {
        let json = serde_json::to_vec(&Placement { x: -1080, y: 12 }).unwrap();
        assert_eq!(
            serde_json::from_slice::<Placement>(&json).unwrap(),
            Placement { x: -1080, y: 12 }
        );
        assert!(serde_json::from_slice::<Placement>(b"{\"x\":\"a\"}").is_err());
    }
}
