//! How a panel arrives: the way the show builds a screen, in a chain, never all at once and never as a curtain.
//!
//! The name comes first, then each instrument in its turn, each as its line
//! work before it is itself, and whatever is a line (a trace, a row of text)
//! drawn on from where it starts: the identity; the vitals one after another;
//! the dial swept round from the top like a hand going round a clock; the
//! columns; each monitor's frame and then its trace drawn across; what waits,
//! a chip and then its lines written out; the units hung in turn; the cluster
//! drawn across and its readings after it. Values are never animated: what
//! arrives is the finished drawing, let through in this order.
//!
//! Nothing is drawn again for it: a frame puts up the finished drawing and its
//! line work, each clipped to the parts that are due.

use gtk::prelude::*;
use gtk::{gdk, graphene, gsk};

/// What a part of a panel is, which decides how it arrives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Identity,
    Vital,
    /// A hairline, a heading, a chip: there with what it belongs to.
    Plain,
    Dial,
    Scale,
    Column,
    List,
    Chart,
    Card,
    Tile,
    Line,
    Comb,
    Service,
}

/// Where a part of a panel was drawn.
#[derive(Clone, Debug)]
pub struct Mark {
    pub part: Part,
    pub x: f64,
    pub y: f64,
    pub wide: f64,
    pub high: f64,
}

/// How a part's box opens.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Whole,
    Right,
    /// Round its middle, clockwise from the top.
    Round,
}

/// From when to when something is drawn on; the two are equal where it simply appears.
type Stage = (f64, f64);

/// When a part arrives, in milliseconds from the panel's start.
#[derive(Clone, Debug)]
struct Step {
    mark: Mark,
    way: Way,
    lines: Option<Stage>,
    full: Stage,
    start: f64,
    end: f64,
}

/// When each part of a panel arrives, worked out from where its parts were drawn. `tempo` stretches the times.
fn schedule(marks: &[Mark], tempo: f64) -> Vec<Step> {
    let mut clock = 0.0;
    let at = |time: f64| (time, time);
    marks
        .iter()
        .map(|mark| {
            let now = clock;
            let (way, lines, full, takes) = match mark.part {
                Part::Identity => {
                    clock = 0.0;
                    (Way::Whole, Some(at(0.0)), at(24.0), 44.0)
                }
                Part::Vital => (Way::Whole, None, at(now), 16.0),
                Part::Plain => (Way::Whole, None, at(now), 0.0),
                Part::Dial => (Way::Round, Some((now, now + 130.0)), (now + 26.0, now + 156.0), 60.0),
                Part::Scale => (Way::Whole, Some(at(now)), at(now + 24.0), 0.0),
                Part::Column => (Way::Whole, Some(at(now)), at(now + 30.0), 18.0),
                Part::List => (Way::Whole, None, at(now + 30.0), 0.0),
                Part::Chart => (Way::Right, Some((now, now + 90.0)), (now + 22.0, now + 112.0), 0.0),
                Part::Card => (Way::Whole, Some(at(now + 30.0)), at(now + 112.0), 45.0),
                Part::Tile => (Way::Whole, Some(at(now)), at(now + 24.0), 7.0),
                Part::Line => (Way::Right, None, (now + 6.0, now + 56.0), 10.0),
                Part::Comb => (Way::Right, Some((now, now + 80.0)), (now + 26.0, now + 106.0), 50.0),
                Part::Service => (Way::Whole, Some(at(now)), at(now + 24.0), 18.0),
            };
            clock += takes;
            let paced = |stage: Stage| (stage.0 * tempo, stage.1 * tempo);
            let (lines, full) = (lines.map(paced), paced(full));
            let start = lines.map_or(full.0, |lines| lines.0.min(full.0));
            Step { mark: mark.clone(), way, lines, full, start, end: full.1.max(lines.map_or(0.0, |lines| lines.1)) }
        })
        .collect()
}

/// How much of a stage is over, from 0 to 1: quick at first, then settling.
fn reached(stage: Stage, since: f64) -> f64 {
    if stage.0 == stage.1 {
        return if since >= stage.0 { 1.0 } else { 0.0 };
    }
    let part = ((since - stage.0) / (stage.1 - stage.0)).clamp(0.0, 1.0);
    1.0 - (1.0 - part).powi(2)
}

fn rect(x: f64, y: f64, wide: f64, high: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, wide as f32, high as f32)
}

/// A panel on its way in.
pub struct Arrival {
    full: gsk::RenderNode,
    lines: gsk::RenderNode, // its line work alone
    steps: Vec<Step>,
}

impl Arrival {
    /// Of a panel as drawn, its line work, and where its parts are (Ink's marks).
    pub fn new(full: gsk::RenderNode, lines: gsk::RenderNode, marks: &[Mark], tempo: f64) -> Self {
        Arrival { full, lines, steps: schedule(marks, tempo) }
    }

    /// When the last part is there.
    pub fn done(&self) -> f64 {
        self.steps.iter().map(|step| step.end).fold(0.0, f64::max)
    }

    /// Whether everything at this place is there, `since` ms into the arrival.
    pub fn there(&self, x: f64, y: f64, since: f64) -> bool {
        let holds = |mark: &Mark| (mark.x..=mark.x + mark.wide).contains(&x) && (mark.y..=mark.y + mark.high).contains(&y);
        self.steps.iter().filter(|step| holds(&step.mark)).all(|step| since >= step.end)
    }

    /// Puts up what there is of the panel `since` ms into its arrival.
    pub fn paint(&self, snapshot: &gtk::Snapshot, since: f64) {
        // Everything above the highest part that is still arriving is simply
        // there: one piece, however many parts it holds. Only what is in motion,
        // and what stands beside it, is put together part by part.
        let settled = self.steps.iter().filter(|step| since < step.end).map(|step| step.mark.y).fold(f64::INFINITY, f64::min);
        if settled.is_infinite() {
            snapshot.append_node(&self.full);
            return;
        }
        let through = |place: graphene::Rect| {
            snapshot.push_clip(&place);
            snapshot.append_node(&self.full);
            snapshot.pop();
        };
        if settled > 0.0 {
            through(rect(0.0, 0.0, 1e5, settled));
        }
        for step in self.steps.iter().filter(|step| since >= step.start) {
            let Mark { x, y, wide, high, .. } = step.mark;
            if since >= step.end {
                if y + high > settled {
                    let top = y.max(settled); // the part of it under that line
                    through(rect(x, top, wide, y + high - top));
                }
                continue;
            }
            let there = reached(step.full, since);
            // the line work runs ahead of the part itself and gives way to it
            let ahead = step.lines.map_or(0.0, |stage| reached(stage, since)).max(there);
            if there > 0.0 {
                piece(snapshot, &self.full, step, 0.0, there);
            }
            if ahead > there {
                piece(snapshot, &self.lines, step, there, ahead);
            }
        }
    }
}

/// A part of a drawing, let through from `begin` to `end` of the way its box opens.
fn piece(snapshot: &gtk::Snapshot, drawing: &gsk::RenderNode, step: &Step, begin: f64, end: f64) {
    let Mark { x, y, wide, high, .. } = step.mark;
    let place = rect(x, y, wide, high);
    match step.way {
        Way::Whole => snapshot.push_clip(&place),
        Way::Right => snapshot.push_clip(&rect(x + wide * begin, y, wide * (end - begin), high)),
        Way::Round => {
            // a sector of the box, clockwise from the top
            let stop = |offset: f64, alpha: f32| gsk::ColorStop::new(offset as f32, gdk::RGBA::new(1.0, 1.0, 1.0, alpha));
            let middle = graphene::Point::new((x + wide / 2.0) as f32, (y + high / 2.0) as f32);
            snapshot.push_mask(gsk::MaskMode::Alpha);
            snapshot.append_conic_gradient(
                &place, &middle, 0.0, &[stop(0.0, 0.0), stop(begin, 0.0), stop(begin, 1.0), stop(end, 1.0), stop(end, 0.0), stop(1.0, 0.0)],
            );
            snapshot.pop();
            snapshot.push_clip(&place);
        }
    }
    snapshot.append_node(drawing);
    snapshot.pop();
    if step.way == Way::Round {
        snapshot.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_take_turns() {
        let mark = |part| Mark { part, x: 0.0, y: 0.0, wide: 10.0, high: 10.0 };
        let steps = schedule(&[mark(Part::Identity), mark(Part::Vital), mark(Part::Vital), mark(Part::Dial), mark(Part::Line)], 2.0);
        let starts: Vec<f64> = steps.iter().map(|step| step.start).collect();
        assert_eq!(starts, [0.0, 88.0, 120.0, 152.0, 284.0]); // at half the pace
        assert_eq!(steps[3].end, 464.0); // the dial's sweep ends last
        assert_eq!((reached((0.0, 10.0), 5.0), reached((3.0, 3.0), 2.9), reached((3.0, 3.0), 3.0)), (0.75, 0.0, 1.0));
    }
}
