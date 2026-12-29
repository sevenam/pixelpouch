//! Keeps new windows out of sight on Windows until they are painted.
//!
//! A new window is blank until its first frame, which is easy to see on one
//! that fills the screen. Creating it hidden doesn't help, as Windows discards
//! what a hidden window paints. A cloaked window is a normal one that paints
//! and can have the focus; Windows only leaves it out of the picture.
//!
//! Also hides and shows a window without changing its place among the others.
//!
//! Empty on other systems.
#![cfg(windows)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::marker::PhantomData;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CWPSTRUCT, CallNextHookEx, FindWindowW, GetWindowTextW, HC_ACTION, HHOOK, SET_WINDOW_POS_FLAGS,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetWindowDisplayAffinity, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx,
    WDA_EXCLUDEFROMCAPTURE, WH_CALLWNDPROC, WM_SHOWWINDOW,
};
use windows::core::{BOOL, HSTRING};

thread_local! {
    static WINDOWS: RefCell<Vec<Window>> = const { RefCell::new(Vec::new()) };
}

/// A window to cloak, once it exists.
struct Window {
    title: String,
    handle: Option<HWND>,
}

/// Cloaks windows of this thread, from before they are first shown until they
/// are [revealed](Self::reveal) or this is dropped.
#[derive(Debug)]
pub struct Cloak {
    hook: HHOOK,
    /// Hooks and [`WINDOWS`] belong to the thread.
    _not_send: PhantomData<*const ()>,
}

impl Cloak {
    /// Cloaks the windows with these titles, which must not exist yet. Only
    /// one `Cloak` can be in use at a time.
    pub fn new(titles: impl IntoIterator<Item = String>) -> windows::core::Result<Self> {
        // SAFETY: `before_message` has the signature of such a hook, and is
        // only called on this thread.
        let hook = unsafe {
            SetWindowsHookExW(
                WH_CALLWNDPROC,
                Some(before_message),
                None,
                GetCurrentThreadId(),
            )
        }?;
        WINDOWS.set(
            titles
                .into_iter()
                .map(|title| Window {
                    title,
                    handle: None,
                })
                .collect(),
        );
        Ok(Self {
            hook,
            _not_send: PhantomData,
        })
    }
}

/// Lets the window with this title be seen, if it was cloaked. Call it on the
/// thread the window belongs to.
pub fn reveal(title: &str) {
    let window = WINDOWS.with_borrow_mut(|windows| {
        let index = windows.iter().position(|w| w.title == title)?;
        windows.swap_remove(index).handle
    });
    if let Some(window) = window {
        set_cloaked(window, false);
    }
}

impl Drop for Cloak {
    fn drop(&mut self) {
        // SAFETY: the hook is ours, and is removed only here.
        let _ = unsafe { UnhookWindowsHookEx(self.hook) };
        for window in WINDOWS.take() {
            if let Some(handle) = window.handle {
                set_cloaked(handle, false);
            }
        }
    }
}

/// Keeps the window with this title, which belongs to this process, out of
/// every screenshot and recording, though the user sees it. Returns whether
/// that worked: it takes Windows 10 version 2004.
#[must_use]
pub fn keep_out_of_captures(title: &str) -> bool {
    // SAFETY: only takes a string and a handle, which may even be stale.
    unsafe {
        FindWindowW(None, &HSTRING::from(title))
            .and_then(|window| SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE))
            .is_ok()
    }
}

/// Hides a window, given its handle.
pub fn hide(window: isize) {
    set_shown(window, SWP_HIDEWINDOW);
}

/// Shows a hidden window where it was, behind the windows that were in front
/// of it, without giving it the focus.
pub fn show_in_place(window: isize) {
    set_shown(window, SWP_SHOWWINDOW);
}

/// Not with `ShowWindow`, which puts the window on top even when it doesn't
/// activate it.
fn set_shown(window: isize, show_or_hide: SET_WINDOW_POS_FLAGS) {
    let flags = show_or_hide | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE;
    // SAFETY: only takes a handle, which may even be stale.
    let _ = unsafe { SetWindowPos(HWND(window as *mut c_void), None, 0, 0, 0, 0, flags) };
}

/// Runs before each message that is sent to a window of the thread. The one
/// that a window is about to be shown is the last chance to cloak it in time.
unsafe extern "system" fn before_message(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() {
        // SAFETY: Windows passes this structure to the hook.
        let message = unsafe { &*(lparam.0 as *const CWPSTRUCT) };
        if message.message == WM_SHOWWINDOW && message.wParam.0 != 0 {
            cloak_if_listed(message.hwnd);
        }
    }
    // SAFETY: passes on what this was called with.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn cloak_if_listed(window: HWND) {
    // Asking for the title sends a message, which comes by here as well, so
    // the list must not be borrowed yet.
    let title = title(window);
    let listed = WINDOWS.with_borrow_mut(|windows| {
        let listed = windows
            .iter_mut()
            .find(|w| w.handle.is_none() && w.title == title);
        listed.map(|w| w.handle = Some(window)).is_some()
    });
    if listed {
        set_cloaked(window, true);
    }
}

fn title(window: HWND) -> String {
    let mut buffer = [0; 128];
    // SAFETY: only takes a handle, which may even be stale, and a buffer.
    let length = unsafe { GetWindowTextW(window, &mut buffer) };
    String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)])
}

/// If this fails, the window is just seen too early.
#[allow(clippy::cast_possible_truncation)] // the size of a `BOOL`
fn set_cloaked(window: HWND, cloaked: bool) {
    let value = BOOL::from(cloaked);
    // SAFETY: the attribute is a `BOOL`, and a stale handle gives an error.
    let _ = unsafe {
        DwmSetWindowAttribute(
            window,
            DWMWA_CLOAK,
            (&raw const value).cast::<c_void>(),
            size_of::<BOOL>() as u32,
        )
    };
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GW_HWNDNEXT, GetWindow, GetWindowDisplayAffinity,
        IsWindowVisible, SW_SHOWNOACTIVATE, ShowWindow, WINDOW_EX_STYLE, WS_POPUP,
    };
    use windows::core::w;

    use super::*;

    fn show(title: &str) -> HWND {
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                &HSTRING::from(title),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
            .expect("window");
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            window
        }
    }

    fn is_cloaked(window: HWND) -> bool {
        let mut value = 0_u32;
        unsafe {
            DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut value).cast(), 4)
                .expect("attribute");
        }
        value != 0
    }

    #[test]
    fn listed_windows_are_cloaked_until_revealed() {
        let cloak = Cloak::new(["one".to_owned(), "two".to_owned()]).expect("hook");
        let (one, two, other) = (show("one"), show("two"), show("other"));
        assert!(is_cloaked(one) && is_cloaked(two) && !is_cloaked(other));
        reveal("one");
        assert!(!is_cloaked(one) && is_cloaked(two));
        drop(cloak);
        assert!(!is_cloaked(two));
        let later = show("two");
        assert!(!is_cloaked(later));
        for window in [one, two, other, later] {
            unsafe { DestroyWindow(window) }.expect("destroy");
        }
    }

    #[test]
    fn a_window_can_be_kept_out_of_captures() {
        assert!(!keep_out_of_captures("there is no such window"));
        let window = show("secret");
        assert!(keep_out_of_captures("secret"));
        let mut affinity = 0;
        unsafe {
            GetWindowDisplayAffinity(window, &raw mut affinity).expect("affinity");
            DestroyWindow(window).expect("destroy");
        }
        assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0);
    }

    #[test]
    fn a_window_comes_back_behind_the_one_in_front_of_it() {
        let (behind, front) = (show("behind"), show("front"));
        let handle = behind.0 as isize;
        let is_below = || unsafe {
            let mut next = GetWindow(front, GW_HWNDNEXT);
            while let Ok(window) = next {
                if window == behind {
                    return true;
                }
                next = GetWindow(window, GW_HWNDNEXT);
            }
            false
        };
        assert!(is_below());
        hide(handle);
        assert!(!unsafe { IsWindowVisible(behind) }.as_bool());
        show_in_place(handle);
        assert!(unsafe { IsWindowVisible(behind) }.as_bool());
        assert!(is_below());
        for window in [behind, front] {
            unsafe { DestroyWindow(window) }.expect("destroy");
        }
    }
}
