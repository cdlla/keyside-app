//! Pure touch-gesture state machine: turns fingers on the picture into pointer actions.
//!
//! Nothing here reads the clock or touches GTK: callers pass `now` to every method that needs it, and call
//! [`Touch::poll`] when [`Touch::deadline`] is due. Points are in the view's own coordinates (logical pixels).
//!
//! - One finger: a tap is a left click, a drag drags with the left button held, a still hold is a right click.
//! - Two fingers: scroll the remote machine, or pinch to zoom the local view. Once zoomed in, they move the view.
//! - Three or more fingers belong to the system (GNOME's gestures): whatever was going on ends.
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
    /// No finger is down.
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
    /// Nothing more until every finger has lifted.
    Done,
}

#[derive(Debug)]
pub struct Touch {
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
        Touch { fingers: Vec::new(), gesture: Gesture::Idle, last_tap: None }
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
            (1, _) if swallow() => self.gesture = Gesture::Done,
            (1, _) => self.gesture = Gesture::Pending { anchor: self.anchor(at, now), since: now, moved: false },
            (2, Gesture::Pending { .. }) => {
                self.last_tap = None;
                for f in &mut self.fingers {
                    f.start = f.at;
                }
                self.gesture = Gesture::Pair { zoomed };
            }
            // A stray second finger doesn't end a drag.
            (2, Gesture::Drag { .. }) => {}
            _ => out.extend(self.give_up()),
        }
        out
    }

    /// A finger moved.
    #[must_use]
    pub fn update(&mut self, id: FingerId, at: Point, now: Instant) -> Vec<TouchAction> {
        let mut out = self.poll(now);
        let Some(finger) = self.fingers.iter_mut().find(|f| f.id == id) else { return out };
        finger.at = at;
        finger.seen = now;
        let travel = finger.travel();
        match self.gesture {
            Gesture::Pending { anchor, since, .. } if travel >= SLOP => {
                self.gesture = Gesture::Pending { anchor, since, moved: true };
                out.extend(self.poll(now));
            }
            Gesture::Drag { finger } if finger == id => out.push(TouchAction::MoveTo(at)),
            Gesture::Pair { zoomed } => out.extend(self.decide(zoomed)),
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
            // The stray second finger of a drag.
            Gesture::Drag { finger } if finger != id => return out,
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

    /// Does what is due at `now`: starts a drag, or clicks right for a hold.
    #[must_use]
    pub fn poll(&mut self, now: Instant) -> Vec<TouchAction> {
        let (Some(deadline), Some(&finger)) = (self.deadline(), self.fingers.first()) else { return Vec::new() };
        match self.gesture {
            _ if now < deadline => Vec::new(),
            Gesture::Pending { moved: true, .. } => self.drag(finger).into(),
            _ => {
                self.last_tap = None;
                self.gesture = Gesture::Done;
                vec![
                    TouchAction::MoveTo(finger.start),
                    TouchAction::Press(MouseButton::Right),
                    TouchAction::Release(MouseButton::Right),
                ]
            }
        }
    }

    /// When to call [`Touch::poll`] next.
    pub fn deadline(&self) -> Option<Instant> {
        match self.gesture {
            Gesture::Pending { since, moved, .. } => Some(since + if moved { SETTLE } else { HOLD }),
            _ => None,
        }
    }

    /// Takes hold of what is where `finger` came down.
    fn drag(&mut self, finger: Finger) -> [TouchAction; 3] {
        self.last_tap = None;
        self.gesture = Gesture::Drag { finger: finger.id };
        [TouchAction::MoveTo(finger.start), TouchAction::Press(MouseButton::Left), TouchAction::MoveTo(finger.at)]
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
            Gesture::Drag { .. } => vec![TouchAction::Release(MouseButton::Left)],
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
        vec![TouchAction::MoveTo(from)]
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
    use super::TouchAction::{MoveTo, Press, Release, View, ViewEnd, Wheel};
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
            let mut held: Option<MouseButton> = None;
            let mut check = |out: Vec<TouchAction>| {
                for a in out {
                    match a {
                        Press(b) => assert_eq!(held.replace(b), None, "round {round}: pressed while held"),
                        Release(b) => assert_eq!(held.take(), Some(b), "round {round}: released what wasn't held"),
                        View { factor, .. } => assert!(factor.is_finite() && factor > 0.0),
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
            assert_eq!(last, click(Left, 333.0, 222.0), "round {round}");
            check(last);
            assert_eq!(held, None, "round {round}");
        }
    }
}
