//! Tells Windows which parts of an undecorated window are its frame, as the title bar the editor
//! draws (`ui::window_frame`) shows them.
//!
//! A subclass answers `WM_NCHITTEST`: the edges resize the window, the empty part of the bar moves
//! it (a double click maximises, a right click opens the system menu, all done by Windows) and the
//! Maximize button is the OS's own, so the Windows 11 snap layouts open over it. The bar's controls
//! stay client area, for egui. Each frame tells the subclass where the bar and its controls are.

use egui::{Pos2, Rect, Vec2};

/// The bar of a window as the last frame drew it, in physical pixels of the client area.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptionHits {
    /// The whole bar.
    pub caption: Rect,
    /// The controls on the bar, which take their own presses.
    pub controls: Vec<Rect>,
    /// The Maximize or Restore button.
    pub maximize: Option<Rect>,
}

/// What a point of a window is to Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Client,
    Caption,
    MaximizeButton,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// How far in from an edge a press resizes, in points.
pub const RESIZE_BORDER: f32 = 5.0;
/// How far along an edge from a corner a press resizes from the corner, in points.
pub const CORNER_REACH: f32 = 16.0;

/// What `point` is in a client area of `size`, both in physical pixels, with resize `border` and
/// corner `reach` in physical pixels too. A maximised window has no resize edges. `hits` is the bar
/// of the last frame. A point just above the client area (the line Windows keeps for the shadow)
/// is the top edge.
pub fn hit_test(point: Pos2, size: Vec2, maximized: bool, border: f32, reach: f32, hits: Option<&CaptionHits>) -> Hit {
    if !maximized {
        let reach = reach.max(border);
        let (left, right) = (point.x < border, point.x >= size.x - border);
        let (top, bottom) = (point.y < border, point.y >= size.y - border);
        let (near_left, near_right) = (point.x < reach, point.x >= size.x - reach);
        let (near_top, near_bottom) = (point.y < reach, point.y >= size.y - reach);
        let edge = if (top && near_left) || (left && near_top) {
            Some(Hit::TopLeft)
        } else if (top && near_right) || (right && near_top) {
            Some(Hit::TopRight)
        } else if (bottom && near_left) || (left && near_bottom) {
            Some(Hit::BottomLeft)
        } else if (bottom && near_right) || (right && near_bottom) {
            Some(Hit::BottomRight)
        } else if top {
            Some(Hit::Top)
        } else if bottom {
            Some(Hit::Bottom)
        } else if left {
            Some(Hit::Left)
        } else if right {
            Some(Hit::Right)
        } else {
            None
        };
        if let Some(edge) = edge {
            return edge;
        }
    }
    let Some(hits) = hits else { return Hit::Client };
    if hits.maximize.is_some_and(|rect| rect.contains(point)) {
        Hit::MaximizeButton
    } else if hits.controls.iter().any(|rect| rect.contains(point)) {
        Hit::Client
    } else if hits.caption.contains(point) {
        Hit::Caption
    } else {
        Hit::Client
    }
}

/// The outer position of a window held at `cursor` by the point `held` of it, in pixels from its
/// outer corner at a scale of 1, at `scale` physical pixels per pixel: the held point stays under
/// the pointer.
pub fn held_window_origin(cursor: [i32; 2], held: [f64; 2], scale: f64) -> [i32; 2] {
    [cursor[0] - (held[0] * scale).round() as i32, cursor[1] - (held[1] * scale).round() as i32]
}

/// How long a hold the app asked for waits for the move loop of the OS to start. The loop starts
/// from a posted message, within a few frames; a hold older than this belongs to a move that never
/// started, and must not take over a later move the user starts on the bar.
pub const HOLD_START_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

/// The held point of the moves of one window: a hold the app asked for is pending until the OS
/// enters its move loop, armed for that one move, and dropped when it ends. A move the app did not
/// start (the user dragging the bar) holds nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HeldMove {
    pending: Option<([f64; 2], std::time::Instant)>,
    armed: Option<[f64; 2]>,
}

impl HeldMove {
    /// The app asks the OS to move the window held at `held`, at `now`; `None` forgets any hold.
    pub fn hold(&mut self, held: Option<[f64; 2]>, now: std::time::Instant) {
        *self = Self { pending: held.map(|held| (held, now)), armed: None };
    }

    /// The OS entered its move or size loop at `now`: a recent pending hold arms for it.
    pub fn enter(&mut self, now: std::time::Instant) {
        let pending = self.pending.take();
        self.armed = pending.filter(|(_, at)| now.saturating_duration_since(*at) <= HOLD_START_WINDOW).map(|(held, _)| held);
    }

    /// The OS left its move or size loop.
    pub fn exit(&mut self) {
        *self = Self::default();
    }

    /// The held point of the move in progress, if the app started it.
    pub fn held(&self) -> Option<[f64; 2]> {
        self.armed
    }
}

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::{held_window_origin, hit_test, CaptionHits, Hit, CORNER_REACH, RESIZE_BORDER};
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{RedrawWindow, ScreenToClient, RDW_INTERNALPAINT};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetCursorPos, GetSystemMetrics, IsZoomed, PostMessageW, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTMAXBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, SC_MAXIMIZE, SC_RESTORE,
        SM_SWAPBUTTON, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_MOVING, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SYSCOMMAND,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    const SUBCLASS_ID: usize = 0x6770_6668;

    /// What a window's subclass knows of it.
    #[derive(Default)]
    struct Frame {
        /// The bar of the last frame; `None` while the window has no frame (fullscreen).
        hits: Option<CaptionHits>,
        /// Physical pixels per point.
        scale: f32,
        /// The pointer is over the Maximize button, which egui does not see.
        maximize_hovered: bool,
        /// The OS is moving the window (its move loop sent `WM_MOVING`).
        moving: bool,
        /// A move ended and the app has not seen it yet.
        move_ended: bool,
        /// The point the pointer holds the window by during the move the app asked the OS for, in
        /// pixels from the outer corner at a scale of 1.
        held: super::HeldMove,
    }

    thread_local! {
        static FRAMES: RefCell<HashMap<usize, Frame>> = RefCell::new(HashMap::new());
    }

    fn hwnd(window: &winit::window::Window) -> Option<HWND> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return None };
        Some(handle.hwnd.get() as HWND)
    }

    pub fn install(window: &winit::window::Window) {
        let Some(hwnd) = hwnd(window) else { return };
        // SAFETY: `hwnd` is the live window winit just created, on this thread.
        unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0) };
    }

    /// Tells the subclass of `window` where its bar is now, at `scale` physical pixels per point;
    /// `None` when the window has no frame.
    pub fn set_hits(window: &winit::window::Window, hits: Option<CaptionHits>, scale: f32) {
        let Some(hwnd) = hwnd(window) else { return };
        FRAMES.with_borrow_mut(|frames| {
            let frame = frames.entry(hwnd as usize).or_default();
            frame.hits = hits;
            frame.scale = scale;
        });
    }

    /// Whether the pointer is over the Maximize button of `window`.
    pub fn maximize_hovered(window: &winit::window::Window) -> bool {
        hwnd(window).is_some_and(|hwnd| FRAMES.with_borrow(|frames| frames.get(&(hwnd as usize)).is_some_and(|frame| frame.maximize_hovered)))
    }

    /// Whether the OS is moving `window` now, in its move loop.
    pub fn is_moving(window: &winit::window::Window) -> bool {
        hwnd(window).is_some_and(|hwnd| FRAMES.with_borrow(|frames| frames.get(&(hwnd as usize)).is_some_and(|frame| frame.moving)))
    }

    /// Whether a move of `window` by the OS ended since the last call: the button was released.
    pub fn take_move_end(window: &winit::window::Window) -> bool {
        hwnd(window).is_some_and(|hwnd| FRAMES.with_borrow_mut(|frames| frames.get_mut(&(hwnd as usize)).is_some_and(|frame| std::mem::take(&mut frame.move_ended))))
    }

    /// Makes the next move of `window` by the OS keep the point `held` (in pixels from its outer
    /// corner at a scale of 1) under the pointer, at every scale, until the move ends; `None`
    /// forgets it, for a move that did not start.
    ///
    /// The OS keeps the offset between the pointer and the window it finds when its move loop
    /// starts. The loop starts from a posted message, after the app placed the window, and a fast
    /// pointer has moved on by then; a monitor of another scale then scales the wrong offset.
    pub fn hold(window: &winit::window::Window, held: Option<[f64; 2]>) {
        let Some(hwnd) = hwnd(window) else { return };
        FRAMES.with_borrow_mut(|frames| frames.entry(hwnd as usize).or_default().held.hold(held, std::time::Instant::now()));
    }

    /// Where window `hwnd`, held during a move, goes at `dpi` with the pointer where it is now.
    pub(crate) fn held_origin(hwnd: HWND, dpi: u32) -> Option<[i32; 2]> {
        let held = FRAMES.with_borrow(|frames| frames.get(&(hwnd as usize)).and_then(|frame| frame.held.held()))?;
        let cursor = cursor_position()?;
        Some(held_window_origin(cursor, held, dpi as f64 / 96.0))
    }

    /// Where the pointer is on the screen, in physical pixels.
    pub fn cursor_position() -> Option<[i32; 2]> {
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: `point` is a valid place for the call to write to.
        let found = unsafe { GetCursorPos(&mut point) };
        (found != 0).then_some([point.x, point.y])
    }

    /// The top-level windows of the desktop in the order the OS stacks them, topmost first, as
    /// numbers to match against [`window_number`].
    pub fn z_order() -> Vec<isize> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetTopWindow, GetWindow, GW_HWNDNEXT};
        let mut order = Vec::new();
        // SAFETY: a null window asks for the top window of the desktop; each next one is a window
        // handle the OS just gave, and a null one ends the walk.
        let mut at = unsafe { GetTopWindow(std::ptr::null_mut()) };
        // Bounded, in case the list changes under the walk.
        while !at.is_null() && order.len() < 100_000 {
            order.push(at as isize);
            at = unsafe { GetWindow(at, GW_HWNDNEXT) };
        }
        order
    }

    /// The `HWND` of `window` as a number, 0 when it has none.
    pub fn window_number(window: &winit::window::Window) -> isize {
        hwnd(window).map_or(0, |hwnd| hwnd as isize)
    }

    /// Whether the primary mouse button is held down now, the buttons swapped or not.
    pub fn primary_button_down() -> bool {
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let key = if swapped { VK_RBUTTON } else { VK_LBUTTON };
        // The high bit says the button is down.
        let state = unsafe { GetAsyncKeyState(key as i32) };
        state < 0
    }

    fn set_maximize_hovered(hwnd: HWND, hovered: bool) {
        let changed = FRAMES.with_borrow_mut(|frames| frames.get_mut(&(hwnd as usize)).is_some_and(|frame| std::mem::replace(&mut frame.maximize_hovered, hovered) != hovered));
        if changed {
            // The button draws its hover in the next frame; winit makes the paint a redraw event.
            unsafe { RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INTERNALPAINT) };
        }
    }

    fn hit(hwnd: HWND, lparam: LPARAM) -> Option<u32> {
        let (hits, scale) = FRAMES.with_borrow(|frames| frames.get(&(hwnd as usize)).and_then(|frame| frame.hits.clone().map(|hits| (hits, frame.scale))))?;
        // The low and high words are signed screen coordinates.
        let mut point = POINT { x: (lparam & 0xffff) as i16 as i32, y: ((lparam >> 16) & 0xffff) as i16 as i32 };
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: both point to valid places for the calls to write to.
        if unsafe { ScreenToClient(hwnd, &mut point) } == 0 || unsafe { GetClientRect(hwnd, &mut client) } == 0 {
            return None;
        }
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let maximized = unsafe { IsZoomed(hwnd) } != 0;
        let size = egui::vec2((client.right - client.left) as f32, (client.bottom - client.top) as f32);
        let found = hit_test(egui::pos2(point.x as f32, point.y as f32), size, maximized, (RESIZE_BORDER * scale).round(), (CORNER_REACH * scale).round(), Some(&hits));
        Some(match found {
            Hit::Client => HTCLIENT,
            Hit::Caption => HTCAPTION,
            Hit::MaximizeButton => HTMAXBUTTON,
            Hit::Left => HTLEFT,
            Hit::Right => HTRIGHT,
            Hit::Top => HTTOP,
            Hit::Bottom => HTBOTTOM,
            Hit::TopLeft => HTTOPLEFT,
            Hit::TopRight => HTTOPRIGHT,
            Hit::BottomLeft => HTBOTTOMLEFT,
            Hit::BottomRight => HTBOTTOMRIGHT,
        })
    }

    unsafe extern "system" fn subclass_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
        match message {
            WM_NCHITTEST => match hit(hwnd, lparam) {
                Some(code) => code as LRESULT,
                None => unsafe { DefSubclassProc(hwnd, message, wparam, lparam) },
            },
            WM_NCMOUSEMOVE => {
                let over = wparam == HTMAXBUTTON as WPARAM;
                if over {
                    // Asks for the WM_NCMOUSELEAVE that ends the hover.
                    let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                    unsafe { TrackMouseEvent(&mut track) };
                }
                set_maximize_hovered(hwnd, over);
                unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
            }
            WM_NCMOUSELEAVE => {
                set_maximize_hovered(hwnd, false);
                unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
            }
            // Windows would draw a button of its own and track it: the press is kept here, and the
            // release maximises or restores as the editor's button does.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam == HTMAXBUTTON as WPARAM => 0,
            WM_NCLBUTTONUP if wparam == HTMAXBUTTON as WPARAM => {
                let command = if unsafe { IsZoomed(hwnd) } != 0 { SC_RESTORE } else { SC_MAXIMIZE };
                unsafe { PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0) };
                0
            }
            WM_ENTERSIZEMOVE => {
                FRAMES.with_borrow_mut(|frames| frames.entry(hwnd as usize).or_default().held.enter(std::time::Instant::now()));
                unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
            }
            // Only a move sends WM_MOVING, so a resize is not taken for a move.
            WM_MOVING => {
                FRAMES.with_borrow_mut(|frames| frames.entry(hwnd as usize).or_default().moving = true);
                if let Some([x, y]) = held_origin(hwnd, unsafe { GetDpiForWindow(hwnd) }) {
                    // SAFETY: for WM_MOVING, `lparam` points to the writable rectangle the OS proposes.
                    let rect = unsafe { &mut *(lparam as *mut RECT) };
                    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
                    *rect = RECT { left: x, top: y, right: x + width, bottom: y + height };
                }
                unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
            }
            WM_EXITSIZEMOVE => {
                FRAMES.with_borrow_mut(|frames| {
                    let frame = frames.entry(hwnd as usize).or_default();
                    frame.held.exit();
                    if std::mem::take(&mut frame.moving) {
                        frame.move_ended = true;
                    }
                });
                let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
                // Wakes the app, whose loop waited out the move, to look at where the move ended.
                unsafe { RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INTERNALPAINT) };
                result
            }
            WM_NCDESTROY => {
                FRAMES.with_borrow_mut(|frames| frames.remove(&(hwnd as usize)));
                unsafe { RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID) };
                unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
            }
            _ => unsafe { DefSubclassProc(hwnd, message, wparam, lparam) },
        }
    }
}

#[cfg(windows)]
pub(crate) use imp::held_origin;
#[cfg(windows)]
pub use imp::{cursor_position, hold, install, is_moving, maximize_hovered, primary_button_down, set_hits, take_move_end, window_number, z_order};

/// The OS stacking order is not known here: nothing is ordered.
#[cfg(not(windows))]
pub fn z_order() -> Vec<isize> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn window_number(_window: &winit::window::Window) -> isize {
    0
}

/// `candidates` (each with its window number) topmost first by `z_order`, topmost first; those
/// it does not hold keep their order after the rest.
pub fn order_by_z<T>(candidates: Vec<(T, isize)>, z_order: &[isize]) -> Vec<T> {
    let mut ranked: Vec<(usize, usize, T)> = candidates.into_iter().enumerate().map(|(index, (item, number))| (z_order.iter().position(|other| *other == number && number != 0).unwrap_or(usize::MAX), index, item)).collect();
    ranked.sort_by_key(|(rank, index, _)| (*rank, *index));
    ranked.into_iter().map(|(_, _, item)| item).collect()
}

#[cfg(not(windows))]
pub fn install(_window: &winit::window::Window) {}

#[cfg(not(windows))]
pub fn set_hits(_window: &winit::window::Window, _hits: Option<CaptionHits>, _scale: f32) {}

#[cfg(not(windows))]
pub fn maximize_hovered(_window: &winit::window::Window) -> bool {
    false
}

#[cfg(not(windows))]
pub fn hold(_window: &winit::window::Window, _held: Option<[f64; 2]>) {}

#[cfg(not(windows))]
pub fn is_moving(_window: &winit::window::Window) -> bool {
    false
}

#[cfg(not(windows))]
pub fn take_move_end(_window: &winit::window::Window) -> bool {
    false
}

#[cfg(not(windows))]
pub fn cursor_position() -> Option<[i32; 2]> {
    None
}

#[cfg(not(windows))]
pub fn primary_button_down() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_windows_are_taken_in_the_order_the_os_stacks_them() {
        // Listed as the app made them (main last), but window 2 was raised above window 1.
        let candidates = vec![(Some(2u64), 20), (Some(1), 10), (None, 5)];
        assert_eq!(order_by_z(candidates.clone(), &[99, 20, 10, 5]), vec![Some(2), Some(1), None]);
        assert_eq!(order_by_z(candidates.clone(), &[10, 99, 5, 20]), vec![Some(1), None, Some(2)], "the main window raised above window 2");
        // A window the OS does not list, or without a handle, keeps its place after the rest.
        assert_eq!(order_by_z(vec![(Some(3u64), 0), (Some(1), 10)], &[10]), vec![Some(1), Some(3)]);
    }

    #[cfg(windows)]
    #[test]
    fn the_desktop_has_a_stacking_order() {
        assert!(!z_order().is_empty());
    }

    const SIZE: Vec2 = Vec2::new(800.0, 600.0);

    fn bar() -> CaptionHits {
        CaptionHits {
            caption: Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 40.0)),
            controls: vec![Rect::from_min_size(Pos2::new(10.0, 0.0), Vec2::new(60.0, 40.0)), Rect::from_min_size(Pos2::new(756.0, 0.0), Vec2::new(44.0, 40.0))],
            maximize: Some(Rect::from_min_size(Pos2::new(712.0, 0.0), Vec2::new(44.0, 40.0))),
        }
    }

    fn at(x: f32, y: f32, maximized: bool) -> Hit {
        hit_test(Pos2::new(x, y), SIZE, maximized, 5.0, 16.0, Some(&bar()))
    }

    #[test]
    fn the_edges_resize_from_the_edge_or_corner_under_the_pointer() {
        assert_eq!(at(400.0, 1.0, false), Hit::Top, "over the bar too");
        assert_eq!(at(400.0, -1.0, false), Hit::Top, "the shadow line above the client area");
        assert_eq!(at(400.0, 598.0, false), Hit::Bottom);
        assert_eq!(at(1.0, 300.0, false), Hit::Left);
        assert_eq!(at(799.0, 300.0, false), Hit::Right);
        assert_eq!(at(1.0, 1.0, false), Hit::TopLeft);
        assert_eq!(at(12.0, 1.0, false), Hit::TopLeft, "a corner reaches a little along the edge");
        assert_eq!(at(1.0, 12.0, false), Hit::TopLeft);
        assert_eq!(at(795.0, 2.0, false), Hit::TopRight);
        assert_eq!(at(2.0, 595.0, false), Hit::BottomLeft);
        assert_eq!(at(799.0, 599.0, false), Hit::BottomRight);
        assert_eq!(at(400.0, 300.0, false), Hit::Client);
    }

    #[test]
    fn a_maximised_window_has_no_resize_edges() {
        assert_eq!(at(400.0, 1.0, true), Hit::Caption);
        assert_eq!(at(799.0, 300.0, true), Hit::Client);
        assert_eq!(at(1.0, 599.0, true), Hit::Client);
    }

    #[test]
    fn the_empty_bar_moves_the_window_and_its_controls_stay_client() {
        assert_eq!(at(400.0, 20.0, false), Hit::Caption);
        assert_eq!(at(30.0, 20.0, false), Hit::Client, "a menu");
        assert_eq!(at(780.0, 20.0, false), Hit::Client, "the close button");
        assert_eq!(at(730.0, 20.0, false), Hit::MaximizeButton, "for the snap layouts");
        assert_eq!(at(400.0, 100.0, false), Hit::Client, "below the bar");
    }

    #[test]
    fn a_held_window_keeps_the_held_point_under_the_pointer_at_every_scale() {
        assert_eq!(held_window_origin([1000, 500], [92.0, 42.7], 1.0), [908, 457]);
        assert_eq!(held_window_origin([1000, 500], [92.0, 42.7], 1.5), [1000 - 138, 500 - 64]);
        assert_eq!(held_window_origin([-300, 20], [10.0, 5.0], 2.0), [-320, 10], "a monitor left of or above the primary one");
    }

    #[test]
    fn a_hold_arms_only_the_move_the_app_started() {
        let now = std::time::Instant::now();
        let mut held = HeldMove::default();
        held.hold(Some([10.0, 5.0]), now);
        assert_eq!(held.held(), None, "not before the move loop starts");
        held.enter(now + std::time::Duration::from_millis(30));
        assert_eq!(held.held(), Some([10.0, 5.0]));
        held.exit();
        assert_eq!(held.held(), None);
        held.enter(now + std::time::Duration::from_secs(5));
        assert_eq!(held.held(), None, "a later move on the bar holds nothing");
    }

    #[test]
    fn a_hold_whose_move_never_started_does_not_take_a_later_move() {
        let now = std::time::Instant::now();
        let mut held = HeldMove::default();
        held.hold(Some([10.0, 5.0]), now);
        held.enter(now + HOLD_START_WINDOW * 2);
        assert_eq!(held.held(), None, "too old");
        held.hold(Some([10.0, 5.0]), now);
        held.hold(None, now);
        held.enter(now);
        assert_eq!(held.held(), None, "forgotten");
    }

    #[test]
    fn a_window_without_a_bar_is_all_client_inside_its_edges() {
        assert_eq!(hit_test(Pos2::new(400.0, 20.0), SIZE, false, 5.0, 16.0, None), Hit::Client);
        assert_eq!(hit_test(Pos2::new(400.0, 1.0), SIZE, false, 5.0, 16.0, None), Hit::Top);
    }
}
