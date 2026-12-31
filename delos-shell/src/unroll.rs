//! A box that brings what it holds on screen top first, and takes it off the same way.
//!
//! A Delos panel is not zoomed, faded or grown out of its middle: any of those
//! reads as depth, and the show's screens are flat (the delos repository's
//! DESIGN.md, section 7). Its top strip stands first, at its place and its
//! size, and the rest unrolls from under it, a bright line riding the edge as
//! it goes. Closing rolls it back up to the strip. Only a clip moves: what the
//! box holds is laid out once, drawn once, and never scaled, so a frame of this
//! costs next to nothing.

use std::cell::{Cell, RefCell};

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene};

/// The side of the board a panel stands on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Left,
    Right,
}

/// What a box does, in milliseconds.
#[derive(Clone, Copy, Debug)]
pub enum Motion {
    /// The strip stands alone for `hold`, then the rest unrolls from under it.
    Open { hold: f64, unroll: f64 },
    /// Rolls up to the strip and stays there.
    Close { roll: f64 },
    /// For a panel that belongs to the one beside it: its strip grows sideways
    /// out of that one, its outline is traced down from the strip's two ends,
    /// and then it is all there.
    Emerge { side: Side, delay: f64, grow: f64, trace: f64 },
    /// What it holds goes at once; the strip draws back in.
    Retract { side: Side, ms: f64 },
}

type Place = (f64, f64, f64, f64); // x, y, wide, high

/// What of the box is let through.
#[derive(Clone, Debug, Default, PartialEq)]
enum Seen {
    #[default]
    All,
    /// So much from the top.
    Top(f64),
    /// These places, and the bright ends of what is being traced.
    Pieces(Vec<Place>, Vec<Place>),
}

impl Motion {
    /// What is let through `since` ms into the motion, and whether it is over. `bar` is the strip's height.
    fn at(&self, since: f64, wide: f64, high: f64, bar: f64) -> (Seen, bool) {
        let bar = bar.min(high);
        let strip = |side: Side, reach: f64| ((if side == Side::Left { wide - reach } else { 0.0 }), 0.0, reach, bar);
        match *self {
            _ if high <= 0.0 => (Seen::Top(0.0), false), // not laid out yet
            Motion::Open { hold, .. } if since < hold => (Seen::Top(bar), false),
            Motion::Open { hold, unroll } => {
                let part = (since - hold) / unroll;
                if part >= 1.0 {
                    return (Seen::All, true);
                }
                (Seen::Top((bar + (high - bar) * (1.0 - (1.0 - part).powi(3))).round()), false) // fast at first, then settling
            }
            Motion::Close { roll } if since >= roll => (Seen::Top(bar), true),
            Motion::Close { roll } => (Seen::Top((bar + (high - bar) * (1.0 - since / roll)).round()), false),
            Motion::Emerge { delay, .. } if since < delay => (Seen::Top(0.0), false),
            Motion::Emerge { side, delay, grow, .. } if since < delay + grow => {
                let reach = (wide * (1.0 - (1.0 - (since - delay) / grow).powi(2))).round();
                let head = if side == Side::Left { wide - reach } else { reach - 1.0 };
                (Seen::Pieces(vec![strip(side, reach)], vec![(head, 0.0, 1.0, bar)]), false)
            }
            Motion::Emerge { delay, grow, trace, .. } => {
                let part = (since - delay - grow) / trace;
                if part >= 1.0 {
                    return (Seen::All, true);
                }
                let down = ((high - bar) * (1.0 - (1.0 - part).powi(2))).round(); // its two sides, traced down from the strip
                let sides = [0.0, wide - 2.0];
                let mut pieces = vec![(0.0, 0.0, wide, bar)];
                pieces.extend(sides.map(|x| (x, bar, 2.0, down)));
                (Seen::Pieces(pieces, sides.map(|x| (x, bar + down - 2.0, 2.0, 2.0)).to_vec()), false)
            }
            Motion::Retract { ms, .. } if since >= ms => (Seen::Top(0.0), true),
            Motion::Retract { side, ms } => (Seen::Pieces(vec![strip(side, (wide * (1.0 - since / ms)).round())], Vec::new()), false),
        }
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Unroll {
        pub bar: Cell<f64>,
        pub line: Cell<Option<gdk::RGBA>>,
        pub(super) seen: RefCell<Seen>,
        pub motion: Cell<Option<Motion>>,
        pub began: Cell<Option<i64>>, // on the frame clock, in microseconds
        pub tick: RefCell<Option<gtk::TickCallbackId>>,
        pub warm: Cell<bool>, // the next picture also holds all of the child, all but unseen
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Unroll {
        const NAME: &'static str = "DelosUnroll";
        type Type = super::Unroll;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for Unroll {}
    impl BoxImpl for Unroll {}

    impl WidgetImpl for Unroll {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let Some(child) = widget.first_child() else { return };
            let rect = |(x, y, wide, high): Place| graphene::Rect::new(x as f32, y as f32, wide as f32, high as f32);
            let through = |place: Place| {
                if place.2 > 0.0 && place.3 > 0.0 {
                    snapshot.push_clip(&rect(place));
                    widget.snapshot_child(&child, snapshot);
                    snapshot.pop();
                }
            };
            let bright = |place: Place| {
                if let Some(line) = self.line.get() {
                    snapshot.append_color(&line, &rect(place));
                }
            };
            if self.warm.take() {
                // Once an opening, while only the strip stands: everything is
                // drawn at a 250th of its strength, so that its glyphs and icons
                // are on the GPU by the time the edge reaches them. Otherwise
                // they are loaded as they are unrolled and frames are dropped
                // (measured: one in three).
                snapshot.push_opacity(0.004);
                widget.snapshot_child(&child, snapshot);
                snapshot.pop();
            }
            let (wide, high) = (widget.width() as f64, widget.height() as f64);
            match &*self.seen.borrow() {
                Seen::All => widget.snapshot_child(&child, snapshot),
                Seen::Top(shown) if *shown <= 0.0 => {}
                Seen::Top(shown) => {
                    through((0.0, 0.0, wide, *shown));
                    if *shown < high {
                        bright((0.0, shown - 1.0, wide, 1.0)); // the edge it is unrolling at
                    }
                }
                Seen::Pieces(pieces, ends) => {
                    pieces.iter().copied().for_each(through);
                    ends.iter().copied().for_each(bright);
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct Unroll(ObjectSubclass<imp::Unroll>) @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Unroll {
    /// `line`: the colour of the edge; `bar`: the height of the strip that stands first.
    pub fn new(child: &impl IsA<gtk::Widget>, line: gdk::RGBA, bar: f64) -> Self {
        let unroll: Unroll = glib::Object::new();
        unroll.append(child);
        unroll.imp().line.set(Some(line));
        unroll.imp().bar.set(bar);
        unroll
    }

    /// Begins a motion, in place of whatever was going on.
    pub fn run(&self, motion: Motion) {
        let imp = self.imp();
        imp.warm.set(matches!(motion, Motion::Open { .. } | Motion::Emerge { .. }));
        imp.motion.set(Some(motion));
        imp.began.set(None);
        self.put(motion, 0.0);
        self.queue_draw();
        if imp.tick.borrow().is_some() {
            return;
        }
        let tick = self.add_tick_callback(|unroll, clock| {
            let imp = unroll.imp();
            let now = clock.frame_time();
            let began = imp.began.get().unwrap_or(now);
            imp.began.set(Some(began));
            if imp.motion.get().is_some_and(|motion| !unroll.put(motion, (now - began) as f64 / 1000.0)) {
                return glib::ControlFlow::Continue;
            }
            imp.motion.set(None);
            imp.tick.borrow_mut().take();
            glib::ControlFlow::Break
        });
        *imp.tick.borrow_mut() = Some(tick);
    }

    /// Shows what the motion lets through at this moment. Returns whether it is over.
    fn put(&self, motion: Motion, since: f64) -> bool {
        let (seen, over) = motion.at(since, self.width() as f64, self.height() as f64, self.imp().bar.get());
        if *self.imp().seen.borrow() != seen {
            *self.imp().seen.borrow_mut() = seen;
            self.queue_draw();
        }
        over
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strip_stands_first_and_last() {
        let open = Motion::Open { hold: 20.0, unroll: 100.0 };
        assert_eq!(open.at(0.0, 500.0, 800.0, 82.0), (Seen::Top(82.0), false));
        assert_eq!(open.at(120.0, 500.0, 800.0, 82.0), (Seen::All, true));
        assert_eq!(Motion::Close { roll: 80.0 }.at(80.0, 500.0, 800.0, 82.0), (Seen::Top(82.0), true));
        // a panel on the left grows out of its own right edge, towards the left
        let emerge = Motion::Emerge { side: Side::Left, delay: 30.0, grow: 60.0, trace: 60.0 };
        assert_eq!(emerge.at(60.0, 400.0, 800.0, 82.0), (Seen::Pieces(vec![(100.0, 0.0, 300.0, 82.0)], vec![(100.0, 0.0, 1.0, 82.0)]), false));
        assert_eq!(emerge.at(150.0, 400.0, 800.0, 82.0), (Seen::All, true));
    }
}
