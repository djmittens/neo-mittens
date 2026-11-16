//! The telemetry wings: the two panels beside the board, and what keeps them fresh.
//!
//! A Wing is a widget that draws one panel (draw.rs) with the GPU: the panel
//! is turned into render nodes when its data changes, a set for each of its
//! parts, and putting it on screen appends those. Nothing is rasterised on
//! the CPU but what GTK itself does that way (glyphs once, and the masks of
//! the few paths when they change).
//!
//! On opening a wing arrives as the show's screens do: its parts take turns
//! from the top, each as its line work first and then as itself, at its true
//! values. A readout is never animated: nothing runs up to its level.
//!
//! Two things on a wing live (LIVE_MOTION): the mark of a unit at work
//! blinks, and the dial's knob turns to the busiest core with a short settle
//! when that changes. Each is a small widget of its own on top of the wing (a
//! Speck), so that when it moves GTK draws its few pixels again and nothing
//! else. That matters because of the frosted glass: GTK draws a panel's
//! `backdrop-filter` blur itself, over all of what is drawn again, and that
//! costs several milliseconds for a whole wing (measured: a frame that draws
//! a whole wing again takes 10 to 20 ms with the blur and under 4 without).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gio, gsk, pango};

use crate::delos::Palette;
use crate::ink::{Ink, Live, TAU};
use crate::state::{Fleet, Host, TREND_SECONDS};
use crate::telemetry::{FleetPoller, HostSampler, Sessions, GPU_QUERY};
use crate::{delos, draw};

/// Whether the knob turns and the marks blink. Off, the knob jumps and the marks stay lit.
pub const LIVE_MOTION: bool = true;
const KNOB_MS: f64 = 220.0; // how long the knob takes to a new core
const KNOB_REACH: f64 = 60.0; // how far from the hub's middle the knob's widget reaches
const BLINK_MS: u64 = 550; // the live mark: on, off, about once a second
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

#[derive(Clone, PartialEq)]
pub enum Reading {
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
        pub lit: Cell<bool>,                         // a mark's blink: on or off
        pub there: Cell<bool>,                       // its part of the wing has arrived
        pub turn: Cell<Option<(f64, f64, Instant)>>, // a knob turning: from, to, since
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
                Some(Live::Mark { size, .. }) => size.ceil() as i32,
                Some(Live::Knob { .. }) => (KNOB_REACH * 2.0) as i32,
                None => 0,
            };
            (size, size, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let (Some(context), palette) = (self.context.borrow().clone(), self.palette.borrow()) else { return };
            if !self.there.get() {
                return;
            }
            let ink = Ink::new(snapshot, &context, &palette);
            match self.what.borrow().as_ref() {
                Some(Live::Mark { size, colour, .. }) if self.lit.get() => ink.block(0.0, 0.0, *size, *size, colour, 1.0),
                Some(Live::Knob { angle, .. }) => ink.knob(KNOB_REACH, KNOB_REACH, self.obj().angle().unwrap_or(*angle)),
                _ => {}
            }
        }
    }
}

glib::wrapper! {
    pub struct Speck(ObjectSubclass<speck::Speck>) @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Speck {
    fn new(palette: &Palette, context: &pango::Context) -> Self {
        let speck: Speck = glib::Object::builder().property("can-target", false).build();
        *speck.imp().palette.borrow_mut() = palette.clone();
        *speck.imp().context.borrow_mut() = Some(context.clone());
        speck.imp().lit.set(true);
        speck.imp().there.set(true);
        speck
    }

    /// Where on the wing its top-left corner goes.
    fn place(what: &Live) -> (f64, f64) {
        match what {
            Live::Mark { x, y, .. } => (*x, *y),
            Live::Knob { cx, cy, .. } => (cx - KNOB_REACH, cy - KNOB_REACH),
        }
    }

    /// Where a knob points at this moment.
    fn angle(&self) -> Option<f64> {
        match (self.imp().turn.get(), self.imp().what.borrow().as_ref()) {
            (Some((from, to, since)), _) => {
                let along = (since.elapsed().as_secs_f64() * 1000.0 / KNOB_MS).min(1.0);
                Some(from + (to - from) * (1.0 - (1.0 - along).powi(3))) // quick away, settling in
            }
            (None, Some(Live::Knob { angle, .. })) => Some(*angle),
            _ => None,
        }
    }

    /// Hands the speck what it is now. A knob that is up to be seen turns to its new spoke, the short way round.
    fn set(&self, what: &Live, moving: bool) {
        let imp = self.imp();
        if imp.what.borrow().as_ref() == Some(what) {
            return;
        }
        let before = self.angle();
        let resized = match (imp.what.borrow().as_ref(), what) {
            (Some(Live::Mark { size: old, .. }), Live::Mark { size: new, .. }) => old != new,
            (Some(Live::Knob { .. }), Live::Knob { .. }) => false,
            _ => true,
        };
        *imp.what.borrow_mut() = Some(what.clone());
        if resized {
            self.queue_resize();
        }
        if let (Live::Knob { angle, .. }, Some(from), true) = (what, before, moving && LIVE_MOTION && self.is_mapped()) {
            let mut travel = (angle - from).rem_euclid(TAU);
            if travel > TAU / 2.0 {
                travel -= TAU;
            }
            if travel.abs() > 1e-6 {
                imp.turn.set(Some((from, from + travel, Instant::now())));
                if imp.tick.borrow().is_none() {
                    let tick = self.add_tick_callback(|speck, _clock| {
                        let imp = speck.imp();
                        speck.queue_draw();
                        match imp.turn.get() {
                            Some((_, _, since)) if since.elapsed().as_secs_f64() * 1000.0 < KNOB_MS => glib::ControlFlow::Continue,
                            _ => {
                                imp.turn.set(None);
                                imp.tick.borrow_mut().take();
                                glib::ControlFlow::Break
                            }
                        }
                    });
                    *imp.tick.borrow_mut() = Some(tick);
                }
                return;
            }
        }
        imp.turn.set(None);
        self.queue_draw();
    }

    fn set_there(&self, there: bool) {
        if self.imp().there.replace(there) != there {
            self.queue_draw();
        }
    }

    fn set_lit(&self, lit: bool) {
        let is_mark = matches!(self.imp().what.borrow().as_ref(), Some(Live::Mark { .. }));
        if self.imp().lit.replace(lit) != lit && is_mark {
            self.queue_draw();
        }
    }
}

// ---- a wing ---------------------------------------------------------------------

/// A panel as last drawn.
#[derive(Default)]
struct Kept {
    size: (i32, i32, i32),                       // width, height, scale it was drawn for
    bands: Vec<f64>,                             // where its parts end, top to bottom
    parts: Vec<Option<gsk::RenderNode>>,         // each part as itself
    lines: Option<Vec<Option<gsk::RenderNode>>>, // each part as its line work, while the panel arrives
    live: Vec<Live>,
}

/// Divides a drawn panel into its parts: each mark goes to the part its middle falls in.
/// The parts are then put on screen one by one with nothing to clip.
fn split(node: Option<gsk::RenderNode>, bands: &[f64]) -> Vec<Option<gsk::RenderNode>> {
    let mut parts: Vec<Vec<gsk::RenderNode>> = vec![Vec::new(); bands.len().max(1)];
    let place = |mark: &gsk::RenderNode| {
        let bounds = mark.bounds();
        let middle = (bounds.y() + bounds.height() / 2.0) as f64;
        bands.iter().position(|bottom| middle < *bottom).unwrap_or(bands.len().saturating_sub(1))
    };
    if let Some(node) = node {
        match node.downcast_ref::<gsk::ContainerNode>() {
            Some(marks) => (0..marks.n_children()).map(|at| marks.child(at)).for_each(|mark| parts[place(&mark)].push(mark)),
            None => parts[place(&node)].push(node),
        }
    }
    parts.into_iter().map(|marks| (!marks.is_empty()).then(|| gsk::ContainerNode::new(&marks).upcast())).collect()
}

/// This opening's arrival.
#[derive(Clone, Copy)]
struct Arrival {
    start: Instant,
    step: f64,
    fill: f64,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Wing {
        pub palette: RefCell<Palette>,
        pub context: RefCell<Option<pango::Context>>,
        pub reading: RefCell<Option<Reading>>,
        pub(super) kept: RefCell<Kept>,
        pub(super) arrival: Cell<Option<Arrival>>,
        pub arrival_tick: RefCell<Option<gtk::TickCallbackId>>,
        pub shown_parts: RefCell<Vec<u8>>,
        pub specks: RefCell<Vec<Speck>>,
        pub over: RefCell<Option<gtk::Fixed>>, // where the specks stand, over the wing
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
    /// A wing, and the layer over it on which its specks stand.
    pub fn new(palette: &Palette) -> (Self, gtk::Overlay) {
        let wing: Wing = glib::Object::builder().property("hexpand", true).property("vexpand", true).build();
        *wing.imp().palette.borrow_mut() = palette.clone();
        *wing.imp().context.borrow_mut() = Some(crate::ink::type_context(&wing));
        let over = gtk::Fixed::builder().can_target(false).build();
        let both = gtk::Overlay::builder().child(&wing).hexpand(true).vexpand(true).build();
        both.add_overlay(&over);
        *wing.imp().over.borrow_mut() = Some(over);
        (wing, both)
    }

    /// The least height the panel needs for what it has to show.
    fn least(&self) -> i32 {
        match self.imp().reading.borrow().as_ref() {
            Some(Reading::Host(host)) => draw::host_height(host) as i32,
            Some(Reading::Fleet(fleet)) => draw::fleet_height(fleet) as i32,
            None => 0,
        }
    }

    /// Hands the wing what it shows. It is drawn again only if that changed.
    pub fn set(&self, reading: Reading) {
        let imp = self.imp();
        let arriving = imp.arrival.get().is_some();
        if imp.reading.borrow().as_ref() == Some(&reading) && !(arriving && imp.kept.borrow().lines.is_none()) {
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
            self.draw(size, arriving);
        }
        self.queue_draw();
    }

    /// Draws the panel into render nodes: as itself, and as its line work if it is arriving.
    fn draw(&self, size: (i32, i32, i32), with_lines: bool) {
        let imp = self.imp();
        let (Some(reading), Some(context)) = (imp.reading.borrow().clone(), imp.context.borrow().clone()) else { return };
        let palette = imp.palette.borrow().clone();
        let (wide, high) = (size.0 as f64, size.1 as f64);
        let pass = |lines_only: bool| {
            let snapshot = gtk::Snapshot::new();
            let mut ink = Ink::new(&snapshot, &context, &palette);
            ink.lines_only = lines_only;
            ink.live = Some(RefCell::default());
            let bands = match &reading {
                Reading::Host(host) => draw::draw_host(&ink, wide, high, host),
                Reading::Fleet(fleet) => draw::draw_fleet(&ink, wide, high, fleet, true),
            };
            let live = ink.live.take().map(RefCell::into_inner).unwrap_or_default();
            (snapshot.to_node(), bands, live)
        };
        let (node, bands, live) = timed("draw", || pass(false));
        let parts = split(node, &bands);
        let lines = with_lines.then(|| timed("draw-lines", || split(pass(true).0, &bands)));
        *imp.kept.borrow_mut() = Kept { size, bands, parts, lines, live };
        // The specks follow once the main loop is idle: this can be called
        // while GTK is drawing, which is no time to add widgets.
        let wing = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(wing) = wing.upgrade() {
                wing.place_specks();
            }
        });
    }

    /// The marks that live: a speck each, standing where the drawing put it.
    fn place_specks(&self) {
        let imp = self.imp();
        let (Some(over), Some(context)) = (imp.over.borrow().clone(), imp.context.borrow().clone()) else { return };
        let palette = imp.palette.borrow().clone();
        let live = imp.kept.borrow().live.clone();
        let mut specks = imp.specks.borrow_mut();
        while specks.len() > live.len() {
            if let Some(speck) = specks.pop() {
                over.remove(&speck);
            }
        }
        for (place, what) in live.iter().enumerate() {
            let (x, y) = Speck::place(what);
            if place == specks.len() {
                let speck = Speck::new(&palette, &context);
                over.put(&speck, x, y);
                specks.push(speck);
            } else {
                over.move_(&specks[place], x, y);
            }
            specks[place].set(what, imp.arrival.get().is_none());
        }
        drop(specks);
        self.show_specks();
    }

    /// Milliseconds into this opening's arrival (negative before it starts), or None outside one.
    fn since(&self) -> Option<f64> {
        self.imp().arrival.get().map(|arrival| {
            let now = Instant::now();
            if now >= arrival.start {
                now.duration_since(arrival.start).as_secs_f64() * 1000.0
            } else {
                -arrival.start.duration_since(now).as_secs_f64() * 1000.0
            }
        })
    }

    /// What each part is at `since` ms into an arrival: 0 not there, 1 its line work, 2 itself.
    fn parts(&self, since: Option<f64>) -> Vec<u8> {
        let kept = self.imp().kept.borrow();
        let Some((since, arrival)) = since.zip(self.imp().arrival.get()) else { return vec![2; kept.bands.len()] };
        let have_lines = kept.lines.is_some();
        (0..kept.bands.len())
            .map(|index| {
                let age = since - index as f64 * arrival.step;
                if age >= arrival.fill || (!have_lines && age >= 0.0) {
                    2
                } else if age >= 0.0 {
                    1
                } else {
                    0
                }
            })
            .collect()
    }

    /// Lets each speck be seen once the part it stands on is itself.
    fn show_specks(&self) {
        let parts = self.parts(self.since());
        let kept = self.imp().kept.borrow();
        for (speck, what) in self.imp().specks.borrow().iter().zip(&kept.live) {
            let y = match what {
                Live::Mark { y, .. } => *y,
                Live::Knob { cy, .. } => *cy,
            };
            let part = kept.bands.iter().position(|bottom| y < *bottom).unwrap_or(0);
            speck.set_there(parts.get(part).is_none_or(|part| *part == 2));
        }
    }

    fn paint(&self, snapshot: &gtk::Snapshot) {
        let imp = self.imp();
        let size = (self.width(), self.height(), self.scale_factor());
        if size.0 <= 0 || size.1 <= 0 {
            return;
        }
        if imp.kept.borrow().size != size {
            self.draw(size, imp.arrival.get().is_some());
        }
        let parts = self.parts(self.since());
        let kept = imp.kept.borrow();
        for (index, part) in parts.iter().enumerate() {
            let marks = match part {
                2 => kept.parts.get(index),
                1 => kept.lines.as_ref().and_then(|lines| lines.get(index)),
                _ => None,
            };
            if let Some(Some(marks)) = marks {
                snapshot.append_node(marks);
            }
        }
    }

    /// The board is opening: `delay` ms from now, when this wing's frame
    /// stands, its parts take turns from the top, `step` ms apart, each as its
    /// line work first and `fill` ms later as itself.
    pub fn shown(&self, delay: f64, step: f64, fill: f64) {
        let imp = self.imp();
        if let Some(old) = imp.arrival_tick.borrow_mut().take() {
            old.remove();
        }
        if step <= 0.0 {
            imp.arrival.set(None);
            self.show_specks();
            return;
        }
        imp.arrival.set(Some(Arrival { start: Instant::now() + Duration::from_secs_f64(delay.max(0.0) / 1000.0), step, fill }));
        imp.shown_parts.borrow_mut().clear();
        self.show_specks();
        let tick = self.add_tick_callback(|wing, _clock| {
            let imp = wing.imp();
            let since = wing.since();
            let parts = wing.parts(since);
            let done = since.is_none_or(|since| since > 5000.0) || (!parts.is_empty() && parts.iter().all(|part| *part == 2));
            if *imp.shown_parts.borrow() != parts {
                *imp.shown_parts.borrow_mut() = parts;
                wing.queue_draw();
                wing.show_specks();
            }
            if done {
                // it is all there: the line work is not needed again
                imp.arrival.set(None);
                imp.kept.borrow_mut().lines = None;
                imp.arrival_tick.borrow_mut().take();
                wing.show_specks();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
        *imp.arrival_tick.borrow_mut() = Some(tick);
    }

    pub fn hidden(&self) {
        let imp = self.imp();
        imp.arrival.set(None);
        imp.kept.borrow_mut().lines = None;
        for speck in imp.specks.borrow().iter() {
            speck.imp().turn.set(None);
            speck.set_lit(true);
        }
    }

    /// Flips the live marks. Nothing else is drawn again.
    fn blink(&self, lit: bool) {
        for speck in self.imp().specks.borrow().iter() {
            speck.set_lit(lit);
        }
    }
}

/// The stylesheet of the wings' frames. What they hold is drawn, not styled.
pub fn css(palette: &Palette, opacity: f64) -> String {
    format!(".telemetry, .telemetry-far {{ padding: 20px 22px 22px 22px; {} }}\n", delos::frame_css(palette, opacity))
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
    /// The wings in their frames: each box carries its frame's style class.
    pub side: gtk::Box,
    pub far_side: gtk::Box,
    host_wing: Wing,
    fleet_wing: Wing,
    feed: Rc<RefCell<Feed>>,
}

impl Wings {
    pub fn new(palette: &Palette) -> Self {
        let framed = |name: &str| {
            let (wing, both) = Wing::new(palette);
            let frame = gtk::Box::builder().css_classes([name]).build();
            frame.append(&both);
            (wing, frame)
        };
        let ((host_wing, side), (fleet_wing, far_side)) = (framed("telemetry"), framed("telemetry-far"));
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

    /// The board is opening; see Wing::shown for the times.
    pub fn shown(&self, delay: f64, step: f64, fill: f64) {
        {
            let mut feed = self.feed.borrow_mut();
            feed.visible = true;
            feed.lit = true;
            feed.last_sample = Instant::now();
        }
        self.read_gpu();
        self.feed.borrow().fleet.poll();
        self.host_wing.shown(delay, step, fill);
        self.fleet_wing.shown(delay, step, fill);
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
        // again once the fleet has answered, without waiting for the next tick
        let again = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(700), move || again.refresh());
    }

    pub fn hidden(&self) {
        self.feed.borrow_mut().visible = false;
        self.host_wing.hidden();
        self.fleet_wing.hidden();
    }
}
