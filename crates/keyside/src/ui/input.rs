//! Forwards local keyboard, mouse, touch and scroll input to the remote PiKVM.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use kvmd_client::hid::event::{InputEvent, MouseButton};
use kvmd_client::hid::keyboard::{KeyMapper, KeyPlatform};
use kvmd_client::hid::pointer::{Rect, ScrollAccumulator, fit_rect, from_absolute, to_absolute};
use kvmd_client::hid::tracker::PressedTracker;

use crate::ui::onscreen;
use crate::ui::touch::{FingerId, Point, Touch, TouchAction};
use crate::ui::viewer::{BarUse, Viewer};
use crate::ui::window::ViewerWindow;
use crate::ui::zoom::ZoomView;

/// Pointer events are sent unless the PiKVM reports a relative-only mouse.
pub fn pointer_enabled(viewer: &Viewer) -> bool {
    viewer.hid().is_none_or(|h| h.mouse_absolute)
}

/// Whether pointer motion, clicks, touch and scroll go to the remote machine: not while the bar is in use.
pub(crate) fn forward_pointer(bar: BarUse) -> bool {
    !bar.in_use()
}

/// Whether the mouse moving or scrolling over the picture goes to the remote machine: only while the window is the
/// active one. GTK on macOS reports the mouse to a window that is on another desktop or under another app's window,
/// so without this the remote pointer would follow the mouse while the user works elsewhere. Presses and touches
/// don't need it, since they only reach a window that is really under them, and it would eat the first one on a
/// window that isn't active yet.
pub(crate) fn forward_hover(bar: BarUse, active: bool) -> bool {
    active && forward_pointer(bar)
}

/// Pointer motion and scrolling are forwarded: the PiKVM takes them, the bar is not in use, the window is active.
fn hover_forwarded(viewer: &Viewer) -> bool {
    pointer_enabled(viewer) && forward_hover(viewer.bar_use(), viewer.window().window().is_active())
}

/// Presses and touches are forwarded: the PiKVM takes them and the bar is not in use.
fn pointer_forwarded(viewer: &Viewer) -> bool {
    pointer_enabled(viewer) && forward_pointer(viewer.bar_use())
}

/// Whether a local key or button event stops the playing macro: any press while one plays. That press is consumed,
/// never forwarded; releases are routed as usual (the consumed press left nothing held to release).
pub(crate) fn stops_macro(playing: bool, pressed: bool) -> bool {
    playing && pressed
}

/// What one key event does with respect to macro playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopKey {
    /// Route it as usual (`route_key`).
    Route,
    /// It stops the playing macro and is consumed.
    StopMacro,
    /// An auto-repeat or the release of the key that stopped a macro: consumed, since the remote never saw the
    /// press.
    Swallow,
}

/// Decides what a key event does while a macro may be `playing`. `stopper` remembers the key whose press stopped a
/// macro until that key is released, so its auto-repeats (which arrive once nothing plays) and its release are
/// consumed too.
pub(crate) fn stop_key(stopper: &mut Option<u32>, playing: bool, keycode: u32, pressed: bool) -> StopKey {
    if *stopper == Some(keycode) {
        if !pressed {
            *stopper = None;
        }
        return StopKey::Swallow;
    }
    if stops_macro(playing, pressed) {
        *stopper = Some(keycode);
        return StopKey::StopMacro;
    }
    StopKey::Route
}

/// Routes one key press or release. Presses reach the remote machine only when no dialog is visible and no bar
/// popover is open; releases of held keys always do, so nothing sticks. With a dialog or popover up the key is
/// left to it (arrows, Enter and Esc navigate or close the popover). Returns the events to send and whether
/// GTK should go on handling the key.
pub(crate) fn route_key(
    mapper: KeyMapper,
    tracker: &mut PressedTracker,
    keycode: u32,
    pressed: bool,
    dialog: bool,
    bar: BarUse,
) -> (Vec<InputEvent>, glib::Propagation) {
    let to_widgets = dialog || bar.menu_open;
    let Some(events) = mapper.handle(tracker, keycode, pressed, !to_widgets) else {
        return (Vec::new(), glib::Propagation::Proceed);
    };
    (events, if to_widgets { glib::Propagation::Proceed } else { glib::Propagation::Stop })
}

/// Where in the picture widget the video is now.
fn video_rect(picture: &gtk::Picture) -> Option<Rect> {
    let paintable = picture.paintable()?;
    fit_rect(
        f64::from(picture.width()),
        f64::from(picture.height()),
        u32::try_from(paintable.intrinsic_width()).ok()?,
        u32::try_from(paintable.intrinsic_height()).ok()?,
    )
}

/// Maps a widget-local point on the picture to an absolute move, using the current geometry.
fn move_event(picture: &gtk::Picture, x: f64, y: f64) -> Option<InputEvent> {
    let (x, y) = to_absolute(x, y, video_rect(picture)?);
    Some(InputEvent::MoveAbs { x, y })
}

pub fn attach(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>) {
    let tracker = viewer.tracker.clone();
    // The key that stopped a macro, while it is held (see `stop_key`).
    let stopper: Rc<Cell<Option<u32>>> = Rc::default();
    attach_keyboard(viewer, win, &tracker, &stopper);
    attach_focus(viewer, win, &tracker, &stopper);
    attach_mouse(viewer, win, &tracker);
    attach_touch(viewer, win, &tracker);
    attach_scroll(viewer, win);
    onscreen::attach(viewer);
}

fn attach_keyboard(
    viewer: &Rc<Viewer>,
    win: &Rc<ViewerWindow>,
    tracker: &Rc<RefCell<PressedTracker>>,
    stopper: &Rc<Cell<Option<u32>>>,
) {
    let Some(platform) = KeyPlatform::current() else {
        tracing::warn!("keyboard forwarding is not supported on this platform; keys are not sent");
        return;
    };
    let key = gtk::EventControllerKey::new();
    key.set_propagation_phase(gtk::PropagationPhase::Capture);
    let handle = {
        let (viewer, window, tracker, stopper) =
            (viewer.clone(), win.window().clone(), tracker.clone(), stopper.clone());
        move |keycode: u32, pressed: bool| -> glib::Propagation {
            let mut stop = stopper.get();
            let action = stop_key(&mut stop, viewer.macro_playing(), keycode, pressed);
            stopper.set(stop);
            match action {
                StopKey::StopMacro => {
                    viewer.stop_macro();
                    return glib::Propagation::Stop;
                }
                StopKey::Swallow => return glib::Propagation::Stop,
                StopKey::Route => {}
            }
            let dialog = window.visible_dialog().is_some();
            let mapper = KeyMapper { platform, swap_cmd_ctrl: viewer.profile.borrow().swap_cmd_ctrl };
            let (events, propagation) =
                route_key(mapper, &mut tracker.borrow_mut(), keycode, pressed, dialog, viewer.bar_use());
            for ev in events {
                viewer.send(ev);
            }
            propagation
        }
    };
    let on_press = handle.clone();
    key.connect_key_pressed(move |_, _, keycode, _| on_press(keycode, true));
    key.connect_key_released(move |_, _, keycode, _| {
        handle(keycode, false);
    });
    win.window().add_controller(key);
}

fn attach_focus(
    viewer: &Rc<Viewer>,
    win: &Rc<ViewerWindow>,
    tracker: &Rc<RefCell<PressedTracker>>,
    stopper: &Rc<Cell<Option<u32>>>,
) {
    let (viewer, tracker, stopper) = (viewer.clone(), tracker.clone(), stopper.clone());
    win.window().connect_is_active_notify(move |w| {
        if !w.is_active() {
            // Its release may happen elsewhere; a later press of that key is a new one.
            stopper.set(None);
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
            viewer.window().pointer_off_bar();
            if hover_forwarded(&viewer)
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
            if is_touch(g) {
                return;
            }
            viewer.window().pointer_off_bar();
            if stops_macro(viewer.macro_playing(), true) {
                viewer.stop_macro();
                return;
            }
            if !pointer_forwarded(&viewer) {
                return;
            }
            let Some(button) = MouseButton::from_gdk_button(g.current_button()) else { return };
            if let Some(ev) = move_event(&picture, x, y) {
                viewer.send(ev);
            }
            let events = tracker.borrow_mut().button(button, true);
            if !events.is_empty() {
                held.borrow_mut().push(button);
            }
            for ev in events {
                viewer.send(ev);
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
            for ev in tracker.borrow_mut().button(button, false) {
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
                for ev in tracker.borrow_mut().button(button, false) {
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

/// The touch input of one viewer: feeds fingers on the picture to [`Touch`] and does what it says.
struct TouchInput {
    viewer: Rc<Viewer>,
    picture: gtk::Picture,
    view: ZoomView,
    tracker: Rc<RefCell<PressedTracker>>,
    touch: RefCell<Touch>,
    /// The single pending `Touch` deadline.
    timer: RefCell<Option<glib::SourceId>>,
}

impl TouchInput {
    fn event(self: &Rc<Self>, event: &gdk::Event) {
        let kind = event.event_type();
        // The end of a touch that was taken away names no finger that can be relied on.
        if kind == gdk::EventType::TouchCancel {
            return self.reset();
        }
        if !matches!(kind, gdk::EventType::TouchBegin | gdk::EventType::TouchUpdate | gdk::EventType::TouchEnd) {
            return;
        }
        let finger = event.event_sequence().as_ptr() as FingerId;
        let at = point_in(self.view.widget().upcast_ref(), event);
        let now = Instant::now();
        let actions = match (kind, at) {
            (gdk::EventType::TouchBegin, Some(at)) => {
                let zoomed = self.view.zoom().zoomed();
                self.touch.borrow_mut().begin(finger, at, now, zoomed, || self.swallows())
            }
            (gdk::EventType::TouchUpdate, Some(at)) => self.touch.borrow_mut().update(finger, at, now),
            (gdk::EventType::TouchEnd, _) => self.touch.borrow_mut().end(finger, now),
            _ => return,
        };
        self.run(actions);
    }

    /// Whether a touch that begins now is for the viewer and not for the remote machine: it stops a macro, hides a
    /// tapped-open bar, or the bar is in use.
    fn swallows(&self) -> bool {
        self.viewer.window().note_touch();
        // GTK tells the bar that a touch on it is the pointer arriving, but not that a later touch is elsewhere.
        self.viewer.window().pointer_off_bar();
        if stops_macro(self.viewer.macro_playing(), true) {
            self.viewer.stop_macro();
            return true;
        }
        self.viewer.window().tap_outside_bar() || !forward_pointer(self.viewer.bar_use())
    }

    /// Forgets the fingers and lets go of what they held.
    fn reset(self: &Rc<Self>) {
        let actions = self.touch.borrow_mut().reset();
        self.run(actions);
    }

    /// Does `actions`, then waits for the next deadline.
    fn run(self: &Rc<Self>, actions: Vec<TouchAction>) {
        for action in actions {
            self.act(action);
        }
        if let Some(old) = self.timer.borrow_mut().take() {
            old.remove();
        }
        let Some(deadline) = self.touch.borrow().deadline() else { return };
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(deadline.saturating_duration_since(Instant::now()), move || {
            if let Some(this) = weak.upgrade() {
                // The source is gone once it has fired: forget it without removing it.
                *this.timer.borrow_mut() = None;
                let actions = this.touch.borrow_mut().poll(Instant::now());
                this.run(actions);
            }
        });
        *self.timer.borrow_mut() = Some(id);
    }

    fn act(&self, action: TouchAction) {
        match action {
            TouchAction::View { from, to, factor } => {
                self.view.pinch(from, to, factor);
                self.keep_pointer_in_view();
            }
            TouchAction::ViewEnd => self.view.settle(),
            // A release always goes out, whatever has happened since the press: nothing may stick.
            TouchAction::Release(button) => self.button(button, false),
            _ if !pointer_forwarded(&self.viewer) => {}
            TouchAction::MoveTo(at) => {
                let at = self.view.zoom().to_picture(at);
                if let Some(ev) = move_event(&self.picture, at.x, at.y) {
                    self.viewer.send(ev);
                }
            }
            TouchAction::MoveBy { dx, dy } => {
                let Some(video) = video_rect(&self.picture) else { return };
                let (x, y) = self.viewer.pointer();
                let (x, y) = from_absolute(x, y, video);
                let scale = self.view.zoom().scale();
                if let Some(ev) = move_event(&self.picture, x + dx / scale, y + dy / scale) {
                    self.viewer.send(ev);
                }
                self.keep_pointer_in_view();
            }
            TouchAction::Press(button) => self.button(button, true),
            TouchAction::Wheel { dx, dy } => self.viewer.send(InputEvent::Wheel { dx, dy }),
        }
    }

    /// Switches touchpad mode on or off.
    fn set_touchpad(self: &Rc<Self>, on: bool) {
        let actions = self.touch.borrow_mut().set_touchpad(on);
        self.run(actions);
        self.keep_pointer_in_view();
    }

    /// In touchpad mode the zoomed view always shows the remote pointer, so that a tap never clicks on something
    /// that isn't in view.
    fn keep_pointer_in_view(&self) {
        if self.touch.borrow().touchpad()
            && let Some(video) = video_rect(&self.picture)
        {
            let (x, y) = self.viewer.pointer();
            let (x, y) = from_absolute(x, y, video);
            self.view.show(Point::new(x, y));
        }
    }

    fn button(&self, button: MouseButton, pressed: bool) {
        for ev in self.tracker.borrow_mut().button(button, pressed) {
            self.viewer.send(ev);
        }
    }
}

/// Where in `widget` an event of its window is.
pub(crate) fn point_in(widget: &gtk::Widget, event: &gdk::Event) -> Option<Point> {
    let (x, y) = event.position()?;
    let native = widget.native()?;
    let (left, top) = native.surface_transform();
    let p = native.compute_point(widget, &graphene::Point::new((x - left) as f32, (y - top) as f32))?;
    Some(Point::new(f64::from(p.x()), f64::from(p.y())))
}

fn attach_touch(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>, tracker: &Rc<RefCell<PressedTracker>>) {
    let view = win.zoom_view().clone();
    let input = Rc::new(TouchInput {
        viewer: viewer.clone(),
        picture: win.picture().clone(),
        view: view.clone(),
        tracker: tracker.clone(),
        touch: RefCell::default(),
        timer: RefCell::default(),
    });
    // On the zoomed view's frame, which stays put while a pinch moves the picture in it.
    let fingers = gtk::EventControllerLegacy::new();
    {
        let input = input.clone();
        fingers.connect_event(move |_, event| {
            input.event(event);
            glib::Propagation::Proceed
        });
    }
    view.widget().add_controller(fingers);
    {
        let input = Rc::downgrade(&input);
        view.on_resize(move || {
            if let Some(input) = input.upgrade() {
                input.keep_pointer_in_view();
            }
        });
    }
    let bar = win.bar();
    let on = viewer.profile.borrow().touchpad;
    bar.set_touchpad(on);
    input.set_touchpad(on);
    {
        let input = input.clone();
        bar.on_touchpad_toggled(move |on| {
            input.viewer.edit_profile(|p| p.touchpad = on);
            input.set_touchpad(on);
        });
    }
    win.window().connect_is_active_notify(move |w| {
        if !w.is_active() {
            input.reset();
        }
    });
}

fn attach_scroll(viewer: &Rc<Viewer>, win: &Rc<ViewerWindow>) {
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    let acc = RefCell::new(ScrollAccumulator::new(5));
    let viewer = viewer.clone();
    scroll.connect_scroll(move |_, dx, dy| {
        if !hover_forwarded(&viewer) {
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

#[cfg(test)]
mod tests {
    use kvmd_client::hid::keyboard::KeyPlatform;

    use super::*;

    // Linux hardware keycodes (evdev + 8).
    const CTRL: u32 = 29 + 8;
    const KEY_A: u32 = 30 + 8;
    const DOWN: u32 = 108 + 8;

    const MAPPER: KeyMapper = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: false };
    const IDLE: BarUse = BarUse { pointer_on_bar: false, menu_open: false };
    const ON_BAR: BarUse = BarUse { pointer_on_bar: true, menu_open: false };
    const MENU: BarUse = BarUse { pointer_on_bar: true, menu_open: true };

    fn key(code: &'static str, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    #[test]
    fn held_ctrl_is_released_when_bar_use_begins() {
        let mut t = PressedTracker::new();
        let (events, prop) = route_key(MAPPER, &mut t, CTRL, true, false, IDLE);
        assert_eq!(events, vec![key("ControlLeft", true)]);
        assert_eq!(prop, glib::Propagation::Stop);
        // What `Viewer::set_bar_use` does when the pointer reaches the bar.
        assert!(BarUse::entering_use(IDLE, ON_BAR));
        assert_eq!(t.release_all(), vec![key("ControlLeft", false)]);
        // The physical release later sends nothing more.
        let (events, _) = route_key(MAPPER, &mut t, CTRL, false, false, MENU);
        assert!(events.is_empty());
    }

    #[test]
    fn held_key_is_released_when_a_popover_opens_with_the_pointer_on_the_bar() {
        let mut t = PressedTracker::new();
        // Keys still reach the remote with the pointer on the bar.
        let (events, _) = route_key(MAPPER, &mut t, CTRL, true, false, ON_BAR);
        assert_eq!(events, vec![key("ControlLeft", true)]);
        // A popover opens: what `Viewer::set_bar_use` does.
        assert!(BarUse::entering_use(ON_BAR, MENU));
        assert_eq!(t.release_all(), vec![key("ControlLeft", false)]);
        // The physical release is not sent a second time.
        let (events, prop) = route_key(MAPPER, &mut t, CTRL, false, false, MENU);
        assert!(events.is_empty());
        assert_eq!(prop, glib::Propagation::Proceed);
    }

    #[test]
    fn keys_go_to_an_open_popover() {
        let mut t = PressedTracker::new();
        for pressed in [true, false] {
            let (events, prop) = route_key(MAPPER, &mut t, DOWN, pressed, false, MENU);
            assert!(events.is_empty());
            assert_eq!(prop, glib::Propagation::Proceed);
        }
    }

    #[test]
    fn keys_still_reach_the_remote_with_the_pointer_on_the_bar() {
        let mut t = PressedTracker::new();
        let (events, prop) = route_key(MAPPER, &mut t, KEY_A, true, false, ON_BAR);
        assert_eq!(events, vec![key("KeyA", true)]);
        assert_eq!(prop, glib::Propagation::Stop);
    }

    #[test]
    fn release_of_a_held_key_goes_through_while_a_popover_or_dialog_is_up() {
        for (dialog, bar) in [(false, MENU), (true, IDLE)] {
            let mut t = PressedTracker::new();
            route_key(MAPPER, &mut t, KEY_A, true, false, IDLE);
            let (events, prop) = route_key(MAPPER, &mut t, KEY_A, false, dialog, bar);
            assert_eq!(events, vec![key("KeyA", false)]);
            assert_eq!(prop, glib::Propagation::Proceed);
        }
    }

    #[test]
    fn presses_are_dropped_while_a_dialog_is_visible() {
        let mut t = PressedTracker::new();
        let (events, prop) = route_key(MAPPER, &mut t, KEY_A, true, true, IDLE);
        assert!(events.is_empty());
        assert_eq!(prop, glib::Propagation::Proceed);
    }

    #[test]
    fn a_press_while_a_macro_plays_stops_it_and_is_consumed() {
        assert!(stops_macro(true, true));
        assert!(!stops_macro(true, false), "releases are routed as usual");
        assert!(!stops_macro(false, true));
        // The consumed press never reached the tracker, so its release later sends nothing.
        let mut t = PressedTracker::new();
        let (events, _) = route_key(MAPPER, &mut t, KEY_A, false, false, IDLE);
        assert!(events.is_empty());
    }

    #[test]
    fn the_key_that_stops_a_macro_is_swallowed_with_its_repeats_and_release() {
        let mut stopper = None;
        assert_eq!(stop_key(&mut stopper, true, KEY_A, true), StopKey::StopMacro);
        // Auto-repeat presses arrive with no macro playing any more: still swallowed.
        assert_eq!(stop_key(&mut stopper, false, KEY_A, true), StopKey::Swallow);
        assert_eq!(stop_key(&mut stopper, false, KEY_A, true), StopKey::Swallow);
        // Other keys go to the remote as usual meanwhile.
        assert_eq!(stop_key(&mut stopper, false, CTRL, true), StopKey::Route);
        assert_eq!(stop_key(&mut stopper, false, CTRL, false), StopKey::Route);
        // Its release is swallowed too (the remote never saw the press), and ends the swallowing.
        assert_eq!(stop_key(&mut stopper, false, KEY_A, false), StopKey::Swallow);
        assert_eq!(stopper, None);
        assert_eq!(stop_key(&mut stopper, false, KEY_A, true), StopKey::Route);
        assert_eq!(stop_key(&mut stopper, false, KEY_A, false), StopKey::Route);
    }

    #[test]
    fn releases_never_stop_a_macro() {
        let mut stopper = None;
        assert_eq!(stop_key(&mut stopper, true, KEY_A, false), StopKey::Route);
        assert_eq!(stopper, None);
    }

    #[test]
    fn pointer_is_not_forwarded_while_the_bar_is_in_use() {
        assert!(forward_pointer(IDLE));
        assert!(!forward_pointer(ON_BAR));
        assert!(!forward_pointer(BarUse { pointer_on_bar: false, menu_open: true }));
    }

    #[test]
    fn the_mouse_is_not_followed_while_another_window_is_active() {
        assert!(forward_hover(IDLE, true));
        assert!(!forward_hover(IDLE, false));
        assert!(!forward_hover(ON_BAR, true));
        assert!(!forward_hover(MENU, false));
    }
}
