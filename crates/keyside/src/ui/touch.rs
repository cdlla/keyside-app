//! Pure touch-gesture state machine: turns fingers on the picture into pointer actions.
//!
//! Nothing here reads the clock or touches GTK: callers pass `now` to every method that needs it, and call
//! [`Touch::poll`] when [`Touch::deadline`] is due. Points are in the view's own coordinates (logical pixels).
//!
//! - One finger: a tap is a left click, a drag drags with the left button held, a still hold is a right click.
//! - Two fingers: scroll the remote machine, or pinch to zoom the local view. Once zoomed in, they move the view.
//! - Three or more fingers belong to the system (GNOME's gestures): whatever was going on ends.
//!
//! In touchpad mode the fingers move the remote pointer instead of pointing at things:
//!
//! - One finger: moving it moves the pointer, a tap clicks left where the pointer is, and moving right after a tap
//!   drags.
//! - Two fingers: a tap clicks right, and they scroll or pinch as above. Zoomed in they still scroll, since the view
//!   follows the pointer.
//!
//! A touch must never get stuck, and GTK doesn't always report the end of one (GNOME can take the fingers over).
//! So a finger that comes down again under the same id, or wasn't heard from for [`STALE`], counts as lifted.

use std::time::{Duration, Instant};

use kvmd_client::hid::event::MouseButton;

/// How far one finger moves before it drags.
pub const SLOP: f64 = 10.0;
/// How long a moving finger waits for a second one before it drags: fingers don't land at the same time.
pub const SETTLE: Duration = Duration::from_millis(80);
/// How long a still finger is held for a right click.
pub const HOLD: Duration = Duration::from_millis(500);
/// A tap this soon after the last one, and within [`DOUBLE_TAP_PX`] of it, lands on the same spot: fingers are less
/// exact than the remote machine's double click asks for.
pub const DOUBLE_TAP: Duration = Duration::from_millis(400);
pub const DOUBLE_TAP_PX: f64 = 40.0;
/// How far a finger of two moves before the gesture is told apart, if the other one has moved [`PAIR_BOTH`] too.
pub const PAIR_SLOP: f64 = 10.0;
pub const PAIR_BOTH: f64 = 4.0;
/// How far a finger of two moves before the gesture is told apart while the other one stays still. Longer, because
/// the fingers are reported one after the other.
pub const PAIR_ALONE: f64 = 30.0;
/// Finger travel for one wheel notch.
pub const SCROLL_STEP: f64 = 30.0;
/// A finger not heard from for this long is taken for lifted when another one comes down.
pub const STALE: Duration = Duration::from_secs(3);
/// Touchpad: how far a finger moves before it moves the pointer. Until then it may still become a tap.
pub const PAD_SLOP: f64 = 6.0;
/// Touchpad: the longest tap.
pub const TAP: Duration = Duration::from_millis(300);
/// Touchpad: how long a tap holds the button down for a finger coming down again to drag with.
pub const TAP_DRAG: Duration = Duration::from_millis(200);
/// Touchpad: the pointer moves this many times as far as a finger moving at this speed (pixels per millisecond) or
/// slower: short of the finger, for small targets.
pub const PAD_SLOW: (f64, f64) = (0.6, 0.1);
/// Touchpad: the same for this speed or faster: further than the finger, to cross the screen.
pub const PAD_FAST: (f64, f64) = (2.0, 1.0);
/// Touchpad: the shortest time between two reports of a finger. They can be handled in one go after a delay, which
/// doesn't make the finger faster.
const PAD_REPORT: Duration = Duration::from_millis(8);
/// The smallest finger distance a pinch is measured from.
const MIN_SPREAD: f64 = 20.0;

/// Identifies one finger while it is down.
pub type FingerId = usize;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    fn distance(self, other: Point) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    fn middle(self, other: Point) -> Point {
        Point { x: (self.x + other.x) / 2.0, y: (self.y + other.y) / 2.0 }
    }
}

/// What a touch event leads to, in order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchAction {
    /// Move the remote pointer to this point of the view.
    MoveTo(Point),
    /// Move the remote pointer this far from where it is.
    MoveBy {
        dx: f64,
        dy: f64,
    },
    Press(MouseButton),
    Release(MouseButton),
    /// Turn the remote wheel, in whole notches with kvmd's signs (`dy` -1 scrolls down).
    Wheel {
        dx: i8,
        dy: i8,
    },
    /// Move and scale the local view: what is under `from` goes under `to`, `factor` times as large.
    View {
        from: Point,
        to: Point,
        factor: f64,
    },
    /// The fingers moving the view have lifted.
    ViewEnd,
}

#[derive(Clone, Copy, Debug)]
struct Finger {
    id: FingerId,
    start: Point,
    at: Point,
    seen: Instant,
}

impl Finger {
    fn travel(&self) -> f64 {
        self.start.distance(self.at)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    /// No finger is down, and nothing is held.
    Idle,
    /// One finger is down and may still become a tap, a drag or a hold. `anchor` is where a tap would click. Once it
    /// has `moved`, it drags as soon as a second finger is no longer to be expected.
    Pending {
        anchor: Point,
        since: Instant,
        moved: bool,
    },
    /// This finger drags with the left button held.
    Drag {
        finger: FingerId,
    },
    /// Two fingers are down and haven't moved enough to tell what they do.
    Pair {
        zoomed: bool,
        since: Instant,
    },
    Scroll {
        horizontal: bool,
        last: Point,
        travel: f64,
    },
    View {
        last: Point,
        spread: f64,
    },
    /// Touchpad: no finger is down, and the last tap still holds the left button down.
    Tapped {
        until: Instant,
    },
    /// Touchpad: one finger is down and hasn't moved. `held`: the last tap still holds the left button down.
    Rest {
        since: Instant,
        held: bool,
    },
    /// Touchpad: this finger moves the pointer, dragging if the left button is `held`. `speed` is the finger's.
    Track {
        finger: FingerId,
        speed: f64,
        held: bool,
    },
    /// Nothing more until every finger has lifted.
    Done,
}

#[derive(Debug)]
pub struct Touch {
    touchpad: bool,
    fingers: Vec<Finger>,
    gesture: Gesture,
    /// Where and when the last tap clicked.
    last_tap: Option<(Point, Instant)>,
}

impl Default for Touch {
    fn default() -> Self {
        Self::new()
    }
}

impl Touch {
    pub fn new() -> Touch {
        Touch { touchpad: false, fingers: Vec::new(), gesture: Gesture::Idle, last_tap: None }
    }

    /// Switches touchpad mode on or off, ending whatever was going on.
    #[must_use]
    pub fn set_touchpad(&mut self, on: bool) -> Vec<TouchAction> {
        self.touchpad = on;
        self.reset()
    }

    pub fn touchpad(&self) -> bool {
        self.touchpad
    }

    /// A finger came down. `zoomed`: the local view is zoomed in. `swallow` is asked about the first finger only:
    /// true keeps the whole touch, until every finger has lifted, from doing anything.
    #[must_use]
    pub fn begin(
        &mut self,
        id: FingerId,
        at: Point,
        now: Instant,
        zoomed: bool,
        swallow: impl FnOnce() -> bool,
    ) -> Vec<TouchAction> {
        let mut out = self.drop_lost(id, now);
        self.fingers.push(Finger { id, start: at, at, seen: now });
        match (self.fingers.len(), self.gesture) {
            (1, _) if swallow() => out.extend(self.give_up()),
            (1, Gesture::Tapped { until }) if now < until => self.gesture = Gesture::Rest { since: now, held: true },
            (1, _) if self.touchpad => {
                out.extend(self.give_up());
                self.gesture = Gesture::Rest { since: now, held: false };
            }
            (1, _) => self.gesture = Gesture::Pending { anchor: self.anchor(at, now), since: now, moved: false },
            (2, Gesture::Pending { .. } | Gesture::Rest { .. } | Gesture::Track { held: false, .. }) => {
                out.extend(self.give_up());
                self.last_tap = None;
                for f in &mut self.fingers {
                    f.start = f.at;
                }
                self.gesture = Gesture::Pair { zoomed: zoomed && !self.touchpad, since: now };
            }
            // A stray second finger doesn't end a drag.
            (2, Gesture::Drag { .. } | Gesture::Track { .. }) => {}
            _ => out.extend(self.give_up()),
        }
        out
    }

    /// A finger moved.
    #[must_use]
    pub fn update(&mut self, id: FingerId, at: Point, now: Instant) -> Vec<TouchAction> {
        let mut out = self.poll(now);
        let Some(finger) = self.fingers.iter_mut().find(|f| f.id == id) else { return out };
        let (from, lasted) = (finger.at, now.saturating_duration_since(finger.seen));
        finger.at = at;
        finger.seen = now;
        let travel = finger.travel();
        match self.gesture {
            Gesture::Pending { anchor, since, .. } if travel >= SLOP => {
                self.gesture = Gesture::Pending { anchor, since, moved: true };
                out.extend(self.poll(now));
            }
            Gesture::Drag { finger } if finger == id => out.push(TouchAction::MoveTo(at)),
            Gesture::Rest { held, .. } if travel >= PAD_SLOP => {
                self.gesture = Gesture::Track { finger: id, speed: 0.0, held };
                // From the edge of the slop, so that the pointer doesn't jump.
                let start = finger.start;
                let part = PAD_SLOP / travel;
                let edge = Point::new(start.x + (at.x - start.x) * part, start.y + (at.y - start.y) * part);
                out.extend(self.track(edge, at, lasted));
            }
            Gesture::Track { finger, .. } if finger == id => out.extend(self.track(from, at, lasted)),
            Gesture::Pair { zoomed, .. } => out.extend(self.decide(zoomed)),
            Gesture::Scroll { .. } => out.extend(self.scroll()),
            Gesture::View { .. } => out.extend(self.view()),
            _ => {}
        }
        out
    }

    /// A finger lifted.
    #[must_use]
    pub fn end(&mut self, id: FingerId, now: Instant) -> Vec<TouchAction> {
        let mut out = self.poll(now);
        let Some(i) = self.fingers.iter().position(|f| f.id == id) else { return out };
        let finger = self.fingers.remove(i);
        match self.gesture {
            // A flick, over before it became a drag.
            Gesture::Pending { moved: true, .. } => out.extend(self.drag(finger)),
            Gesture::Pending { anchor, .. } => {
                self.last_tap = Some((anchor, now));
                out.extend([
                    TouchAction::MoveTo(anchor),
                    TouchAction::Press(MouseButton::Left),
                    TouchAction::Release(MouseButton::Left),
                ]);
            }
            Gesture::Rest { since, .. } => {
                // This ends the click of a tap before this one, so that the two make a double click.
                out.extend(self.give_up());
                if now.saturating_duration_since(since) < TAP {
                    out.push(TouchAction::Press(MouseButton::Left));
                    self.gesture = Gesture::Tapped { until: now + TAP_DRAG };
                }
                return out;
            }
            Gesture::Pair { since, .. } if self.touchpad && now.saturating_duration_since(since) < TAP => {
                out.extend([TouchAction::Press(MouseButton::Right), TouchAction::Release(MouseButton::Right)]);
            }
            // The stray second finger of a drag.
            Gesture::Drag { finger } | Gesture::Track { finger, .. } if finger != id => return out,
            _ => {}
        }
        out.extend(self.give_up());
        out
    }

    /// The touch was taken away (the system took the fingers over, or the window lost the focus): ends whatever was
    /// going on, without a click, and forgets every finger.
    #[must_use]
    pub fn reset(&mut self) -> Vec<TouchAction> {
        self.fingers.clear();
        self.last_tap = None;
        self.give_up()
    }

    /// Does what is due at `now`: starts a drag, clicks right for a hold, or lets go of a tap.
    #[must_use]
    pub fn poll(&mut self, now: Instant) -> Vec<TouchAction> {
        if self.deadline().is_none_or(|deadline| now < deadline) {
            return Vec::new();
        }
        match (self.gesture, self.fingers.first()) {
            (Gesture::Pending { moved: true, .. }, Some(&finger)) => self.drag(finger).into(),
            (Gesture::Pending { .. }, Some(&finger)) => {
                self.last_tap = None;
                self.gesture = Gesture::Done;
                vec![
                    TouchAction::MoveTo(finger.start),
                    TouchAction::Press(MouseButton::Right),
                    TouchAction::Release(MouseButton::Right),
                ]
            }
            _ => self.give_up(),
        }
    }

    /// When to call [`Touch::poll`] next.
    pub fn deadline(&self) -> Option<Instant> {
        match self.gesture {
            Gesture::Pending { since, moved, .. } => Some(since + if moved { SETTLE } else { HOLD }),
            Gesture::Tapped { until } => Some(until),
            _ => None,
        }
    }

    /// Takes hold of what is where `finger` came down.
    fn drag(&mut self, finger: Finger) -> [TouchAction; 3] {
        self.last_tap = None;
        self.gesture = Gesture::Drag { finger: finger.id };
        [TouchAction::MoveTo(finger.start), TouchAction::Press(MouseButton::Left), TouchAction::MoveTo(finger.at)]
    }

    /// Moves the pointer for a finger that went `from` one point `to` another in `lasted`.
    fn track(&mut self, from: Point, to: Point, lasted: Duration) -> Option<TouchAction> {
        let Gesture::Track { speed, .. } = &mut self.gesture else { return None };
        let now = from.distance(to) / (lasted.max(PAD_REPORT).as_secs_f64() * 1000.0);
        // Evened out, so that the pointer doesn't jerk.
        *speed = (*speed + now) / 2.0;
        let ((slow, from_speed), (fast, to_speed)) = (PAD_SLOW, PAD_FAST);
        let gain = slow + (fast - slow) * ((*speed - from_speed) / (to_speed - from_speed)).clamp(0.0, 1.0);
        (from != to).then_some(TouchAction::MoveBy { dx: (to.x - from.x) * gain, dy: (to.y - from.y) * gain })
    }

    /// Forgets the fingers whose end was never reported, given that finger `id` comes down now.
    fn drop_lost(&mut self, id: FingerId, now: Instant) -> Vec<TouchAction> {
        if self.fingers.iter().any(|f| f.id == id) {
            return self.reset();
        }
        let before = self.fingers.len();
        self.fingers.retain(|f| now.saturating_duration_since(f.seen) < STALE);
        if self.fingers.len() == before { Vec::new() } else { self.give_up() }
    }

    /// Where a finger coming down at `at` would click: on the last tap's spot if this is a double tap.
    fn anchor(&self, at: Point, now: Instant) -> Point {
        match self.last_tap {
            Some((p, t)) if now.saturating_duration_since(t) <= DOUBLE_TAP && p.distance(at) <= DOUBLE_TAP_PX => p,
            _ => at,
        }
    }

    /// Ends the gesture. The fingers still down do nothing more.
    fn give_up(&mut self) -> Vec<TouchAction> {
        let out = match self.gesture {
            Gesture::Drag { .. }
            | Gesture::Tapped { .. }
            | Gesture::Rest { held: true, .. }
            | Gesture::Track { held: true, .. } => vec![TouchAction::Release(MouseButton::Left)],
            Gesture::View { .. } => vec![TouchAction::ViewEnd],
            _ => Vec::new(),
        };
        self.gesture = if self.fingers.is_empty() { Gesture::Idle } else { Gesture::Done };
        out
    }

    /// Tells what two fingers do, once they have moved enough.
    fn decide(&mut self, zoomed: bool) -> Vec<TouchAction> {
        let [a, b] = self.fingers[..] else { return Vec::new() };
        let (most, least) = (a.travel().max(b.travel()), a.travel().min(b.travel()));
        if most < PAIR_SLOP || (!zoomed && least < PAIR_BOTH && most < PAIR_ALONE) {
            return Vec::new();
        }
        let (from, to) = (a.start.middle(b.start), a.at.middle(b.at));
        let spread = a.at.distance(b.at);
        let apart = (spread - a.start.distance(b.start)).abs();
        if zoomed || apart > from.distance(to) {
            self.gesture = Gesture::View { last: to, spread };
            return Vec::new();
        }
        let horizontal = (to.x - from.x).abs() > (to.y - from.y).abs();
        self.gesture = Gesture::Scroll { horizontal, last: to, travel: 0.0 };
        // The remote machine scrolls what is under its pointer.
        if self.touchpad { Vec::new() } else { vec![TouchAction::MoveTo(from)] }
    }

    fn scroll(&mut self) -> Option<TouchAction> {
        let Gesture::Scroll { horizontal, last, travel } = self.gesture else { return None };
        let [a, b] = self.fingers[..] else { return None };
        let to = a.at.middle(b.at);
        let travel = travel + if horizontal { to.x - last.x } else { to.y - last.y };
        let notches = (travel / SCROLL_STEP).trunc();
        self.gesture = Gesture::Scroll { horizontal, last: to, travel: travel - notches * SCROLL_STEP };
        // The page follows the fingers: moving up scrolls down, which is a negative wheel.
        let n = notches.clamp(-127.0, 127.0) as i8;
        match (n, horizontal) {
            (0, _) => None,
            (n, true) => Some(TouchAction::Wheel { dx: n, dy: 0 }),
            (n, false) => Some(TouchAction::Wheel { dx: 0, dy: n }),
        }
    }

    fn view(&mut self) -> Option<TouchAction> {
        let Gesture::View { last, spread } = self.gesture else { return None };
        let [a, b] = self.fingers[..] else { return None };
        let (to, now) = (a.at.middle(b.at), a.at.distance(b.at));
        self.gesture = Gesture::View { last: to, spread: now };
        Some(TouchAction::View { from: last, to, factor: now.max(MIN_SPREAD) / spread.max(MIN_SPREAD) })
    }
}

#[cfg(test)]
mod tests {
    use super::TouchAction::{MoveBy, MoveTo, Press, Release, View, ViewEnd, Wheel};
    use super::*;
    use MouseButton::{Left, Right};

    /// Drives a `Touch` along a clock of its own.
    struct Rig {
        touch: Touch,
        now: Instant,
        zoomed: bool,
    }

    impl Rig {
        fn new() -> Rig {
            Rig { touch: Touch::new(), now: Instant::now(), zoomed: false }
        }

        fn wait(&mut self, ms: u64) -> Vec<TouchAction> {
            self.now += Duration::from_millis(ms);
            self.touch.poll(self.now)
        }

        fn down(&mut self, id: FingerId, x: f64, y: f64) -> Vec<TouchAction> {
            self.touch.begin(id, Point::new(x, y), self.now, self.zoomed, || false)
        }

        fn to(&mut self, id: FingerId, x: f64, y: f64) -> Vec<TouchAction> {
            self.now += Duration::from_millis(10);
            self.touch.update(id, Point::new(x, y), self.now)
        }

        fn up(&mut self, id: FingerId) -> Vec<TouchAction> {
            self.now += Duration::from_millis(10);
            self.touch.end(id, self.now)
        }

        /// A quick tap; returns everything it did.
        fn tap(&mut self, x: f64, y: f64) -> Vec<TouchAction> {
            let mut out = self.down(1, x, y);
            out.extend(self.up(1));
            out
        }
    }

    fn click(b: MouseButton, x: f64, y: f64) -> Vec<TouchAction> {
        vec![MoveTo(Point::new(x, y)), Press(b), Release(b)]
    }

    #[test]
    fn a_tap_clicks_left_when_the_finger_lifts() {
        let mut r = Rig::new();
        assert_eq!(r.down(1, 50.0, 60.0), []);
        assert_eq!(r.to(1, 55.0, 62.0), [], "a small wobble is still a tap");
        assert_eq!(r.up(1), click(Left, 50.0, 60.0));
        assert_eq!(r.wait(5000), [], "nothing follows");
    }

    #[test]
    fn a_drag_starts_where_the_finger_came_down() {
        let mut r = Rig::new();
        assert_eq!(r.down(1, 50.0, 60.0), []);
        assert_eq!(r.wait(100), []);
        assert_eq!(r.to(1, 62.0, 60.0), [MoveTo(Point::new(50.0, 60.0)), Press(Left), MoveTo(Point::new(62.0, 60.0))]);
        assert_eq!(r.to(1, 90.0, 60.0), [MoveTo(Point::new(90.0, 60.0))]);
        assert_eq!(r.wait(2000), [], "resting during a drag is no hold");
        assert_eq!(r.up(1), [Release(Left)]);
    }

    #[test]
    fn a_still_hold_clicks_right_once() {
        let mut r = Rig::new();
        assert_eq!(r.down(1, 50.0, 60.0), []);
        assert_eq!(r.touch.deadline(), Some(r.now + HOLD));
        assert_eq!(r.wait(499), []);
        assert_eq!(r.wait(1), click(Right, 50.0, 60.0));
        assert_eq!(r.touch.deadline(), None);
        assert_eq!(r.wait(1000), []);
        assert_eq!(r.to(1, 200.0, 200.0), [], "the finger does nothing more");
        assert_eq!(r.up(1), []);
        assert_eq!(r.tap(10.0, 10.0), click(Left, 10.0, 10.0));
    }

    #[test]
    fn a_hold_is_noticed_even_if_its_timer_is_late() {
        let mut r = Rig::new();
        let _ = r.down(1, 50.0, 60.0);
        r.now += Duration::from_millis(700);
        assert_eq!(r.up(1), click(Right, 50.0, 60.0));
    }

    #[test]
    fn a_double_tap_lands_twice_on_the_same_spot() {
        let mut r = Rig::new();
        assert_eq!(r.tap(50.0, 60.0), click(Left, 50.0, 60.0));
        r.wait(150);
        assert_eq!(r.tap(65.0, 50.0), click(Left, 50.0, 60.0));
        r.wait(150);
        assert_eq!(r.tap(200.0, 60.0), click(Left, 200.0, 60.0), "elsewhere is a new tap");
        r.wait(600);
        assert_eq!(r.tap(205.0, 60.0), click(Left, 205.0, 60.0), "later is a new tap");
    }

    #[test]
    fn a_drag_or_hold_soon_after_a_tap_starts_under_the_finger() {
        let mut r = Rig::new();
        r.tap(50.0, 60.0);
        r.wait(150);
        let _ = r.down(1, 75.0, 60.0);
        r.wait(100);
        assert_eq!(r.to(1, 95.0, 60.0)[0], MoveTo(Point::new(75.0, 60.0)));
        r.up(1);
        r.tap(50.0, 60.0);
        r.wait(150);
        let _ = r.down(1, 75.0, 60.0);
        assert_eq!(r.wait(500), click(Right, 75.0, 60.0));
    }

    #[test]
    fn fingers_landing_apart_while_moving_never_drag() {
        // Three fingers of a swipe come down 25 ms apart, the first ones already on their way.
        let mut r = Rig::new();
        let mut out = r.down(1, 100.0, 300.0);
        out.extend(r.to(1, 100.0, 288.0));
        out.extend(r.to(1, 100.0, 276.0));
        out.extend(r.down(2, 200.0, 280.0));
        out.extend(r.to(1, 100.0, 264.0));
        out.extend(r.to(2, 200.0, 270.0));
        out.extend(r.down(3, 300.0, 270.0));
        for id in 1..=3 {
            out.extend(r.to(id, 100.0, 10.0));
            out.extend(r.up(id));
        }
        assert!(!out.iter().any(|a| matches!(a, Press(_) | Release(_) | Wheel { .. })), "{out:?}");
    }

    #[test]
    fn a_drag_waits_for_a_second_finger_but_not_for_long() {
        let mut r = Rig::new();
        let _ = r.down(1, 50.0, 60.0);
        assert_eq!(r.to(1, 70.0, 60.0), []);
        assert_eq!(r.touch.deadline(), Some(r.now - Duration::from_millis(10) + SETTLE));
        assert_eq!(
            r.wait(SETTLE.as_millis() as u64),
            [MoveTo(Point::new(50.0, 60.0)), Press(Left), MoveTo(Point::new(70.0, 60.0))]
        );
        assert_eq!(r.up(1), [Release(Left)]);
    }

    #[test]
    fn a_quick_flick_of_one_finger_is_a_drag() {
        let mut r = Rig::new();
        let _ = r.down(1, 50.0, 60.0);
        let _ = r.to(1, 150.0, 60.0);
        assert_eq!(
            r.up(1),
            [MoveTo(Point::new(50.0, 60.0)), Press(Left), MoveTo(Point::new(150.0, 60.0)), Release(Left)]
        );
    }

    #[test]
    fn two_fingers_up_scroll_down() {
        let mut r = Rig::new();
        assert_eq!(r.down(1, 100.0, 300.0), []);
        assert_eq!(r.down(2, 200.0, 300.0), []);
        assert_eq!(r.to(1, 100.0, 288.0), [], "one finger's report isn't enough");
        assert_eq!(r.to(2, 200.0, 288.0), [MoveTo(Point::new(150.0, 300.0))]);
        let mut out = Vec::new();
        for y in (188..288).rev() {
            out.extend(r.to(1, 100.0, f64::from(y)));
            out.extend(r.to(2, 200.0, f64::from(y)));
        }
        assert_eq!(out, [Wheel { dx: 0, dy: -1 }; 3], "100 px is three notches");
        assert_eq!(r.up(1), []);
        assert_eq!(r.to(2, 200.0, 20.0), [], "the finger left behind does nothing");
        assert_eq!(r.up(2), []);
    }

    #[test]
    fn scrolling_stays_on_its_axis() {
        let mut r = Rig::new();
        let _ = r.down(1, 100.0, 300.0);
        let _ = r.down(2, 200.0, 300.0);
        let _ = r.to(1, 115.0, 300.0);
        let _ = r.to(2, 215.0, 300.0);
        let mut out = r.to(1, 175.0, 360.0);
        out.extend(r.to(2, 275.0, 360.0));
        assert_eq!(out, [Wheel { dx: 1, dy: 0 }; 2]);
    }

    #[test]
    fn a_fast_flick_is_not_a_pinch() {
        // The first report moves one finger a long way before the other one is heard from.
        let mut r = Rig::new();
        let _ = r.down(1, 100.0, 300.0);
        let _ = r.down(2, 100.0, 400.0);
        assert_eq!(r.to(1, 100.0, 272.0), []);
        assert_eq!(r.to(2, 100.0, 372.0), [MoveTo(Point::new(100.0, 350.0))]);
    }

    #[test]
    fn fingers_moving_apart_zoom() {
        let mut r = Rig::new();
        let _ = r.down(1, 100.0, 300.0);
        let _ = r.down(2, 200.0, 300.0);
        assert_eq!(r.to(1, 90.0, 300.0), []);
        assert_eq!(r.to(2, 210.0, 300.0), []);
        assert_eq!(
            r.to(2, 270.0, 300.0),
            [View { from: Point::new(150.0, 300.0), to: Point::new(180.0, 300.0), factor: 180.0 / 120.0 }]
        );
        assert_eq!(r.up(2), [ViewEnd]);
        assert_eq!(r.up(1), []);
    }

    #[test]
    fn one_finger_can_stay_still_in_a_pinch() {
        let mut r = Rig::new();
        let _ = r.down(1, 100.0, 300.0);
        let _ = r.down(2, 200.0, 300.0);
        assert_eq!(r.to(2, 235.0, 300.0), []);
        assert!(matches!(r.to(2, 245.0, 300.0)[..], [View { factor, .. }] if factor > 1.0));
    }

    #[test]
    fn two_fingers_move_the_view_once_zoomed() {
        let mut r = Rig::new();
        r.zoomed = true;
        let _ = r.down(1, 100.0, 300.0);
        let _ = r.down(2, 200.0, 300.0);
        assert_eq!(r.to(1, 100.0, 285.0), []);
        let mut out = r.to(2, 200.0, 285.0);
        out.extend(r.to(1, 100.0, 270.0));
        assert!(out.iter().all(|a| matches!(a, View { .. })) && out.len() == 2, "{out:?}");
    }

    #[test]
    fn a_third_finger_ends_everything_without_a_click() {
        let mut r = Rig::new();
        let mut out = r.down(1, 100.0, 300.0);
        out.extend(r.down(2, 200.0, 300.0));
        out.extend(r.down(3, 300.0, 300.0));
        for id in 1..=3 {
            out.extend(r.to(id, 100.0, 10.0));
        }
        for id in 1..=3 {
            out.extend(r.up(id));
        }
        assert_eq!(out, []);
        assert_eq!(r.tap(10.0, 10.0), click(Left, 10.0, 10.0));
    }

    #[test]
    fn a_drag_survives_a_second_finger_but_not_a_third() {
        let mut r = Rig::new();
        let _ = r.down(1, 100.0, 300.0);
        r.wait(100);
        let _ = r.to(1, 150.0, 300.0);
        assert_eq!(r.down(2, 400.0, 300.0), []);
        assert_eq!(r.to(2, 500.0, 300.0), []);
        assert_eq!(r.up(2), []);
        assert_eq!(r.to(1, 160.0, 300.0), [MoveTo(Point::new(160.0, 300.0))]);
        assert_eq!(r.down(2, 400.0, 300.0), []);
        assert_eq!(r.down(3, 500.0, 300.0), [Release(Left)]);
        assert_eq!(r.to(1, 10.0, 10.0), []);
    }

    #[test]
    fn taking_the_touch_away_releases_and_never_clicks() {
        let mut r = Rig::new();
        let _ = r.down(1, 100.0, 300.0);
        assert_eq!(r.touch.reset(), []);
        assert_eq!(r.up(1), [], "the lift that follows is no tap");
        let _ = r.down(1, 100.0, 300.0);
        r.wait(100);
        let _ = r.to(1, 150.0, 300.0);
        assert_eq!(r.touch.reset(), [Release(Left)]);
        assert_eq!(r.to(1, 170.0, 300.0), []);
    }

    #[test]
    fn a_finger_whose_lift_was_lost_comes_back() {
        let mut r = Rig::new();
        let _ = r.down(1, 100.0, 300.0);
        r.wait(100);
        let _ = r.to(1, 150.0, 300.0);
        // GNOME took the fingers over and said nothing. The next finger gets the same id.
        assert_eq!(r.down(1, 20.0, 20.0), [Release(Left)]);
        assert_eq!(r.up(1), click(Left, 20.0, 20.0));
    }

    #[test]
    fn lost_fingers_are_forgotten_after_a_while() {
        let mut r = Rig::new();
        for id in 1..=3 {
            let _ = r.down(id, 100.0 * id as f64, 300.0);
        }
        r.now += STALE;
        assert_eq!(r.down(9, 20.0, 20.0), []);
        assert_eq!(r.up(9), click(Left, 20.0, 20.0));
    }

    #[test]
    fn a_swallowed_touch_does_nothing_until_every_finger_lifts() {
        let mut r = Rig::new();
        assert_eq!(r.touch.begin(1, Point::new(5.0, 5.0), r.now, false, || true), []);
        assert_eq!(r.down(2, 90.0, 5.0), []);
        assert_eq!(r.to(1, 300.0, 5.0), []);
        assert_eq!(r.up(1), []);
        assert_eq!(r.up(2), []);
        assert_eq!(r.wait(1000), []);
        assert_eq!(r.tap(10.0, 10.0), click(Left, 10.0, 10.0));
    }

    fn touchpad() -> Rig {
        let mut r = Rig::new();
        assert_eq!(r.touch.set_touchpad(true), []);
        r
    }

    /// How far `out` moves the pointer in all.
    fn moved(out: &[TouchAction]) -> (f64, f64) {
        out.iter().fold((0.0, 0.0), |(x, y), a| match a {
            MoveBy { dx, dy } => (x + dx, y + dy),
            _ => (x, y),
        })
    }

    #[test]
    fn touchpad_tap_clicks_without_moving_the_pointer() {
        let mut r = touchpad();
        assert_eq!(r.down(1, 50.0, 60.0), []);
        assert_eq!(r.to(1, 54.0, 60.0), [], "a small wobble is still a tap");
        assert_eq!(r.up(1), [Press(Left)]);
        assert_eq!(r.touch.deadline(), Some(r.now + TAP_DRAG));
        assert_eq!(r.wait(TAP_DRAG.as_millis() as u64), [Release(Left)]);
        assert_eq!(r.touch.deadline(), None);
        assert_eq!(r.wait(5000), []);
    }

    #[test]
    fn touchpad_finger_moves_the_pointer_and_never_clicks() {
        let mut r = touchpad();
        let mut out = r.down(1, 50.0, 60.0);
        for x in 51..=150 {
            out.extend(r.to(1, f64::from(x), 60.0));
        }
        out.extend(r.up(1));
        out.extend(r.wait(2000));
        assert!(out.iter().all(|a| matches!(a, MoveBy { .. })), "{out:?}");
        let (dx, dy) = moved(&out);
        // 100 px a pixel at a time, less the slop, at the slow gain.
        assert!((dx - 94.0 * PAD_SLOW.0).abs() < 1.0 && dy == 0.0, "{dx} {dy}");
    }

    #[test]
    fn touchpad_moves_further_for_a_fast_finger() {
        let mut r = touchpad();
        let mut out = r.down(1, 50.0, 60.0);
        for x in 1..=20 {
            out.extend(r.to(1, 50.0, 60.0 + f64::from(x) * 20.0));
        }
        let (dx, dy) = moved(&out);
        assert!(dx == 0.0 && dy > 394.0 && dy <= 394.0 * PAD_FAST.0, "{dx} {dy}");
        assert_eq!(out.last(), Some(&MoveBy { dx: 0.0, dy: 20.0 * PAD_FAST.0 }));
    }

    #[test]
    fn touchpad_finger_put_down_elsewhere_does_not_move_the_pointer() {
        let mut r = touchpad();
        let _ = r.down(1, 50.0, 60.0);
        let _ = r.to(1, 80.0, 60.0);
        assert_eq!(r.up(1), []);
        assert_eq!(r.down(1, 300.0, 300.0), []);
        let out = r.to(1, 300.0, 310.0);
        let (dx, dy) = moved(&out);
        assert!(dx == 0.0 && dy > 0.0 && dy < 10.0, "only past the slop: {out:?}");
    }

    #[test]
    fn touchpad_reports_handled_in_one_go_are_no_fast_finger() {
        let mut r = touchpad();
        let _ = r.down(1, 50.0, 60.0);
        let _ = r.to(1, 58.0, 60.0);
        for x in 1..=5 {
            let out = r.touch.update(1, Point::new(58.0 + 0.5 * f64::from(x), 60.0), r.now);
            assert!(moved(&out).0 < 0.5, "{out:?}");
        }
    }

    #[test]
    fn touchpad_rest_is_no_click() {
        let mut r = touchpad();
        let _ = r.down(1, 50.0, 60.0);
        assert_eq!(r.touch.deadline(), None);
        assert_eq!(r.wait(2000), [], "no right click while the finger rests");
        assert_eq!(r.up(1), [], "and no click when it lifts");
    }

    #[test]
    fn touchpad_tap_then_move_drags() {
        let mut r = touchpad();
        assert_eq!(r.tap(50.0, 60.0), [Press(Left)]);
        assert_eq!(r.wait(100), []);
        assert_eq!(r.down(1, 200.0, 200.0), [], "the button stays down");
        let out = r.to(1, 230.0, 200.0);
        assert!(matches!(out[..], [MoveBy { .. }]), "{out:?}");
        assert_eq!(r.wait(5000), [], "for as long as it takes");
        assert_eq!(r.up(1), [Release(Left)]);
        assert_eq!(r.wait(1000), []);
    }

    #[test]
    fn touchpad_two_taps_double_click() {
        let mut r = touchpad();
        assert_eq!(r.tap(50.0, 60.0), [Press(Left)]);
        assert_eq!(r.wait(100), []);
        assert_eq!(r.tap(90.0, 90.0), [Release(Left), Press(Left)]);
        assert_eq!(r.wait(200), [Release(Left)]);
        // Slower: the first click is over by then.
        assert_eq!(r.tap(50.0, 60.0), [Press(Left)]);
        assert_eq!(r.wait(250), [Release(Left)]);
        assert_eq!(r.tap(50.0, 60.0), [Press(Left)]);
    }

    #[test]
    fn touchpad_finger_coming_back_too_late_does_not_drag() {
        let mut r = touchpad();
        assert_eq!(r.tap(50.0, 60.0), [Press(Left)]);
        // The timer is late.
        r.now += TAP_DRAG;
        assert_eq!(r.down(1, 50.0, 60.0), [Release(Left)]);
        let out = r.to(1, 90.0, 60.0);
        assert!(matches!(out[..], [MoveBy { .. }]), "{out:?}");
        assert_eq!(r.up(1), []);
    }

    #[test]
    fn touchpad_two_finger_tap_clicks_right() {
        let mut r = touchpad();
        assert_eq!(r.down(1, 100.0, 300.0), []);
        assert_eq!(r.down(2, 200.0, 300.0), []);
        assert_eq!(r.up(2), [Press(Right), Release(Right)]);
        assert_eq!(r.to(1, 150.0, 300.0), [], "the finger left behind does nothing");
        assert_eq!(r.up(1), []);
        // Not if they rest, or if they scroll.
        let _ = r.down(1, 100.0, 300.0);
        let _ = r.down(2, 200.0, 300.0);
        r.wait(400);
        assert_eq!(r.up(1), []);
        assert_eq!(r.up(2), []);
    }

    #[test]
    fn touchpad_two_fingers_scroll_where_the_pointer_is_even_zoomed() {
        for zoomed in [false, true] {
            let mut r = touchpad();
            r.zoomed = zoomed;
            // The first finger was already moving the pointer.
            let _ = r.down(1, 100.0, 300.0);
            let _ = r.to(1, 100.0, 310.0);
            let mut out = r.down(2, 200.0, 310.0);
            for y in (200..310).rev() {
                out.extend(r.to(1, 100.0, f64::from(y)));
                out.extend(r.to(2, 200.0, f64::from(y)));
            }
            out.extend(r.up(1));
            out.extend(r.up(2));
            assert_eq!(out, [Wheel { dx: 0, dy: -1 }; 3], "zoomed: {zoomed}");
        }
    }

    #[test]
    fn touchpad_fingers_moving_apart_zoom() {
        let mut r = touchpad();
        let _ = r.down(1, 100.0, 300.0);
        let _ = r.down(2, 200.0, 300.0);
        let _ = r.to(1, 80.0, 300.0);
        let _ = r.to(2, 220.0, 300.0);
        let out = r.to(2, 260.0, 300.0);
        assert!(matches!(out[..], [View { factor, .. }] if factor > 1.0), "{out:?}");
        assert_eq!(r.up(1), [ViewEnd]);
    }

    #[test]
    fn touchpad_three_finger_swipe_does_nothing() {
        let mut r = touchpad();
        let mut out = r.down(1, 100.0, 300.0);
        out.extend(r.down(2, 200.0, 300.0));
        out.extend(r.down(3, 300.0, 300.0));
        for id in 1..=3 {
            out.extend(r.to(id, 100.0, 10.0));
        }
        for id in 1..=3 {
            out.extend(r.up(id));
        }
        assert_eq!(out, []);
        assert_eq!(r.tap(10.0, 10.0), [Press(Left)]);
    }

    #[test]
    fn touchpad_taken_away_lets_go_of_a_tap_and_of_a_drag() {
        let mut r = touchpad();
        let _ = r.tap(50.0, 60.0);
        assert_eq!(r.touch.reset(), [Release(Left)]);
        assert_eq!(r.wait(1000), []);
        let _ = r.tap(50.0, 60.0);
        let _ = r.down(1, 50.0, 60.0);
        let _ = r.to(1, 90.0, 60.0);
        assert_eq!(r.touch.reset(), [Release(Left)]);
        assert_eq!(r.up(1), []);
    }

    #[test]
    fn touchpad_tap_before_a_swallowed_touch_is_let_go() {
        let mut r = touchpad();
        let _ = r.tap(50.0, 60.0);
        assert_eq!(r.touch.begin(1, Point::new(5.0, 5.0), r.now, false, || true), [Release(Left)]);
        assert_eq!(r.to(1, 100.0, 5.0), []);
        assert_eq!(r.up(1), []);
    }

    #[test]
    fn switching_touchpad_mode_ends_what_was_going_on() {
        let mut r = touchpad();
        let _ = r.tap(50.0, 60.0);
        assert_eq!(r.touch.set_touchpad(false), [Release(Left)]);
        assert_eq!(r.tap(50.0, 60.0), click(Left, 50.0, 60.0));
        let _ = r.down(1, 50.0, 60.0);
        r.wait(100);
        let _ = r.to(1, 90.0, 60.0);
        assert_eq!(r.touch.set_touchpad(true), [Release(Left)]);
        assert_eq!(r.to(1, 95.0, 60.0), []);
        assert_eq!(r.up(1), []);
    }

    /// Whatever the fingers do, and whichever events get lost: presses and releases pair up, at most one button is
    /// held, only during a drag, and the next touch always works.
    #[test]
    fn nothing_ever_sticks() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut rand = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for round in 0..3000 {
            let mut r = Rig::new();
            let _ = r.touch.set_touchpad(round % 2 == 1);
            let mut held: Option<MouseButton> = None;
            let mut check = |out: Vec<TouchAction>| {
                for a in out {
                    match a {
                        Press(b) => assert_eq!(held.replace(b), None, "round {round}: pressed while held"),
                        Release(b) => assert_eq!(held.take(), Some(b), "round {round}: released what wasn't held"),
                        View { factor, .. } => assert!(factor.is_finite() && factor > 0.0),
                        MoveBy { dx, dy } => assert!(dx.is_finite() && dy.is_finite()),
                        MoveTo(_) => assert!(round % 2 == 0, "round {round}: a touchpad never points"),
                        _ => {}
                    }
                }
            };
            for _ in 0..rand(40) {
                let id = rand(4) as usize;
                let (x, y) = (rand(400) as f64, rand(400) as f64);
                r.zoomed = rand(2) == 0;
                let swallowed = rand(8) == 0;
                check(match rand(8) {
                    0 | 1 => r.touch.begin(id, Point::new(x, y), r.now, r.zoomed, || swallowed),
                    2 | 3 => r.to(id, x, y),
                    4 | 5 => r.up(id),
                    6 => r.wait(rand(900)),
                    _ if rand(6) == 0 => r.touch.reset(),
                    _ => Vec::new(),
                });
            }
            // The fingers are gone, and nobody said so.
            r.now += STALE;
            let mut last = r.tap(333.0, 222.0);
            if last.first() == Some(&Release(Left)) {
                last.remove(0);
                check(vec![Release(Left)]);
            }
            last.retain(|a| *a != ViewEnd);
            if r.touch.touchpad() {
                assert_eq!(last, [Press(Left)], "round {round}");
                last.extend(r.wait(TAP_DRAG.as_millis() as u64));
            } else {
                assert_eq!(last, click(Left, 333.0, 222.0), "round {round}");
            }
            check(last);
            assert_eq!(held, None, "round {round}");
        }
    }
}
