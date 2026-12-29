//! Window behaviour on macOS that egui has no settings for.

use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSScreen, NSScreenSaverWindowLevel, NSWindow,
    NSWindowCollectionBehavior, NSWindowSharingType,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use pixelpouch_capture::Rect;

/// Stops macOS from putting the capture overlay into the main window as a tab,
/// which it can do when the main window is in full screen, or always if the
/// user prefers tabs.
pub fn keep_windows_apart() {
    if let Some(main_thread) = MainThreadMarker::new() {
        NSWindow::setAllowsAutomaticWindowTabbing(false, main_thread);
    }
}

/// How many [`OverFullScreenApps`] there are.
static OVER_FULL_SCREEN: AtomicUsize = AtomicUsize::new(0);

/// Lets windows of this app show over another app in full screen, until the
/// last one is dropped. macOS refuses that to apps with a Dock icon, so the icon is gone
/// for as long.
#[derive(Debug)]
pub struct OverFullScreenApps(());

impl OverFullScreenApps {
    pub fn new() -> Self {
        if OVER_FULL_SCREEN.fetch_add(1, Ordering::Relaxed) == 0 {
            set_activation_policy(NSApplicationActivationPolicy::Accessory);
        }
        Self(())
    }
}

impl Drop for OverFullScreenApps {
    fn drop(&mut self) {
        if OVER_FULL_SCREEN.fetch_sub(1, Ordering::Relaxed) == 1 {
            set_activation_policy(NSApplicationActivationPolicy::Regular);
        }
    }
}

fn set_activation_policy(policy: NSApplicationActivationPolicy) {
    if let Some(main_thread) = MainThreadMarker::new() {
        NSApplication::sharedApplication(main_thread).setActivationPolicy(policy);
    }
}

/// Puts the window with this title over everything on a monitor with these
/// bounds, also the menu bar, the Dock and, with [`OverFullScreenApps`], apps
/// in full screen. Returns whether there is such a window yet.
///
/// macOS keeps new windows clear of the menu bar and the Dock, so the window
/// can't simply be created there.
pub fn cover_monitor(title: &str, bounds: Rect) -> bool {
    let Some(main_thread) = MainThreadMarker::new() else {
        return false;
    };
    // The first screen has the origin, which is at its bottom left here.
    let (Some(window), Some(first)) = (
        find_window(title),
        NSScreen::screens(main_thread).firstObject(),
    ) else {
        return false;
    };
    let bottom = first.frame().size.height - f64::from(bounds.y) - f64::from(bounds.height);
    let frame = NSRect::new(
        NSPoint::new(f64::from(bounds.x), bottom),
        NSSize::new(f64::from(bounds.width), f64::from(bounds.height)),
    );
    window.setLevel(NSScreenSaverWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    window.setFrame_display(frame, true);
    window.orderFrontRegardless();
    true
}

/// Has the window with this title stay on screen whichever Space is shown,
/// also that of an app in full screen with [`OverFullScreenApps`], and leaves
/// it out of screenshots, which newer versions of macOS ignore. Returns
/// whether there is such a window yet.
pub fn show_everywhere(title: &str) -> bool {
    let Some(window) = find_window(title) else {
        return false;
    };
    window.setSharingType(NSWindowSharingType::None);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    window.isVisible()
}

/// Shows the hidden window with this title behind all others, without giving
/// it the focus.
pub fn show_at_back(title: &str) {
    if let Some(window) = find_window(title) {
        window.orderBack(None);
    }
}

/// Whether the window with this title is in the Dock.
pub fn is_minimized(title: &str) -> bool {
    find_window(title).is_some_and(|w| w.isMiniaturized())
}

/// Whether the window with this title is as large as the screen lets it be.
pub fn is_zoomed(title: &str) -> bool {
    find_window(title).is_some_and(|w| w.isZoomed())
}

fn find_window(title: &str) -> Option<Retained<NSWindow>> {
    let windows = NSApplication::sharedApplication(MainThreadMarker::new()?).windows();
    windows.iter().find(|w| w.title().to_string() == title)
}
