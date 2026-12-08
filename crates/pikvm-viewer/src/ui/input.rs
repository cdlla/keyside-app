//! Forwards local keyboard, mouse, touch and scroll input to the remote PiKVM.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;
use gtk::glib;
use kvmd_client::hid::event::{InputEvent, MouseButton};
use kvmd_client::hid::keyboard::{KeyMapper, KeyPlatform};
use kvmd_client::hid::pointer::{ScrollAccumulator, fit_rect, to_absolute};
use kvmd_client::hid::tracker::PressedTracker;

use crate::ui::viewer::Viewer;
use crate::ui::window::ViewerWindow;

/// macOS hardware keycode (kVK_CapsLock).
const MAC_CAPS_LOCK: u32 = 0x39;

/// Pointer events are sent unless the PiKVM reports a relative-only mouse.
pub fn pointer_enabled(viewer: &Viewer) -> bool {
    viewer.hid().is_none_or(|h| h.mouse_absolute)
}

/// Maps a widget-local point on the picture to an absolute move, using the current geometry.
fn move_event(picture: &gtk::Picture, x: f64, y: f64) -> Option<InputEvent> {
    let paintable = picture.paintable()?;
    let rect = fit_rect(
        f64::from(picture.width()),
        f64::from(picture.height()),
        u32::try_from(paintable.intrinsic_width()).ok()?,
        u32::try_from(paintable.intrinsic_height()).ok()?,
    )?;
    let (x, y) = to_absolute(x, y, rect);
    Some(InputEvent::MoveAbs { x, y })
}

pub fn attach(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>) {
    let tracker = viewer.tracker.clone();
    attach_keyboard(viewer, win, &tracker);
    attach_focus(viewer, win, &tracker);
    attach_mouse(viewer, win, &tracker);
    attach_touch(viewer, win, &tracker);
    attach_scroll(viewer, win);
}

fn attach_keyboard(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>, tracker: &Rc<RefCell<PressedTracker>>) {
    let Some(platform) = KeyPlatform::current() else {
        tracing::warn!("keyboard forwarding is not supported on this platform; keys are not sent");
        return;
    };
    let key = gtk::EventControllerKey::new();
    key.set_propagation_phase(gtk::PropagationPhase::Capture);
    let handle = {
        let (viewer, window, tracker) = (viewer.clone(), win.window().clone(), tracker.clone());
        move |keycode: u32, pressed: bool| -> glib::Propagation {
            // Releases are always forwarded so a key held when a dialog opens cannot stick. A macOS Caps Lock
            // event (press or release) is a separate physical tap, so it counts as a press here.
            let dialog = window.visible_dialog().is_some();
            let caps_tap = platform == KeyPlatform::Mac && keycode == MAC_CAPS_LOCK;
            if dialog && (pressed || caps_tap) {
                return glib::Propagation::Proceed;
            }
            let mapper = KeyMapper { platform, swap_cmd_ctrl: viewer.profile.borrow().swap_cmd_ctrl };
            let Some(events) = mapper.handle(&mut tracker.borrow_mut(), keycode, pressed) else {
                return glib::Propagation::Proceed;
            };
            for ev in events {
                viewer.send(ev);
            }
            if dialog { glib::Propagation::Proceed } else { glib::Propagation::Stop }
        }
    };
    let on_press = handle.clone();
    key.connect_key_pressed(move |_, _, keycode, _| on_press(keycode, true));
    key.connect_key_released(move |_, _, keycode, _| {
        handle(keycode, false);
    });
    win.window().add_controller(key);
}

fn attach_focus(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>, tracker: &Rc<RefCell<PressedTracker>>) {
    let (viewer, tracker) = (viewer.clone(), tracker.clone());
    win.window().connect_is_active_notify(move |w| {
        if !w.is_active() {
            for ev in tracker.borrow_mut().release_all() {
                viewer.send(ev);
            }
        }
    });
}

fn attach_mouse(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>, tracker: &Rc<RefCell<PressedTracker>>) {
    let picture = win.picture();

    let motion = gtk::EventControllerMotion::new();
    {
        let (viewer, picture) = (viewer.clone(), picture.clone());
        motion.connect_motion(move |_, x, y| {
            if pointer_enabled(&viewer)
                && let Some(ev) = move_event(&picture, x, y)
            {
                viewer.send(ev);
            }
        });
    }
    picture.add_controller(motion);

    let click = gtk::GestureClick::new();
    click.set_button(0);
    let is_touch =
        |g: &gtk::GestureClick| g.current_event_device().is_some_and(|d| d.source() == gdk::InputSource::Touchscreen);
    // Buttons pressed by this gesture, so cancel/stopped never touch a touch drag's Left.
    let held: Rc<RefCell<Vec<MouseButton>>> = Rc::default();
    {
        let (viewer, picture, tracker, held) = (viewer.clone(), picture.clone(), tracker.clone(), held.clone());
        click.connect_pressed(move |g, _, x, y| {
            if is_touch(g) || !pointer_enabled(&viewer) {
                return;
            }
            let Some(button) = MouseButton::from_gdk_button(g.current_button()) else { return };
            if let Some(ev) = move_event(&picture, x, y) {
                viewer.send(ev);
            }
            if let Some(ev) = tracker.borrow_mut().button(button, true) {
                viewer.send(ev);
                held.borrow_mut().push(button);
            }
        });
    }
    {
        let (viewer, tracker, held) = (viewer.clone(), tracker.clone(), held.clone());
        click.connect_released(move |g, _, _, _| {
            let Some(button) = MouseButton::from_gdk_button(g.current_button()) else { return };
            let mut held = held.borrow_mut();
            let Some(i) = held.iter().position(|b| *b == button) else { return };
            held.remove(i);
            if let Some(ev) = tracker.borrow_mut().button(button, false) {
                viewer.send(ev);
            }
        });
    }
    // A cancelled or unpaired press never gets `released`. `stopped` is deliberately not used: it fires when the
    // multi-click window ends, while the button may still be held (drags, selections, window moves).
    let release_held = {
        let (viewer, tracker) = (viewer.clone(), tracker.clone());
        move || {
            for button in held.borrow_mut().drain(..).rev() {
                if let Some(ev) = tracker.borrow_mut().button(button, false) {
                    viewer.send(ev);
                }
            }
        }
    };
    let on_cancel = release_held.clone();
    click.connect_cancel(move |_, _| on_cancel());
    click.connect_unpaired_release(move |_, _, _, _, _| release_held());
    picture.add_controller(click);
}

fn attach_touch(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>, tracker: &Rc<RefCell<PressedTracker>>) {
    let picture = win.picture();
    let drag = gtk::GestureDrag::new();
    drag.set_touch_only(true);

    {
        let (viewer, picture, tracker) = (viewer.clone(), picture.clone(), tracker.clone());
        drag.connect_drag_begin(move |_, x, y| {
            if !pointer_enabled(&viewer) {
                return;
            }
            if let Some(ev) = move_event(&picture, x, y) {
                viewer.send(ev);
            }
            if let Some(ev) = tracker.borrow_mut().button(MouseButton::Left, true) {
                viewer.send(ev);
            }
        });
    }
    {
        let (viewer, picture) = (viewer.clone(), picture.clone());
        drag.connect_drag_update(move |g, dx, dy| {
            if !pointer_enabled(&viewer) {
                return;
            }
            if let Some((sx, sy)) = g.start_point()
                && let Some(ev) = move_event(&picture, sx + dx, sy + dy)
            {
                viewer.send(ev);
            }
        });
    }
    {
        let (viewer, picture, tracker) = (viewer.clone(), picture.clone(), tracker.clone());
        drag.connect_drag_end(move |g, dx, dy| {
            if pointer_enabled(&viewer)
                && let Some((sx, sy)) = g.start_point()
                && let Some(ev) = move_event(&picture, sx + dx, sy + dy)
            {
                viewer.send(ev);
            }
            if let Some(ev) = tracker.borrow_mut().button(MouseButton::Left, false) {
                viewer.send(ev);
            }
        });
    }
    {
        let (viewer, tracker) = (viewer.clone(), tracker.clone());
        drag.connect_cancel(move |_, _| {
            if let Some(ev) = tracker.borrow_mut().button(MouseButton::Left, false) {
                viewer.send(ev);
            }
        });
    }
    picture.add_controller(drag);
}

fn attach_scroll(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>) {
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    let acc = RefCell::new(ScrollAccumulator::new(5));
    let viewer = viewer.clone();
    scroll.connect_scroll(move |_, dx, dy| {
        if !pointer_enabled(&viewer) {
            return glib::Propagation::Proceed;
        }
        // A non-finite delta would poison the accumulator axis.
        if dx.is_finite()
            && dy.is_finite()
            && let Some((dx, dy)) = acc.borrow_mut().push(dx, dy)
        {
            viewer.send(InputEvent::Wheel { dx, dy });
        }
        glib::Propagation::Stop
    });
    win.picture().add_controller(scroll);
}
