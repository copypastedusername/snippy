use serde::Serialize;
use std::ffi::c_void;
use std::mem::size_of;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetClientRect, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    GWL_EXSTYLE, WS_EX_TOOLWINDOW,
};

#[derive(Debug, Clone, Serialize)]
pub struct WindowEntry {
    pub id: u64,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

pub fn top_level_windows(origin: (i32, i32), bounds: (u32, u32)) -> Vec<WindowEntry> {
    struct Context {
        origin: (i32, i32),
        bounds: (u32, u32),
        process_id: u32,
        windows: Vec<WindowEntry>,
    }

    unsafe extern "system" fn callback(window: HWND, data: LPARAM) -> BOOL {
        let context = &mut *(data.0 as *mut Context);
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return true.into();
        }

        let mut process_id = 0;
        GetWindowThreadProcessId(window, Some(&mut process_id));
        if process_id == context.process_id {
            return true.into();
        }
        if GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return true.into();
        }

        let mut cloaked = 0_u32;
        if DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return true.into();
        }

        let mut class_buffer = [0_u16; 256];
        let class_length = GetClassNameW(window, &mut class_buffer);
        if class_length > 0 {
            let class_name = String::from_utf16_lossy(&class_buffer[..class_length as usize]);
            if matches!(class_name.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
                return true.into();
            }
        }

        let title_length = GetWindowTextLengthW(window);
        if title_length <= 0 || title_length > 32_767 {
            return true.into();
        }
        let mut title_buffer = vec![0_u16; title_length as usize + 1];
        let copied = GetWindowTextW(window, &mut title_buffer);
        if copied <= 0 {
            return true.into();
        }
        let title = String::from_utf16_lossy(&title_buffer[..copied as usize]);
        if title.trim().is_empty() {
            return true.into();
        }

        let mut rect = RECT::default();
        if DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(window, &mut rect).is_err()
        {
            return true.into();
        }

        let frame_left = i64::from(context.origin.0);
        let frame_top = i64::from(context.origin.1);
        let frame_right = frame_left + i64::from(context.bounds.0);
        let frame_bottom = frame_top + i64::from(context.bounds.1);
        let left = i64::from(rect.left).clamp(frame_left, frame_right);
        let top = i64::from(rect.top).clamp(frame_top, frame_bottom);
        let right = i64::from(rect.right).clamp(frame_left, frame_right);
        let bottom = i64::from(rect.bottom).clamp(frame_top, frame_bottom);
        if right <= left || bottom <= top {
            return true.into();
        }

        context.windows.push(WindowEntry {
            id: window.0 as usize as u64,
            title,
            x: (left - frame_left) as i32,
            y: (top - frame_top) as i32,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        });
        true.into()
    }

    let mut context = Context {
        origin,
        bounds,
        process_id: unsafe { GetCurrentProcessId() },
        windows: Vec::new(),
    };
    if let Err(error) = unsafe {
        EnumWindows(
            Some(callback),
            LPARAM((&mut context as *mut Context) as isize),
        )
    } {
        log::warn!("EnumWindows failed: {error}");
    }
    context.windows
}

/// What a hover region is: a control inside a window, a window's client area or the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RegionKind {
    Control,
    Client,
    Window,
}

/// A rectangle the overlay offers on Alt + hover (frame pixels), as ShareX does: the controls
/// inside each window, its client area and the window itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub kind: RegionKind,
}

/// Upper bound on hover regions, so a window with thousands of controls cannot stall a snip.
const MAX_REGIONS: usize = 4000;
/// A client area this close to its window on every side is the window (self-drawn title bars).
const CLIENT_TOLERANCE: i32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Bounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Bounds {
    fn intersect(self, other: Bounds) -> Option<Bounds> {
        let result = Bounds {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (result.right > result.left && result.bottom > result.top).then_some(result)
    }

    fn contains(self, other: Bounds) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    fn area(self) -> i64 {
        i64::from(self.right - self.left) * i64::from(self.bottom - self.top)
    }

    fn same_as_window(self, window: Bounds) -> bool {
        self.left - window.left <= CLIENT_TOLERANCE
            && self.top - window.top <= CLIENT_TOLERANCE
            && window.right - self.right <= CLIENT_TOLERANCE
            && window.bottom - self.bottom <= CLIENT_TOLERANCE
    }
}

/// Visible descendants of `window`, each clipped to the window.
fn child_bounds(window: HWND, clip: Bounds) -> Vec<Bounds> {
    struct Children {
        clip: Bounds,
        found: Vec<Bounds>,
    }
    unsafe extern "system" fn callback(child: HWND, data: LPARAM) -> BOOL {
        let children = &mut *(data.0 as *mut Children);
        if children.found.len() >= MAX_REGIONS {
            return false.into();
        }
        if !IsWindowVisible(child).as_bool() {
            return true.into();
        }
        let mut rect = RECT::default();
        if GetWindowRect(child, &mut rect).is_ok() {
            let bounds = Bounds {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.bottom,
            };
            if let Some(clipped) = bounds.intersect(children.clip) {
                children.found.push(clipped);
            }
        }
        true.into()
    }
    let mut children = Children {
        clip,
        found: Vec::new(),
    };
    // SAFETY: the callback only runs during this call and gets a pointer to `children`, which
    // outlives it. A failure just means no controls are offered.
    let _ = unsafe {
        EnumChildWindows(
            window,
            Some(callback),
            LPARAM((&mut children as *mut Children) as isize),
        )
    };
    children.found
}

/// The window's client area in screen pixels (handles RTL windows and avoids i32 overflow).
fn client_bounds(window: HWND) -> Option<Bounds> {
    let mut rect = RECT::default();
    // SAFETY: plain queries on a window handle; a stale handle makes them fail.
    unsafe {
        GetClientRect(window, &mut rect).ok()?;
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        let mut bottom_right = POINT {
            x: rect.right,
            y: rect.bottom,
        };
        if !ClientToScreen(window, &mut top_left).as_bool()
            || !ClientToScreen(window, &mut bottom_right).as_bool()
        {
            return None;
        }
        let left = top_left.x.min(bottom_right.x);
        let right = top_left.x.max(bottom_right.x);
        let top = top_left.y.min(bottom_right.y);
        let bottom = top_left.y.max(bottom_right.y);
        (right > left && bottom > top).then_some(Bounds {
            left,
            top,
            right,
            bottom,
        })
    }
}

/// Hover regions for `windows` (topmost first, frame pixels), in the order ShareX tries them:
/// for each window from the top, its controls (smallest first), its client area, then the window.
/// A window or control wholly behind a higher-z-order window is dropped without enumerating its children.
pub fn window_regions(windows: &[WindowEntry], origin: (i32, i32)) -> Vec<Region> {
    let mut accepted: Vec<(Bounds, RegionKind)> = Vec::new();
    let mut occluders: Vec<Bounds> = Vec::with_capacity(windows.len());
    for entry in windows {
        let window = Bounds {
            left: origin.0.saturating_add(entry.x),
            top: origin.1.saturating_add(entry.y),
            right: origin
                .0
                .saturating_add(entry.x)
                .saturating_add(entry.width as i32),
            bottom: origin
                .1
                .saturating_add(entry.y)
                .saturating_add(entry.height as i32),
        };
        // Skip windows completely covered by a higher-z-order window.
        if occluders.iter().any(|above| above.contains(window)) {
            continue;
        }
        let hwnd = HWND(entry.id as usize as *mut c_void);
        let mut inner: Vec<(Bounds, RegionKind)> = child_bounds(hwnd, window)
            .into_iter()
            .map(|bounds| (bounds, RegionKind::Control))
            .collect();
        if let Some(client) = client_bounds(hwnd).and_then(|client| client.intersect(window)) {
            if !client.same_as_window(window) {
                inner.push((client, RegionKind::Client));
            }
        }
        // Smallest first, so the innermost control under the pointer wins.
        inner.sort_by_key(|(bounds, _)| bounds.area());
        let mut seen = std::collections::HashSet::with_capacity(inner.len());
        for (bounds, kind) in inner {
            if accepted.len() >= MAX_REGIONS {
                break;
            }
            if bounds == window
                || occluders.iter().any(|above| above.contains(bounds))
                || !seen.insert(bounds)
            {
                continue;
            }
            accepted.push((bounds, kind));
        }
        if accepted.len() < MAX_REGIONS {
            accepted.push((window, RegionKind::Window));
        }
        occluders.push(window);
    }
    accepted
        .into_iter()
        .map(|(bounds, kind)| Region {
            x: bounds.left - origin.0,
            y: bounds.top - origin.1,
            width: (bounds.right - bounds.left) as u32,
            height: (bounds.bottom - bounds.top) as u32,
            kind,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(left: i32, top: i32, right: i32, bottom: i32) -> Bounds {
        Bounds {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn client_area_within_the_border_tolerance_counts_as_the_window() {
        let window = bounds(0, 0, 800, 600);
        assert!(bounds(1, 1, 799, 599).same_as_window(window));
        // A real title bar (30 px) makes the client area a region of its own.
        assert!(!bounds(1, 30, 799, 599).same_as_window(window));
    }

    #[test]
    fn controls_are_clipped_to_their_window_and_empty_ones_dropped() {
        let window = bounds(100, 100, 300, 300);
        assert_eq!(
            bounds(50, 150, 200, 400).intersect(window),
            Some(bounds(100, 150, 200, 300))
        );
        assert_eq!(bounds(0, 0, 50, 50).intersect(window), None);
        assert!(window.contains(bounds(120, 120, 300, 300)));
        assert!(!window.contains(bounds(90, 120, 200, 200)));
    }
}
