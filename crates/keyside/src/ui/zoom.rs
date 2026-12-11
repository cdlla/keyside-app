//! Zooming the local view: how far in it is, and the widget that shows the picture that way. The remote machine
//! never knows.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{glib, graphene, gsk};

use crate::ui::touch::Point;

/// The furthest the view zooms in.
pub const MAX_SCALE: f64 = 5.0;
/// How much of the view's size [`Zoom::showing`] keeps between a point and the view's edges.
const SHOWING_MARGIN: f64 = 0.15;
/// Ending a pinch below this goes back to the whole picture.
pub const SNAP_SCALE: f64 = 1.1;

/// Which part of the picture shows: the picture is drawn `scale` times as large, with its top left corner at
/// (`x`, `y`) of the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zoom {
    scale: f64,
    x: f64,
    y: f64,
}

impl Zoom {
    /// The whole picture.
    pub const OUT: Zoom = Zoom { scale: 1.0, x: 0.0, y: 0.0 };

    pub fn zoomed(self) -> bool {
        self.scale > 1.0
    }

    /// How many times as large as the whole picture's the view's details are.
    pub fn scale(self) -> f64 {
        self.scale
    }

    /// What is under `from` goes under `to`, `factor` times as large, in a `w`×`h` view that the picture always
    /// fills.
    #[must_use]
    pub fn pinched(self, from: Point, to: Point, factor: f64, w: f64, h: f64) -> Zoom {
        let on_picture = self.to_picture(from);
        let scale = (self.scale * factor).clamp(1.0, MAX_SCALE);
        Zoom { scale, x: to.x - on_picture.x * scale, y: to.y - on_picture.y * scale }.within(w, h)
    }

    /// Moved so that the picture fills a `w`×`h` view.
    #[must_use]
    pub fn within(self, w: f64, h: f64) -> Zoom {
        let axis = |offset: f64, size: f64| offset.clamp(size * (1.0 - self.scale), 0.0);
        Zoom { scale: self.scale, x: axis(self.x, w), y: axis(self.y, h) }
    }

    /// Moved just enough for the point `p` of the unzoomed picture to show, well inside a `w`×`h` view unless the
    /// picture ends there.
    #[must_use]
    pub fn showing(self, p: Point, w: f64, h: f64) -> Zoom {
        let axis = |offset: f64, at: f64, size: f64| {
            let margin = size * SHOWING_MARGIN;
            offset.clamp(margin - at * self.scale, size - margin - at * self.scale)
        };
        Zoom { scale: self.scale, x: axis(self.x, p.x, w), y: axis(self.y, p.y, h) }.within(w, h)
    }

    /// At the end of a pinch: all the way out if it is nearly there.
    #[must_use]
    pub fn settled(self) -> Zoom {
        if self.scale < SNAP_SCALE { Zoom::OUT } else { self }
    }

    /// The point of the unzoomed picture shown at `p` of the view.
    pub fn to_picture(self, p: Point) -> Point {
        Point::new((p.x - self.x) / self.scale, (p.y - self.y) / self.scale)
    }

    fn transform(self) -> Option<gsk::Transform> {
        self.zoomed().then(|| {
            gsk::Transform::new()
                .translate(&graphene::Point::new(self.x as f32, self.y as f32))
                .scale(self.scale as f32, self.scale as f32)
        })
    }
}

impl Default for Zoom {
    fn default() -> Self {
        Zoom::OUT
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ZoomLayout {
        pub zoom: Cell<Zoom>,
        size: Cell<(i32, i32)>,
        pub resized: RefCell<Option<Rc<dyn Fn()>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ZoomLayout {
        const NAME: &'static str = "KeysideZoomLayout";
        type Type = super::ZoomLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for ZoomLayout {}

    impl LayoutManagerImpl for ZoomLayout {
        fn measure(&self, widget: &gtk::Widget, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child() else { return (0, 0, -1, -1) };
            let (min, nat, _, _) = child.measure(orientation, for_size);
            (min, nat, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, _baseline: i32) {
            // The view may have become smaller.
            let zoom = self.zoom.get().within(f64::from(width), f64::from(height));
            self.zoom.set(zoom);
            if let Some(child) = widget.first_child() {
                child.allocate(width, height, -1, zoom.transform());
            }
            if self.size.replace((width, height)) != (width, height)
                && let Some(resized) = self.resized.borrow().clone()
            {
                // Not in the middle of laying out.
                glib::idle_add_local_once(move || resized());
            }
        }
    }
}

glib::wrapper! {
    /// Gives a widget's only child all of its space, zoomed.
    pub struct ZoomLayout(ObjectSubclass<imp::ZoomLayout>) @extends gtk::LayoutManager;
}

/// Shows a widget, zoomed in by pinching.
#[derive(Clone)]
pub struct ZoomView {
    bin: adw::Bin,
    layout: ZoomLayout,
}

impl ZoomView {
    pub fn new(child: &impl IsA<gtk::Widget>) -> ZoomView {
        let layout: ZoomLayout = glib::Object::new();
        let bin = adw::Bin::builder().child(child).layout_manager(&layout).overflow(gtk::Overflow::Hidden).build();
        ZoomView { bin, layout }
    }

    pub fn widget(&self) -> &adw::Bin {
        &self.bin
    }

    /// Calls `f` after the view's size has changed.
    pub fn on_resize(&self, f: impl Fn() + 'static) {
        self.layout.imp().resized.replace(Some(Rc::new(f)));
    }

    pub fn zoom(&self) -> Zoom {
        self.layout.imp().zoom.get()
    }

    /// See [`Zoom::pinched`].
    pub fn pinch(&self, from: Point, to: Point, factor: f64) {
        let (w, h) = (f64::from(self.bin.width()), f64::from(self.bin.height()));
        self.set(self.zoom().pinched(from, to, factor, w, h));
    }

    /// See [`Zoom::showing`].
    pub fn show(&self, p: Point) {
        self.set(self.zoom().showing(p, f64::from(self.bin.width()), f64::from(self.bin.height())));
    }

    /// See [`Zoom::settled`].
    pub fn settle(&self) {
        self.set(self.zoom().settled());
    }

    fn set(&self, zoom: Zoom) {
        if self.layout.imp().zoom.replace(zoom) != zoom {
            self.bin.queue_allocate();
        }
    }
}

#[doc(hidden)]
pub mod widget_checks {
    use super::*;

    fn lay_out(view: &ZoomView) {
        let _ = view.bin.measure(gtk::Orientation::Horizontal, -1);
        view.bin.allocate(400, 300, -1, None);
    }

    /// Where the picture's own point (`x`, `y`) shows in the view.
    fn shown(view: &ZoomView, child: &gtk::Picture, x: f32, y: f32) -> (f32, f32) {
        let p = child.compute_point(&view.bin, &graphene::Point::new(x, y)).expect("same tree");
        (p.x(), p.y())
    }

    pub fn zoom_view_shows_the_picture_where_the_fingers_put_it() {
        let picture = gtk::Picture::new();
        picture.set_can_shrink(true);
        let view = ZoomView::new(&picture);
        let resized = Rc::new(Cell::new(0));
        {
            let resized = resized.clone();
            view.on_resize(move || resized.set(resized.get() + 1));
        }
        lay_out(&view);
        assert_eq!((picture.width(), picture.height()), (400, 300));
        assert_eq!(shown(&view, &picture, 100.0, 100.0), (100.0, 100.0));

        view.pinch(Point::new(100.0, 100.0), Point::new(120.0, 90.0), 2.0);
        lay_out(&view);
        assert!(view.zoom().zoomed());
        assert_eq!(shown(&view, &picture, 100.0, 100.0), (120.0, 90.0));
        assert_eq!(view.zoom().to_picture(Point::new(120.0, 90.0)), Point::new(100.0, 100.0));
        assert_eq!((picture.width(), picture.height()), (400, 300), "the picture's own size stays");

        view.pinch(Point::new(0.0, 0.0), Point::new(0.0, 0.0), 0.5);
        view.settle();
        lay_out(&view);
        assert!(!view.zoom().zoomed());
        assert_eq!(shown(&view, &picture, 100.0, 100.0), (100.0, 100.0));

        while glib::MainContext::default().iteration(false) {}
        assert_eq!(resized.get(), 1, "told of a new size, not of zooming");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f64 = 400.0;
    const H: f64 = 300.0;

    fn p(x: f64, y: f64) -> Point {
        Point::new(x, y)
    }

    #[test]
    fn a_pinch_keeps_what_is_under_the_fingers_there() {
        let z = Zoom::OUT.pinched(p(100.0, 50.0), p(100.0, 50.0), 2.0, W, H);
        assert!(z.zoomed());
        assert_eq!(z.to_picture(p(100.0, 50.0)), p(100.0, 50.0));
        let z = z.pinched(p(100.0, 50.0), p(130.0, 40.0), 1.5, W, H);
        assert_eq!(z.to_picture(p(130.0, 40.0)), p(100.0, 50.0));
    }

    #[test]
    fn the_picture_always_fills_the_view() {
        let z = Zoom::OUT.pinched(p(200.0, 150.0), p(200.0, 150.0), 2.0, W, H);
        let z = z.pinched(p(0.0, 0.0), p(5000.0, 5000.0), 1.0, W, H);
        assert_eq!(z.to_picture(p(0.0, 0.0)), p(0.0, 0.0), "dragged right and down: the top left corner stops it");
        let z = z.pinched(p(0.0, 0.0), p(-5000.0, -5000.0), 1.0, W, H);
        assert_eq!(z.to_picture(p(W, H)), p(W, H), "dragged left and up: the bottom right corner stops it");
    }

    #[test]
    fn it_never_zooms_out_past_the_whole_picture_or_in_past_the_limit() {
        assert_eq!(Zoom::OUT.pinched(p(10.0, 10.0), p(90.0, 90.0), 0.2, W, H), Zoom::OUT);
        let z = Zoom::OUT.pinched(p(0.0, 0.0), p(0.0, 0.0), 100.0, W, H);
        assert_eq!(z.scale, MAX_SCALE);
    }

    #[test]
    fn nearly_out_goes_all_the_way_out() {
        let z = Zoom::OUT.pinched(p(0.0, 0.0), p(0.0, 0.0), 1.05, W, H);
        assert!(z.zoomed());
        assert_eq!(z.settled(), Zoom::OUT);
        let z = Zoom::OUT.pinched(p(0.0, 0.0), p(0.0, 0.0), 1.5, W, H);
        assert_eq!(z.settled(), z);
    }

    #[test]
    fn the_view_follows_a_point_only_as_far_as_it_must() {
        let z = Zoom::OUT.pinched(p(0.0, 0.0), p(0.0, 0.0), 2.0, W, H);
        assert_eq!(z.showing(p(100.0, 75.0), W, H), z, "in the middle of the view already");
        let followed = z.showing(p(180.0, 75.0), W, H);
        assert_eq!(followed.to_picture(p(W * 0.85, 150.0)), p(180.0, 75.0), "brought in from the right");
        assert_eq!(z.showing(p(W, H), W, H).to_picture(p(W, H)), p(W, H), "up to the picture's corner");
        assert_eq!(z.showing(p(0.0, 0.0), W, H), z);
        assert_eq!(Zoom::OUT.showing(p(W, 0.0), W, H), Zoom::OUT, "the whole picture never moves");
    }

    #[test]
    fn a_smaller_view_is_still_filled() {
        let z = Zoom::OUT.pinched(p(W, H), p(W, H), 3.0, W, H).within(200.0, 100.0);
        assert_eq!(z.to_picture(p(200.0, 100.0)), p(200.0, 100.0));
    }
}
