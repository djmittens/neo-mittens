//! The telemetry wings: the two panels beside the board, and what keeps them fresh.
//!
//! A Wing is a widget that draws one panel (draw.rs, fleet.rs) with the GPU:
//! the panel is turned into render nodes when its data changes, and putting it
//! on screen appends those. Nothing is rasterised on the CPU but what GTK
//! itself does that way (glyphs once, and the masks of the few paths when they
//! change). A panel is drawn in units of its own; `zoom` is how many of the
//! screen's pixels a unit is shown as (board.rs's sizes_for).
//!
//! On opening a wing arrives as the show's screens do: its parts take turns,
//! each as its line work first and then as itself (arrival.rs), at its true
//! values. A readout is never animated: nothing runs up to its level.
//!
//! Whatever in a panel leads somewhere (a thing that waits on you, a session,
//! a workspace) answers the pointer: it is outlined under it, a small unit says
//! what it is, and a click shows bright for a moment and is then acted on.
//!
//! Two things on a wing live (LIVE_MOTION): the mark of a unit at work
//! blinks, and the dial's knob swings to the busiest core and settles when that
//! changes. Each is a small widget of its own on top of the wing (a Speck), so
//! that when it moves GTK draws its few pixels again and nothing else.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gio, graphene, gsk, pango};

use crate::arrival::Arrival;
use crate::delos::Palette;
use crate::ink::{Ink, Live, Open, TAU};
use crate::state::{Fleet, Host, Target, TREND_SECONDS};
use crate::telemetry::{FleetPoller, HostSampler, Sessions, GPU_QUERY};
use crate::{delos, draw, fleet};

/// Whether the knob swings and the marks blink. Off, the knob jumps and the marks stay lit.
pub const LIVE_MOTION: bool = true;
// The knob is on a damped spring: the pull towards its core, and what slows it.
// A little less of that than would stop it dead: it runs just past and comes back.
const KNOB_PULL: f64 = 240.0;
const KNOB_DRAG: f64 = 24.0;
const KNOB_AT_REST: f64 = -TAU / 4.0; // while a wing arrives the knob waits at the top of the dial
const KNOB_REACH: f64 = 60.0; // how far from the hub's middle the knob's widget reaches
const BLINK_MS: u64 = 550; // the live mark: on, off, about once a second
const CHOSEN_MS: u64 = 110; // how long a thing that was clicked shows bright before it is acted on
/// How long an arrival takes at most, at a tempo of 1. Nothing is drawn again before it is over:
/// a new drawing in the middle would cost frames.
const ARRIVAL_MS: f64 = 700.0;
const SESSION_FRESH_SECONDS: f64 = 600.0; // a session idle for less than this is waiting on you

/// With DELOS_BOARD_TIMING set, says on stderr how long a step took.
fn timed<T>(what: &str, step: impl FnOnce() -> T) -> T {
    thread_local!(static ON: bool = std::env::var_os("DELOS_BOARD_TIMING").is_some());
    if !ON.with(|on| *on) {
        return step();
    }
    let started = Instant::now();
    let result = step();
    eprintln!("TIMING {what} {:.2} ms", started.elapsed().as_secs_f64() * 1000.0);
    result
}

/// How wide a wing is in its frame, in the drawing's units, and the frame's margins.
pub const WING_WIDE: f64 = 540.0;
pub const PADDING: f64 = 22.0;
pub const PADDING_TOP: f64 = 20.0;
const PANEL_WIDE: f64 = WING_WIDE - 2.0 * PADDING;

#[derive(Clone, PartialEq)]
enum Reading {
    Host(Box<Host>),
    Fleet(Box<Fleet>),
}

// ---- a speck: one mark that lives -----------------------------------------------

mod speck {
    use super::*;

    #[derive(Default)]
    pub struct Speck {
        pub palette: RefCell<Palette>,
        pub context: RefCell<Option<pango::Context>>,
        pub what: RefCell<Option<Live>>,
        pub zoom: Cell<f64>,
        pub lit: Cell<bool>,           // a mark's blink: on or off
        pub there: Cell<bool>,         // its part of the wing has arrived
        pub points: Cell<Option<f64>>, // where a knob points at this moment,
        pub speed: Cell<f64>,          // how fast it is turning, in radians a second,
        pub frame: Cell<Option<i64>>,  // and the frame it was last turned for
        pub tick: RefCell<Option<gtk::TickCallbackId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Speck {
        const NAME: &'static str = "DelosSpeck";
        type Type = super::Speck;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Speck {}

    impl WidgetImpl for Speck {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = match self.what.borrow().as_ref() {
                Some(Live::Mark { size, .. }) => *size,
                Some(Live::Knob { .. }) => KNOB_REACH * 2.0,
                None => 0.0,
            };
            let size = (size * self.zoom.get()).ceil() as i32;
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let (Some(context), palette) = (self.context.borrow().clone(), self.palette.borrow()) else { return };
            if !self.there.get() {
                return;
            }
            let zoom = self.zoom.get();
            snapshot.scale(zoom as f32, zoom as f32);
            let mut ink = Ink::new(snapshot, &context, &palette);
            ink.pixels = zoom * self.obj().scale_factor() as f64;
            match self.what.borrow().as_ref() {
                Some(Live::Mark { size, colour, .. }) if self.lit.get() => ink.block(0.0, 0.0, *size, *size, colour, 1.0),
                Some(Live::Knob { angle, .. }) => ink.knob(KNOB_REACH, KNOB_REACH, self.points.get().unwrap_or(*angle)),
                _ => {}
            }
        }
    }
}

glib::wrapper! {
    pub struct Speck(ObjectSubclass<speck::Speck>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Speck {
    fn new(palette: &Palette, context: &pango::Context, zoom: f64) -> Self {
        let speck: Speck = glib::Object::builder().property("can-target", false).build();
        let imp = speck.imp();
        *imp.palette.borrow_mut() = palette.clone();
        *imp.context.borrow_mut() = Some(context.clone());
        imp.zoom.set(zoom);
        imp.lit.set(true);
        speck
    }

    /// Where on the wing its middle is, in the drawing's units, and its size.
    fn middle(what: &Live) -> (f64, f64, f64) {
        match what {
            Live::Mark { x, y, size, .. } => (x + size / 2.0, y + size / 2.0, *size),
            Live::Knob { cx, cy, .. } => (*cx, *cy, KNOB_REACH * 2.0),
        }
    }

    /// Hands the speck what it is now. A knob that is up to be seen swings to its new spoke, the short way round.
    fn set(&self, what: &Live) {
        let imp = self.imp();
        if imp.what.borrow().as_ref() == Some(what) {
            return;
        }
        let resized = imp.what.borrow().as_ref().map(Self::middle).is_none_or(|(_, _, size)| size != Self::middle(what).2);
        *imp.what.borrow_mut() = Some(what.clone());
        if resized {
            self.queue_resize();
        }
        if let Live::Knob { angle, .. } = what {
            if imp.points.get().is_none() {
                imp.points.set(Some(*angle));
            }
            self.chase();
        }
        self.queue_draw();
    }

    /// Whether its part of the wing has arrived: it is not seen before.
    fn set_there(&self, there: bool) {
        if self.imp().there.replace(there) != there {
            self.queue_draw();
            self.chase();
        }
    }

    fn set_lit(&self, lit: bool) {
        let is_mark = matches!(self.imp().what.borrow().as_ref(), Some(Live::Mark { .. }));
        if self.imp().lit.replace(lit) != lit && is_mark {
            self.queue_draw();
        }
    }

    /// An arrival begins: a knob waits at the top of the dial.
    fn rest(&self) {
        if self.imp().points.get().is_some() {
            self.imp().points.set(Some(KNOB_AT_REST));
            self.imp().speed.set(0.0);
        }
    }

    /// Keeps frames coming for as long as a knob is not where it should point.
    fn chase(&self) {
        let imp = self.imp();
        if imp.points.get().is_none() || !imp.there.get() || imp.tick.borrow().is_some() {
            return;
        }
        imp.frame.set(None);
        let tick = self.add_tick_callback(|speck, clock| {
            let imp = speck.imp();
            let now = clock.frame_time();
            let seconds = imp.frame.replace(Some(now)).map_or(0.0, |before| ((now - before) as f64 / 1e6).min(0.05));
            if imp.there.get() && speck.turn(seconds) {
                return glib::ControlFlow::Continue;
            }
            imp.tick.borrow_mut().take();
            glib::ControlFlow::Break
        });
        *imp.tick.borrow_mut() = Some(tick);
    }

    /// Moves a knob towards the core it should point at. Returns whether it is still moving.
    fn turn(&self, seconds: f64) -> bool {
        let imp = self.imp();
        let Some(Live::Knob { angle: goal, .. }) = *imp.what.borrow() else { return false };
        let Some(at) = imp.points.get() else { return false };
        let away = (goal - at + TAU / 2.0).rem_euclid(TAU) - TAU / 2.0; // the short way round
        let speed = imp.speed.get();
        self.queue_draw();
        if !LIVE_MOTION || (away.abs() < 0.003 && speed.abs() < 0.02) {
            imp.points.set(Some(goal));
            imp.speed.set(0.0);
            return false;
        }
        let speed = speed + (KNOB_PULL * away - KNOB_DRAG * speed) * seconds;
        imp.speed.set(speed);
        imp.points.set(Some(at + speed * seconds));
        true
    }
}

// ---- a wing ---------------------------------------------------------------------

/// A panel as last drawn, in its own units.
#[derive(Default)]
struct Kept {
    size: (i32, i32, i32), // width, height, scale it was drawn for
    drawing: Option<gsk::RenderNode>,
    arrival: Option<Arrival>, // while it arrives
    live: Vec<Live>,
    opens: Vec<Open>,
}

/// A place that leads somewhere, as the pointer knows it: a new drawing of the panel may say something else about it.
type Place = (f64, f64, Target);

fn place(open: &Open) -> Place {
    (open.x, open.y, open.target.clone())
}

/// The pointer over a panel, in the panel's units.
#[derive(Default)]
struct Pointer {
    at: Option<(f64, f64)>,
    down: Option<Place>,   // what it was pressed on
    chosen: Option<Place>, // what was just clicked
}

/// What to do about something in a panel that was clicked.
type OnOpen = Rc<dyn Fn(&Target)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Wing {
        pub palette: RefCell<Palette>,
        pub context: RefCell<Option<pango::Context>>,
        pub(super) reading: RefCell<Option<Reading>>,
        pub(super) kept: RefCell<Kept>,
        pub arriving: Cell<Option<(Instant, f64)>>, // since when, and at what tempo
        pub arrival_tick: RefCell<Option<gtk::TickCallbackId>>,
        pub zoom: Cell<f64>,
        pub specks: RefCell<Vec<Speck>>,
        pub over: RefCell<Option<gtk::Fixed>>, // where the specks stand, over the wing
        pub(super) pointer: RefCell<Pointer>,
        pub on_open: RefCell<Option<OnOpen>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Wing {
        const NAME: &'static str = "DelosWing";
        type Type = super::Wing;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Wing {}

    impl WidgetImpl for Wing {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Vertical {
                let least = self.obj().least();
                (least, least, -1, -1)
            } else {
                (0, 0, -1, -1)
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            timed("paint", || self.obj().paint(snapshot));
        }
    }
}

glib::wrapper! {
    pub struct Wing(ObjectSubclass<imp::Wing>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Wing {
    /// A wing, and it with the layer over it on which its specks stand.
    fn new(palette: &Palette, on_open: OnOpen) -> (Self, gtk::Overlay) {
        let wing: Wing = glib::Object::builder().property("hexpand", true).property("vexpand", true).build();
        let imp = wing.imp();
        *imp.palette.borrow_mut() = palette.clone();
        *imp.context.borrow_mut() = Some(crate::ink::type_context(&wing));
        *imp.on_open.borrow_mut() = Some(on_open);
        imp.zoom.set(1.0);
        wing.follow_pointer();
        let over = gtk::Fixed::builder().can_target(false).build();
        let both = gtk::Overlay::builder().child(&wing).hexpand(true).vexpand(true).build();
        both.add_overlay(&over);
        *imp.over.borrow_mut() = Some(over);
        (wing, both)
    }

    /// The least height the panel needs for what it has to show, in pixels.
    fn least(&self) -> i32 {
        let least = match self.imp().reading.borrow().as_ref() {
            Some(Reading::Host(host)) => draw::host_height(host),
            Some(Reading::Fleet(fleet)) => fleet::fleet_height(fleet, PANEL_WIDE),
            None => 0.0,
        };
        (least * self.imp().zoom.get()).ceil() as i32
    }

    /// How many pixels a unit of the drawing is to be shown as.
    fn set_zoom(&self, zoom: f64) {
        if self.imp().zoom.replace(zoom) != zoom {
            *self.imp().kept.borrow_mut() = Kept::default(); // drawn again once its new size is known
            for speck in self.imp().specks.borrow().iter() {
                speck.imp().zoom.set(zoom);
                speck.queue_resize();
            }
            self.queue_resize();
        }
    }

    /// Hands the wing what it shows. It is drawn again only if that changed.
    fn set(&self, reading: Reading) {
        let imp = self.imp();
        let to_assemble = imp.arriving.get().is_some() && imp.kept.borrow().arrival.is_none();
        if imp.reading.borrow().as_ref() == Some(&reading) && !to_assemble {
            return;
        }
        let least = self.least();
        *imp.reading.borrow_mut() = Some(reading);
        if self.least() != least {
            self.queue_resize();
        }
        let size = imp.kept.borrow().size;
        if size.0 > 0 {
            // at the size it had; a new size is drawn when it is known
            self.draw(size);
        }
        self.queue_draw();
    }

    /// Draws the panel into render nodes: as itself, and as its line work too if it is arriving.
    ///
    /// While it arrives both are pictures, made once: a clip that moves over
    /// the nodes themselves has GTK rasterise the curves under it again for
    /// every frame (measured: every other frame late while the charts came).
    fn draw(&self, size: (i32, i32, i32)) {
        let imp = self.imp();
        let (Some(reading), Some(context)) = (imp.reading.borrow().clone(), imp.context.borrow().clone()) else { return };
        let palette = imp.palette.borrow().clone();
        let zoom = imp.zoom.get();
        let (wide, high) = (size.0 as f64 / zoom, size.1 as f64 / zoom);
        let pass = |lines_only: bool| {
            let snapshot = gtk::Snapshot::new();
            let mut ink = Ink::new(&snapshot, &context, &palette);
            ink.lines_only = lines_only;
            ink.live = Some(RefCell::default());
            ink.pixels = zoom * size.2 as f64;
            match &reading {
                Reading::Host(host) => draw::draw_host(&ink, wide, high, host),
                Reading::Fleet(fleet) => fleet::draw_fleet(&ink, wide, high, fleet),
            }
            let live = ink.live.take().map(RefCell::into_inner).unwrap_or_default();
            (ink.marks.take(), ink.opens.take(), live, snapshot.to_node())
        };
        let (marks, opens, live, node) = timed("draw", || pass(false));
        let arrival = imp.arriving.get().zip(node.clone()).and_then(|((_, tempo), node)| {
            let lines = timed("draw-lines", || pass(true).3)?;
            timed("pictures", || Some(Arrival::new(self.picture(node, size)?, self.picture(lines, size)?, &marks, tempo)))
        });
        *imp.kept.borrow_mut() = Kept { size, drawing: node, arrival, live, opens };
        // The specks follow once the main loop is idle: this can be called
        // while GTK is drawing, which is no time to add widgets.
        let wing = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(wing) = wing.upgrade() {
                wing.place_specks();
            }
        });
    }

    /// A drawing of this size as one picture, of as many pixels as it has on the screen.
    fn picture(&self, drawing: gsk::RenderNode, size: (i32, i32, i32)) -> Option<gsk::RenderNode> {
        let Some(renderer) = self.native().and_then(|native| native.renderer()) else { return Some(drawing) };
        let (wide, high, scale, zoom) = (size.0 as f32, size.1 as f32, size.2 as f32, self.imp().zoom.get() as f32);
        let snapshot = gtk::Snapshot::new();
        snapshot.scale(zoom * scale, zoom * scale);
        snapshot.append_node(&drawing);
        let picture = renderer.render_texture(snapshot.to_node()?, Some(&graphene::Rect::new(0.0, 0.0, wide * scale, high * scale)));
        Some(gsk::TextureNode::new(&picture, &graphene::Rect::new(0.0, 0.0, wide / zoom, high / zoom)).upcast())
    }

    /// The marks that live: a speck each, standing where the drawing put it.
    fn place_specks(&self) {
        let imp = self.imp();
        let (Some(over), Some(context)) = (imp.over.borrow().clone(), imp.context.borrow().clone()) else { return };
        let palette = imp.palette.borrow().clone();
        let live = imp.kept.borrow().live.clone();
        let (zoom, scale) = (imp.zoom.get(), self.scale_factor() as f64);
        let mut specks = imp.specks.borrow_mut();
        while specks.len() > live.len() {
            if let Some(speck) = specks.pop() {
                over.remove(&speck);
            }
        }
        for (place, what) in live.iter().enumerate() {
            let (x, y, size) = Speck::middle(what);
            let corner = |middle: f64| ((middle - size / 2.0) * zoom * scale).round() / scale; // on a pixel
            if place == specks.len() {
                let speck = Speck::new(&palette, &context, zoom);
                over.put(&speck, corner(x), corner(y));
                specks.push(speck);
            } else {
                over.move_(&specks[place], corner(x), corner(y));
            }
            specks[place].set(what);
        }
        drop(specks);
        self.show_specks();
    }

    /// Milliseconds into this opening's arrival (negative before it starts), or None outside one.
    fn since(&self) -> Option<f64> {
        self.imp().arriving.get().map(|(start, _)| {
            let now = Instant::now();
            let ahead = start.saturating_duration_since(now);
            (now.saturating_duration_since(start).as_secs_f64() - ahead.as_secs_f64()) * 1000.0
        })
    }

    /// Lets each speck be seen once the part it stands on is there.
    fn show_specks(&self) {
        let since = self.since();
        let kept = self.imp().kept.borrow();
        for (speck, what) in self.imp().specks.borrow().iter().zip(&kept.live) {
            let (x, y, _) = Speck::middle(what);
            speck.set_there(since.is_none_or(|since| kept.arrival.as_ref().is_some_and(|arrival| arrival.there(x, y, since))));
        }
    }

    fn paint(&self, snapshot: &gtk::Snapshot) {
        let imp = self.imp();
        let size = (self.width(), self.height(), self.scale_factor());
        if size.0 <= 0 || size.1 <= 0 {
            return;
        }
        if imp.kept.borrow().size != size {
            self.draw(size);
        }
        let kept = imp.kept.borrow();
        let zoom = imp.zoom.get();
        snapshot.save();
        snapshot.scale(zoom as f32, zoom as f32);
        match (&kept.arrival, self.since()) {
            (Some(arrival), Some(since)) => arrival.paint(snapshot, since),
            _ => {
                if let Some(drawing) = &kept.drawing {
                    snapshot.append_node(drawing);
                }
            }
        }
        if let (Some(open), Some(context)) = (self.under_pointer(), imp.context.borrow().as_ref()) {
            let palette = imp.palette.borrow();
            let mut ink = Ink::new(snapshot, context, &palette);
            ink.pixels = zoom * size.2 as f64;
            let pointer = imp.pointer.borrow();
            let strong = [&pointer.down, &pointer.chosen].into_iter().flatten().any(|pressed| *pressed == place(&open));
            answer(&ink, &open, size.0 as f64 / zoom, strong);
        }
        snapshot.restore();
    }

    /// The board is opening: `delay` ms from now, when this wing's strip
    /// stands, its parts begin to take their turns, at this tempo.
    fn shown(&self, delay: f64, tempo: f64) {
        let imp = self.imp();
        if let Some(old) = imp.arrival_tick.borrow_mut().take() {
            old.remove();
        }
        imp.arriving.set(Some((Instant::now() + Duration::from_secs_f64(delay.max(0.0) / 1000.0), tempo)));
        imp.kept.borrow_mut().arrival = None; // one that was cut short
        for speck in imp.specks.borrow().iter() {
            speck.set_there(false);
            speck.rest();
        }
        let tick = self.add_tick_callback(|wing, _clock| {
            let imp = wing.imp();
            let since = wing.since();
            if since.is_some_and(|since| since < 0.0) {
                return glib::ControlFlow::Continue; // its frame is still being traced
            }
            let stands = |since: f64| since > 10_000.0 || imp.kept.borrow().arrival.as_ref().is_some_and(|arrival| since >= arrival.done());
            let done = since.is_none_or(stands);
            if done {
                imp.arriving.set(None);
                imp.kept.borrow_mut().arrival = None;
                imp.arrival_tick.borrow_mut().take();
            }
            wing.queue_draw();
            wing.show_specks();
            if done { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        });
        *imp.arrival_tick.borrow_mut() = Some(tick);
    }

    /// Draws it once, unseen, `wide` pixels wide: the first drawing has the GPU's programs and the type's glyphs
    /// made (70 ms and more), which the first opening then does not wait for.
    fn warm(&self, wide: i32) {
        self.imp().arriving.set(Some((Instant::now(), 1.0)));
        timed("warm", || self.draw((wide, self.least(), self.scale_factor())));
        self.hidden();
        *self.imp().kept.borrow_mut() = Kept::default();
    }

    fn hidden(&self) {
        let imp = self.imp();
        if let Some(tick) = imp.arrival_tick.borrow_mut().take() {
            tick.remove();
        }
        imp.arriving.set(None);
        imp.kept.borrow_mut().arrival = None;
        *imp.pointer.borrow_mut() = Pointer::default();
        self.set_cursor(None);
        for speck in imp.specks.borrow().iter() {
            speck.set_lit(true);
        }
    }

    /// Flips the live marks. Nothing else is drawn again.
    fn blink(&self, lit: bool) {
        for speck in self.imp().specks.borrow().iter() {
            speck.set_lit(lit);
        }
    }

    // ---- the pointer -----------------------------------------------------

    /// What a click at this place, in units, would open.
    fn open_at(&self, at: (f64, f64)) -> Option<Open> {
        let inside = |open: &&Open| (open.x..open.x + open.wide).contains(&at.0) && (open.y..open.y + open.high).contains(&at.1);
        self.imp().kept.borrow().opens.iter().find(inside).cloned()
    }

    fn under_pointer(&self) -> Option<Open> {
        let at = self.imp().pointer.borrow().at?;
        self.open_at(at)
    }

    fn follow_pointer(&self) {
        let motion = gtk::EventControllerMotion::new();
        let wing = self.downgrade();
        motion.connect_motion(move |_, x, y| {
            if let Some(wing) = wing.upgrade() {
                wing.pointed(x, y);
            }
        });
        let wing = self.downgrade();
        motion.connect_leave(move |_| {
            if let Some(wing) = wing.upgrade() {
                *wing.imp().pointer.borrow_mut() = Pointer { chosen: wing.imp().pointer.take().chosen, ..Pointer::default() };
                wing.set_cursor(None);
                wing.queue_draw();
            }
        });
        self.add_controller(motion);
        let click = gtk::GestureClick::new();
        let wing = self.downgrade();
        click.connect_pressed(move |gesture, _presses, x, y| {
            if wing.upgrade().is_some_and(|wing| wing.pressed(x, y)) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        let wing = self.downgrade();
        click.connect_released(move |_gesture, _presses, x, y| {
            if let Some(wing) = wing.upgrade() {
                wing.released(x, y);
            }
        });
        self.add_controller(click);
    }

    /// A place on the widget in the drawing's units.
    fn units(&self, x: f64, y: f64) -> (f64, f64) {
        (x / self.imp().zoom.get(), y / self.imp().zoom.get())
    }

    fn pointed(&self, x: f64, y: f64) {
        let before = self.under_pointer();
        self.imp().pointer.borrow_mut().at = Some(self.units(x, y));
        let now = self.under_pointer();
        if now.as_ref().map(place) != before.as_ref().map(place) {
            self.set_cursor_from_name(now.map(|_| "pointer"));
            self.queue_draw();
        }
    }

    /// Returns whether there is something here to press.
    fn pressed(&self, x: f64, y: f64) -> bool {
        let down = self.open_at(self.units(x, y)).map(|open| place(&open));
        let any = down.is_some();
        self.imp().pointer.borrow_mut().down = down;
        self.queue_draw();
        any
    }

    fn released(&self, x: f64, y: f64) {
        let down = self.imp().pointer.borrow_mut().down.take();
        let here = self.open_at(self.units(x, y)).map(|open| place(&open));
        self.queue_draw();
        let Some(chosen) = here.filter(|here| Some(here) == down.as_ref()) else { return };
        // it shows bright for a moment, so the click is seen to have landed, and then it is acted on
        self.imp().pointer.borrow_mut().chosen = Some(chosen.clone());
        let wing = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(CHOSEN_MS), move || {
            wing.imp().pointer.borrow_mut().chosen = None;
            wing.queue_draw();
            let on_open = wing.imp().on_open.borrow().clone();
            if let Some(on_open) = on_open {
                on_open(&chosen.2);
            }
        });
    }
}

/// Shows that the thing under the pointer leads somewhere: outlined, and brighter (`strong`) while it is pressed.
fn answer(ink: &Ink, open: &Open, wide: f64, strong: bool) {
    let Open { x, y, wide: across, high, .. } = *open;
    ink.block(x, y, across, high, "aqua_hi", if strong { 0.34 } else { 0.10 });
    let edge = if strong { 1.0 } else { 0.75 };
    ink.outline(x, y, across, high, "aqua_hi", edge);
    ink.block(x + 1.0, y + 1.0, 1.0, high - 2.0, "aqua_hi", edge);
    if let Some(label) = &open.label {
        // a small unit says what it is, just above itself
        let (box_wide, box_high) = (ink.measure(label, "micro") + 12.0, 17.0);
        let left = (x + across / 2.0 - box_wide / 2.0).max(0.0).min(wide - box_wide);
        let top = y - box_high - 5.0;
        ink.block(left, top, box_wide, box_high, "void", 0.96);
        ink.block(left, top, box_wide, 1.0, "aqua", 0.8);
        ink.block(left, top + box_high - 1.0, box_wide, 1.0, "aqua", 0.8);
        ink.text(left + 6.0, top + 12.0, label, "micro", "text");
    }
}

/// The stylesheet of the wings' frames. What they hold is drawn, not styled.
/// Their margins grow with the size the wings are shown at.
pub fn css(palette: &Palette, opacity: f64, zoom: f64) -> String {
    let (top, side) = ((PADDING_TOP * zoom).round(), (PADDING * zoom).round());
    format!(".telemetry {{ padding: {top}px {side}px {side}px {side}px; {} }}\n", delos::frame_css(palette, opacity))
}

struct Feed {
    host: HostSampler,
    sessions: Sessions,
    fleet: FleetPoller,
    visible: bool,
    last_sample: Instant,
    gpu_running: bool,
    blinking: bool,
    lit: bool,
}

/// The board's two wings and what feeds them: this machine on the left, and
/// on the right who is at work on it and in the fleet.
///
/// Call shown() when the board opens and hidden() when it closes. In between
/// the wings refresh themselves; hidden, only the host's trends are kept going.
#[derive(Clone)]
pub struct Wings {
    /// The wings in their frames.
    pub side: gtk::Box,
    pub far_side: gtk::Box,
    host_wing: Wing,
    fleet_wing: Wing,
    feed: Rc<RefCell<Feed>>,
}

impl Wings {
    /// `on_open` is called with what was clicked in a wing.
    pub fn new(palette: &Palette, on_open: impl Fn(&Target) + 'static) -> Self {
        let on_open: OnOpen = Rc::new(on_open);
        let framed = || {
            let (wing, both) = Wing::new(palette, on_open.clone());
            let frame = gtk::Box::builder().css_classes(["telemetry"]).build();
            frame.append(&both);
            (wing, frame)
        };
        let ((host_wing, side), (fleet_wing, far_side)) = (framed(), framed());
        let wings = Wings {
            side,
            far_side,
            host_wing,
            fleet_wing,
            feed: Rc::new(RefCell::new(Feed {
                host: HostSampler::new(),
                sessions: Sessions::default(),
                fleet: FleetPoller::new(),
                visible: false,
                last_sample: Instant::now(),
                gpu_running: false,
                blinking: false,
                lit: true,
            })),
        };
        wings.read_gpu();
        wings.feed.borrow_mut().host.sample();
        wings.feed.borrow().fleet.poll(); // so that the first opening has something to show
        let ticking = wings.clone();
        glib::timeout_add_seconds_local(1, move || {
            ticking.tick();
            glib::ControlFlow::Continue
        });
        wings
    }

    /// Asks nvidia-smi, without waiting for it.
    fn read_gpu(&self) {
        if self.feed.borrow().gpu_running {
            return;
        }
        let Ok(process) = gio::Subprocess::newv(
            &[std::ffi::OsStr::new("sh"), std::ffi::OsStr::new("-c"), std::ffi::OsStr::new(GPU_QUERY)],
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_SILENCE,
        ) else {
            return;
        };
        self.feed.borrow_mut().gpu_running = true;
        let feed = self.feed.clone();
        process.communicate_utf8_async(None, gio::Cancellable::NONE, move |result| {
            let reply = result.ok().and_then(|(out, _)| out).map(|out| out.to_string()).unwrap_or_default();
            let mut feed = feed.borrow_mut();
            feed.gpu_running = false;
            feed.host.read_gpu(&reply);
        });
    }

    fn refresh(&self) {
        let (host, fleet) = {
            let mut feed = self.feed.borrow_mut();
            let host = feed.host.sample();
            if !feed.visible {
                return;
            }
            let mut fleet = feed.fleet.state();
            fleet.sessions = feed.sessions.read(SESSION_FRESH_SECONDS);
            (host, fleet)
        };
        self.host_wing.set(Reading::Host(Box::new(host)));
        self.fleet_wing.set(Reading::Fleet(Box::new(fleet)));
    }

    /// Every second: read again every other one while the board is up; hidden, only keep the trends going.
    fn tick(&self) {
        let due = {
            let feed = self.feed.borrow();
            feed.last_sample.elapsed().as_secs_f64() >= if feed.visible { 2.0 } else { TREND_SECONDS }
        };
        if due {
            self.feed.borrow_mut().last_sample = Instant::now();
            self.read_gpu();
            if self.feed.borrow().visible {
                self.feed.borrow().fleet.poll();
            }
            self.refresh();
        }
    }

    /// The board is opening; see Wing::shown for the times, and Wing::set_zoom.
    pub fn shown(&self, delay: f64, tempo: f64, zoom: f64) {
        {
            let mut feed = self.feed.borrow_mut();
            feed.visible = true;
            feed.lit = true;
            feed.last_sample = Instant::now();
        }
        self.read_gpu();
        self.feed.borrow().fleet.poll();
        for wing in [&self.host_wing, &self.fleet_wing] {
            wing.set_zoom(zoom);
            wing.shown(delay, tempo);
        }
        self.refresh();
        // the live marks, while the board is up
        if LIVE_MOTION && !std::mem::replace(&mut self.feed.borrow_mut().blinking, true) {
            let blinking = self.clone();
            glib::timeout_add_local(Duration::from_millis(BLINK_MS), move || {
                let lit = {
                    let mut feed = blinking.feed.borrow_mut();
                    if !feed.visible {
                        feed.blinking = false;
                        return glib::ControlFlow::Break;
                    }
                    feed.lit = !feed.lit;
                    feed.lit
                };
                blinking.fleet_wing.blink(lit);
                glib::ControlFlow::Continue
            });
        }
        // again once the fleet has answered and the wings stand, without waiting for the next tick
        let again = self.clone();
        let standing = (delay + ARRIVAL_MS * tempo + 60.0).max(700.0);
        glib::timeout_add_local_once(Duration::from_millis(standing as u64), move || again.refresh());
    }

    /// Gets the wings ready for their first opening. The window they are in has a surface by now.
    pub fn warm(&self, zoom: f64) {
        self.feed.borrow_mut().visible = true; // so that refresh() reads
        self.refresh();
        self.feed.borrow_mut().visible = false;
        for wing in [&self.host_wing, &self.fleet_wing] {
            wing.set_zoom(zoom);
            wing.warm((PANEL_WIDE * zoom) as i32);
        }
    }

    pub fn hidden(&self) {
        self.feed.borrow_mut().visible = false;
        self.host_wing.hidden();
        self.fleet_wing.hidden();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Scene;

    /// What a click does, on a wing that is never shown. Needs a display to make widgets on; passes over without one.
    #[test]
    fn a_click_opens_what_it_was_pressed_on() {
        if gtk::init().is_err() {
            return;
        }
        let scene: Scene = serde_json::from_str(include_str!("../scenes/day.json")).unwrap();
        let opened: Rc<RefCell<Vec<Target>>> = Rc::default();
        let opening = opened.clone();
        let (wing, _over) = Wing::new(&delos::load_palette(), Rc::new(move |target: &Target| opening.borrow_mut().push(target.clone())));
        wing.set_zoom(1.3);
        wing.set(Reading::Fleet(Box::new(scene.fleet)));
        wing.draw((644, 1100, 1));
        let opens = wing.imp().kept.borrow().opens.clone();
        let middle = |open: &Open| ((open.x + open.wide / 2.0) * 1.3, (open.y + open.high / 2.0) * 1.3);
        let wait = || {
            let until = Instant::now() + Duration::from_millis(CHOSEN_MS + 60);
            while Instant::now() < until {
                glib::MainContext::default().iteration(false);
            }
        };

        // the list's first row is the session that waits, the third an andon; both lead somewhere
        let (session, andon) = (&opens[0], opens.iter().find(|open| open.target == Target::Url("https://example.com/gitea/workshop/labyrinth/issues/418".into())).unwrap());
        assert_eq!(session.target, Target::Session(4003));
        for open in [session, andon] {
            let (x, y) = middle(open);
            wing.pointed(x, y);
            assert_eq!(wing.under_pointer().as_ref(), Some(open));
            assert!(wing.pressed(x, y));
            wing.released(x, y);
            assert!(opened.borrow().is_empty()); // not before it has shown
            wait();
            assert_eq!(opened.take(), std::slice::from_ref(&open.target));
        }
        // pressed on one and let go on another, or pressed on nothing: nothing opens
        let ((x, y), (u, v)) = (middle(session), middle(andon));
        wing.pressed(x, y);
        wing.released(u, v);
        assert!(!wing.pressed(5.0, 5.0));
        wing.released(5.0, 5.0);
        wait();
        assert!(opened.borrow().is_empty());
        // a cell in the roster says what it is
        assert!(opens.iter().any(|open| open.label.as_deref() == Some("JUNO #3300  //STEP12 40S")));
    }
}
