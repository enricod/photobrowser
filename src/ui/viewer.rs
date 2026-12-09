use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::{gdk, glib};
use gtk::prelude::*;

use super::grid::thumb_factory;
use super::item_object::{ItemObject, stars_text};
use super::state::{AppState, Zoom};
use crate::exif::ExifInfo;
use crate::media::{Item, ItemId};

/// Overlay text: file names, rating, EXIF summary.
pub fn info_text(item: &Item, exif: Option<&ExifInfo>) -> String {
    let status = if item.rejected {
        "Rejected".to_string()
    } else if item.rating == 0 {
        "Unrated".to_string()
    } else {
        stars_text(item.rating)
    };
    let mut lines = vec![item.file_names(), status];
    if let Some(summary) = exif.map(ExifInfo::summary).filter(|s| !s.is_empty()) {
        lines.push(summary);
    }
    lines.join("\n")
}

/// The point of an image shown contained (scaled to fit, centred, with bands beside or
/// above it) in a widget of size `widget`, under `at` in the widget: fractions of the
/// image's width and height. A point in a band goes to the image's nearest edge; an image
/// or widget with no size gives its centre.
fn image_point(widget: (f64, f64), image: (f64, f64), at: (f64, f64)) -> (f64, f64) {
    let ((ww, wh), (iw, ih)) = (widget, image);
    if ww <= 0.0 || wh <= 0.0 || iw <= 0.0 || ih <= 0.0 {
        return (0.5, 0.5);
    }
    let scale = (ww / iw).min(wh / ih);
    let (shown_w, shown_h) = (iw * scale, ih * scale);
    let x = (at.0 - (ww - shown_w) / 2.0) / shown_w;
    let y = (at.1 - (wh - shown_h) / 2.0) / shown_h;
    (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
}

/// The scroll position that puts `fraction` of the content in the middle of the view,
/// kept within the content.
fn centred_value(fraction: f64, upper: f64, page: f64) -> f64 {
    (fraction * upper - page / 2.0).clamp(0.0, (upper - page).max(0.0))
}

/// How far the image must be dragged before a drag counts as moving it: smaller jitter,
/// as during a double-click, keeps the zoom on its point.
const DRAG_THRESHOLD: f64 = 8.0;

pub struct Viewer {
    pub root: gtk::Overlay,
    scroller: gtk::ScrolledWindow,
    picture: gtk::Picture,
    info: gtk::Label,
    strip: gtk::ListView,
    strip_revealer: gtk::Revealer,
    zoom: Cell<Zoom>,
    current: RefCell<Option<ItemObject>>,
    drag_origin: Cell<(f64, f64)>,
    /// At 100%, the point of the image (fractions of its size) kept in the middle of the
    /// view while the image is laid out, until the user moves it.
    focus: Cell<Option<(f64, f64)>>,
    /// A centring waits for the layout to finish.
    centre_queued: Cell<bool>,
    /// A zoom to 100% waiting for its full-resolution image, with its point: the view stays
    /// fitted until then, so that it changes once.
    waiting: Cell<Option<(f64, f64)>>,
}

impl Viewer {
    pub fn new(state: &Rc<AppState>) -> Rc<Viewer> {
        let picture = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Contain)
            .can_shrink(true)
            .hexpand(true)
            .vexpand(true)
            .build();
        let scroller = gtk::ScrolledWindow::builder()
            .child(&picture)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .vexpand(true)
            .build();

        let strip = gtk::ListView::new(
            Some(state.selection.clone()),
            Some(thumb_factory(state, true)),
        );
        strip.set_orientation(gtk::Orientation::Horizontal);
        let strip_scroller = gtk::ScrolledWindow::builder()
            .child(&strip)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(110)
            .build();
        let strip_revealer = gtk::Revealer::builder()
            .child(&strip_scroller)
            .reveal_child(true)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();

        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        column.append(&scroller);
        column.append(&strip_revealer);

        let info = gtk::Label::builder()
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .xalign(0.0)
            .visible(false)
            .build();
        info.add_css_class("pb-osd");

        let root = gtk::Overlay::new();
        root.set_child(Some(&column));
        root.add_overlay(&info);
        root.add_css_class("pb-viewer");

        let viewer = Rc::new(Viewer {
            root,
            scroller,
            picture,
            info,
            strip: strip.clone(),
            strip_revealer,
            zoom: Cell::new(Zoom::Fit),
            current: RefCell::new(None),
            drag_origin: Cell::new((0.0, 0.0)),
            focus: Cell::new(None),
            centre_queued: Cell::new(false),
            waiting: Cell::new(None),
        });

        let click = gtk::GestureClick::new();
        let s = state.clone();
        let v = Rc::downgrade(&viewer);
        click.connect_pressed(move |_, n_press, x, y| {
            if n_press == 2
                && let Some(v) = v.upgrade()
            {
                s.toggle_zoom(v.point_at(x, y));
            }
        });
        viewer.scroller.add_controller(click);

        let drag = gtk::GestureDrag::new();
        let v = Rc::downgrade(&viewer);
        drag.connect_drag_begin(move |_, _, _| {
            if let Some(v) = v.upgrade() {
                v.drag_origin.set((
                    v.scroller.hadjustment().value(),
                    v.scroller.vadjustment().value(),
                ));
            }
        });
        let v = Rc::downgrade(&viewer);
        drag.connect_drag_update(move |_, dx, dy| {
            if let Some(v) = v.upgrade() {
                if dx.abs().max(dy.abs()) < DRAG_THRESHOLD && v.focus.get().is_some() {
                    return;
                }
                v.focus.set(None);
                let (h, vv) = v.drag_origin.get();
                v.scroller.hadjustment().set_value(h - dx);
                v.scroller.vadjustment().set_value(vv - dy);
            }
        });
        viewer.scroller.add_controller(drag);

        // Scrolling by hand also lets go of the zoom's point.
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let v = Rc::downgrade(&viewer);
        wheel.connect_scroll(move |_, _, _| {
            if let Some(v) = v.upgrade() {
                v.focus.set(None);
            }
            glib::Propagation::Proceed
        });
        viewer.scroller.add_controller(wheel);

        // The image's size at 100% is known only once it is laid out, and changes again
        // when the full-resolution image replaces the preview: centre the point each time.
        // The sizes change while GTK lays the image out, and a scroll set then is not drawn:
        // scroll once the layout is over.
        for adjustment in [viewer.scroller.hadjustment(), viewer.scroller.vadjustment()] {
            let v = Rc::downgrade(&viewer);
            adjustment.connect_changed(move |_| {
                let Some(viewer) = v.upgrade() else { return };
                if viewer.focus.get().is_none() || viewer.centre_queued.replace(true) {
                    return;
                }
                let v = v.clone();
                glib::idle_add_local_once(move || {
                    if let Some(v) = v.upgrade() {
                        v.centre_queued.set(false);
                        v.centre_on_focus();
                    }
                });
            });
        }

        let s = state.clone();
        strip.connect_activate(move |_, pos| s.show_at(pos));
        viewer
    }

    pub fn current(&self) -> Option<ItemObject> {
        self.current.borrow().clone()
    }

    pub fn current_id(&self) -> Option<ItemId> {
        self.current.borrow().as_ref().map(ItemObject::id)
    }

    /// Shows `obj` at fit-to-window; the caller supplies the first texture.
    pub fn set_current(&self, obj: &ItemObject, info: &str) {
        *self.current.borrow_mut() = Some(obj.clone());
        self.show_fit();
        self.picture.set_paintable(None::<&gdk::Paintable>);
        self.info.set_label(info);
    }

    pub fn set_texture(&self, texture: &gdk::Texture) {
        self.picture.set_paintable(Some(texture));
    }

    pub fn zoom(&self) -> Zoom {
        self.zoom.get()
    }

    /// Fits the image to the window; a zoom waiting for its image is dropped. The caller
    /// supplies the fitted texture.
    pub fn show_fit(&self) {
        self.waiting.set(None);
        self.focus.set(None);
        self.zoom.set(Zoom::Fit);
        self.scroller
            .set_policy(gtk::PolicyType::Never, gtk::PolicyType::Never);
        self.picture.set_can_shrink(true);
    }

    /// Shows `texture` at 100%, with the image's point `focus` (fractions of its size) in
    /// the middle of the view from the first frame drawn.
    pub fn show_actual(&self, texture: &gdk::Texture, focus: (f64, f64)) {
        self.waiting.set(None);
        self.focus.set(Some(focus));
        self.zoom.set(Zoom::Actual);
        self.scroller
            .set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        self.picture.set_can_shrink(false);
        self.picture.set_paintable(Some(texture));
        // The image's size at 100% is the texture's: scroll now, before GTK lays it out,
        // rather than after a frame drawn in the old place. The viewport keeps the value.
        let (width, height) = (self.scroller.width() as f64, self.scroller.height() as f64);
        for (adjustment, fraction, content, page) in [
            (self.scroller.hadjustment(), focus.0, texture.width() as f64, width),
            (self.scroller.vadjustment(), focus.1, texture.height() as f64, height),
        ] {
            let upper = content.max(page);
            adjustment.configure(
                centred_value(fraction, upper, page),
                0.0,
                upper,
                page * 0.1,
                page * 0.9,
                page,
            );
        }
    }

    /// Asks for 100% once the full-resolution image arrives (see `take_waiting`).
    pub fn wait_for_actual(&self, focus: (f64, f64)) {
        self.waiting.set(Some(focus));
    }

    /// The point of a zoom waiting for its image, which it no longer waits for.
    pub fn take_waiting(&self) -> Option<(f64, f64)> {
        self.waiting.take()
    }

    /// The point of the image under `(x, y)` in the viewer, as `set_zoom` takes it.
    pub fn point_at(&self, x: f64, y: f64) -> (f64, f64) {
        let at = self
            .scroller
            .compute_point(&self.picture, &gtk::graphene::Point::new(x as f32, y as f32))
            .map_or((x, y), |p| (f64::from(p.x()), f64::from(p.y())));
        let image = self.picture.paintable().map_or((0.0, 0.0), |p| {
            (p.intrinsic_width() as f64, p.intrinsic_height() as f64)
        });
        let widget = (self.picture.width() as f64, self.picture.height() as f64);
        image_point(widget, image, at)
    }

    fn centre_on_focus(&self) {
        let Some((fx, fy)) = self.focus.get() else {
            return;
        };
        for (adjustment, fraction) in [
            (self.scroller.hadjustment(), fx),
            (self.scroller.vadjustment(), fy),
        ] {
            adjustment.set_value(centred_value(
                fraction,
                adjustment.upper(),
                adjustment.page_size(),
            ));
        }
    }

    pub fn set_info(&self, text: &str) {
        self.info.set_label(text);
    }

    pub fn info_visible(&self) -> bool {
        self.info.is_visible()
    }

    pub fn toggle_info(&self) -> bool {
        let visible = !self.info.is_visible();
        self.info.set_visible(visible);
        visible
    }

    /// Keeps the filmstrip scrolled to the viewed item (without touching the selection).
    pub fn scroll_strip_to(&self, pos: u32) {
        self.strip.scroll_to(pos, gtk::ListScrollFlags::NONE, None);
    }

    pub fn toggle_strip(&self) {
        self.strip_revealer
            .set_reveal_child(!self.strip_revealer.reveals_child());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{FileKind, MediaFile};
    use std::path::PathBuf;

    fn item(rating: u8, rejected: bool) -> Item {
        let mut i = Item::new(vec![MediaFile {
            path: PathBuf::from("/p/IMG_1.JPG"),
            kind: FileKind::Jpeg,
            size: 1,
            mtime_ns: 0,
        }]);
        i.rating = rating;
        i.rejected = rejected;
        i
    }

    #[test]
    fn a_click_maps_to_the_point_of_the_fitted_image_under_it() {
        // A 400x200 image fitted in 400x400: scaled 1:1, with 100px bands above and below.
        assert_eq!(image_point((400.0, 400.0), (400.0, 200.0), (200.0, 200.0)), (0.5, 0.5));
        assert_eq!(image_point((400.0, 400.0), (400.0, 200.0), (100.0, 150.0)), (0.25, 0.25));
        // Scaled down by half: a 800x400 image in the same widget gives the same fractions.
        assert_eq!(image_point((400.0, 400.0), (800.0, 400.0), (300.0, 250.0)), (0.75, 0.75));
    }

    #[test]
    fn a_click_outside_the_fitted_image_goes_to_its_nearest_edge() {
        assert_eq!(image_point((400.0, 400.0), (400.0, 200.0), (200.0, 20.0)), (0.5, 0.0));
        assert_eq!(image_point((400.0, 400.0), (400.0, 200.0), (200.0, 390.0)), (0.5, 1.0));
    }

    #[test]
    fn an_image_of_unknown_size_zooms_to_its_centre() {
        assert_eq!(image_point((400.0, 400.0), (0.0, 0.0), (10.0, 10.0)), (0.5, 0.5));
        assert_eq!(image_point((0.0, 0.0), (400.0, 200.0), (10.0, 10.0)), (0.5, 0.5));
    }

    #[test]
    fn the_scroll_puts_the_point_in_the_middle_of_the_view() {
        // 4000px wide image, 1000px view: the centre is reached at 1500.
        assert_eq!(centred_value(0.5, 4000.0, 1000.0), 1500.0);
        assert_eq!(centred_value(0.25, 4000.0, 1000.0), 500.0);
    }

    #[test]
    fn the_scroll_stops_at_the_image_edges() {
        assert_eq!(centred_value(0.0, 4000.0, 1000.0), 0.0);
        assert_eq!(centred_value(1.0, 4000.0, 1000.0), 3000.0);
        // An image smaller than the view does not scroll.
        assert_eq!(centred_value(0.5, 800.0, 1000.0), 0.0);
    }

    #[test]
    fn info_shows_rating_state() {
        assert_eq!(info_text(&item(0, false), None), "IMG_1.JPG\nUnrated");
        assert_eq!(info_text(&item(3, false), None), "IMG_1.JPG\n★★★☆☆");
        assert_eq!(info_text(&item(3, true), None), "IMG_1.JPG\nRejected");
    }

    #[test]
    fn info_appends_exif_summary() {
        let exif = ExifInfo {
            iso: Some(200),
            ..Default::default()
        };
        assert_eq!(
            info_text(&item(1, false), Some(&exif)),
            "IMG_1.JPG\n★☆☆☆☆\nISO 200"
        );
        assert_eq!(
            info_text(&item(1, false), Some(&ExifInfo::default())),
            "IMG_1.JPG\n★☆☆☆☆"
        );
    }
}
