//! Whether anybody can see a window. It may be minimised, on another desktop or behind other windows. Only macOS
//! tells: on Wayland GTK takes note of it with the next frame, and a hidden window gets none.

/// Calls `f` with whether `window` is hidden, each time that may have changed.
#[cfg(target_os = "macos")]
pub(crate) use mac::watch;

#[cfg(not(target_os = "macos"))]
pub(crate) fn watch(_window: &impl gtk::prelude::IsA<gtk::Window>, _f: impl Fn(bool) + 'static) {}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::ptr::{NonNull, null_mut};
    use std::rc::Rc;

    use block2::RcBlock;
    use gtk::gdk;
    use gtk::prelude::*;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    unsafe extern "C" {
        /// The surface's `NSWindow`, which the surface owns. Part of GTK's macOS API (since 4.8).
        fn gdk_macos_surface_get_native_window(surface: *mut gdk::ffi::GdkSurface) -> *mut AnyObject;
    }

    /// The notification AppKit posts when `occlusionState` changes.
    const CHANGED: &str = "NSWindowDidChangeOcclusionStateNotification";
    /// `NSWindowOcclusionStateVisible`
    const VISIBLE: usize = 1 << 1;

    /// The `NSWindow` of a realized window, valid while it stays realized.
    fn ns_window(window: &gtk::Window) -> Option<NonNull<AnyObject>> {
        let surface = window.surface()?;
        // SAFETY: on macOS every GDK surface is a `GdkMacosSurface`.
        NonNull::new(unsafe { gdk_macos_surface_get_native_window(surface.as_ptr()) })
    }

    /// A window that isn't there counts as visible.
    fn is_hidden(window: &gtk::Window) -> bool {
        let Some(ns) = ns_window(window) else { return false };
        // SAFETY: `ns` is a live NSWindow, and `occlusionState` returns an NSUInteger.
        let state: usize = unsafe { msg_send![ns.as_ptr(), occlusionState] };
        state & VISIBLE == 0
    }

    fn center() -> Retained<AnyObject> {
        // SAFETY: a class method without arguments that returns a shared object.
        unsafe { msg_send![class!(NSNotificationCenter), defaultCenter] }
    }

    /// Removed from the notification centre when dropped.
    struct Observer(Retained<AnyObject>);

    impl Observer {
        /// Calls `f` on this thread, the main one, whenever `ns` becomes visible or stops being visible.
        fn new(ns: NonNull<AnyObject>, f: Rc<impl Fn() + 'static>) -> Observer {
            let block = RcBlock::new(move |_notification: NonNull<AnyObject>| f());
            // SAFETY: the argument types are those of the selector. AppKit posts the notification on the main
            // thread and, without a queue, runs the block there; so the block, which isn't `Send`, stays on it.
            // The centre copies the block, and holds `ns` only as an address to compare with.
            let token = unsafe {
                msg_send![
                    &*center(),
                    addObserverForName: &*NSString::from_str(CHANGED),
                    object: ns.as_ptr(),
                    queue: null_mut::<AnyObject>(),
                    usingBlock: &*block,
                ]
            };
            Observer(token)
        }
    }

    impl Drop for Observer {
        fn drop(&mut self) {
            // SAFETY: the token is the observer the centre returned.
            let _: () = unsafe { msg_send![&*center(), removeObserver: &*self.0] };
        }
    }

    pub(crate) fn watch(window: &impl IsA<gtk::Window>, f: impl Fn(bool) + 'static) {
        let window = window.upcast_ref::<gtk::Window>();
        let weak = window.downgrade();
        let report = Rc::new(move || {
            if let Some(w) = weak.upgrade() {
                f(is_hidden(&w));
            }
        });
        // Its NSWindow is there as long as it is realized.
        let observer = Rc::new(RefCell::new(None::<Observer>));
        let o = observer.clone();
        window.connect_unrealize(move |_| drop(o.take()));
        let start = move |w: &gtk::Window| {
            *observer.borrow_mut() = ns_window(w).map(|ns| Observer::new(ns, report.clone()));
        };
        if window.is_realized() {
            start(window);
        }
        window.connect_realize(start);
    }

    /// Posts what AppKit posts when `window`'s `occlusionState` changes.
    pub(super) fn post_change(window: &gtk::Window) {
        let ns = ns_window(window).expect("a realized window");
        // SAFETY: the argument types are those of the selector, and `ns` is a live NSWindow.
        let _: () =
            unsafe { msg_send![&*center(), postNotificationName: &*NSString::from_str(CHANGED), object: ns.as_ptr()] };
    }
}

/// Checks run by `tests/gtk_widgets.rs` on the main thread.
#[doc(hidden)]
pub mod widget_checks {
    /// A window that is there but not on the screen is hidden, and it is watched only as long as it is there.
    #[cfg(target_os = "macos")]
    pub fn a_window_nobody_can_see_is_hidden() {
        use super::*;
        use gtk::prelude::*;
        use std::cell::RefCell;
        use std::rc::Rc;

        let reports = Rc::new(RefCell::new(Vec::new()));
        let window = gtk::Window::new();
        let r = reports.clone();
        watch(&window, move |hidden| r.borrow_mut().push(hidden));
        // Realized, so that it has an NSWindow, but never shown.
        WidgetExt::realize(&window);
        assert!(reports.borrow().is_empty(), "nothing has changed yet");
        mac::post_change(&window);
        assert_eq!(*reports.borrow(), [true]);
        WidgetExt::unrealize(&window);
        WidgetExt::realize(&window);
        mac::post_change(&window);
        assert_eq!(*reports.borrow(), [true, true], "told once, by the window it has now");
        window.destroy();
    }

    #[cfg(not(target_os = "macos"))]
    pub fn a_window_nobody_can_see_is_hidden() {}
}
