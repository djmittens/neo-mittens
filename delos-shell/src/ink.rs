//! Ink: a GTK snapshot with the Delos palette, its type and its shapes.
//!
//! The panels are drawn with this and nothing else, so the same drawing goes
//! to the screen (render nodes the GPU draws) and to a PNG off screen. A
//! filled rectangle is a `block`, a hairline is a block a pixel thick.
//!
//! A panel is drawn in units of its own and shown at the size the monitor
//! calls for (board.rs), so a unit is not always a whole number of pixels. The
//! edges of blocks and frames are moved onto the pixels, and a hairline is kept
//! a whole number of them thick: lines stay sharp at any size. Curves and
//! slants are left to be smoothed.
//!
//! What GTK does with each kind of mark (4.24, read from gsk/gpu): colour
//! rectangles, borders (also round ones), text and textures are drawn by the
//! GPU directly. A path that is filled or stroked is rasterised on the CPU
//! into a mask once and kept, keyed on the path object, then coloured by the
//! GPU. So rectangles and circles are never paths here, and the paths that
//! remain (hexagons, cut corners, tabs, traces) cost something only when a
//! panel is drawn again, which is when its data changes.
//!
//! In `lines_only` mode a panel comes out as its line work alone: whatever
//! is filled is outlined instead, unless it is itself a line, and no type is
//! set. A panel arrives as that first, then as itself (arrival.rs): for that Ink
//! notes where each of its parts is drawn, and also what in it leads somewhere.

use std::cell::RefCell;
use std::collections::HashMap;

use gtk::prelude::*;
use gtk::{gdk, graphene, gsk, pango};

use crate::arrival::{Mark, Part};
use crate::delos;
use crate::state::Target;

pub const TAU: f64 = std::f64::consts::PI * 2.0;

/// name: (font, size in px, letter-spacing in px)
fn style(name: &str) -> (&'static str, f64, f64) {
    match name {
        "micro" => ("Share Tech Mono", 10.0, 0.3), // small print: keys, scales, ages
        "mono" => ("Share Tech Mono", 12.0, 0.0),  // what someone is doing
        "label" => ("Saira Semi-Expanded Semi-Bold", 9.5, 1.3),
        "tab" => ("Saira Semi-Expanded Bold", 9.5, 1.1),
        "name" => ("Saira Semi-Expanded Medium", 12.5, 0.6),
        "vital" => ("Saira Semi-Expanded Bold", 12.5, 0.4),
        "ident" => ("Saira Semi-Expanded Medium", 19.0, 0.0),
        "stat" => ("Saira Semi-Expanded Light", 17.0, 0.0),
        "title" => ("Saira Semi-Expanded Light", 27.0, 0.8),
        "figure" => ("Saira Semi-Expanded Extra-Light", 78.0, 0.0),
        _ => ("Saira Semi-Expanded Extra-Light", 37.0, 0.0), // "numeral"
    }
}

/// Rounds halves to the even neighbour, so that a row of marks half a unit off keeps its pitch.
pub fn round(value: f64) -> f64 {
    let floor = value.floor();
    let rest = value - floor;
    if (rest - 0.5).abs() < 1e-9 {
        if floor.rem_euclid(2.0) == 0.0 { floor } else { floor + 1.0 }
    } else {
        value.round()
    }
}

fn rect(x: f64, y: f64, wide: f64, high: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, wide as f32, high as f32)
}

/// The Pango context the panels' type is set with: grey edges, shapes only
/// slightly bent to the pixel grid, and the font's own metrics (GTK at a
/// scale of 1 would otherwise take hinted ones, which spreads the small mono
/// print). Each letter is still set on a whole unit; GTK would switch that off
/// along with the hinted metrics, so it is asked for.
pub fn type_context(widget: &impl IsA<gtk::Widget>) -> pango::Context {
    let mut options = gtk::cairo::FontOptions::new().expect("cairo font options");
    options.set_antialias(gtk::cairo::Antialias::Gray);
    options.set_hint_style(gtk::cairo::HintStyle::Slight);
    options.set_hint_metrics(gtk::cairo::HintMetrics::Off);
    #[allow(deprecated)] // the one way to hand a widget's Pango context its font options
    widget.set_font_options(Some(&options));
    let context = widget.create_pango_context();
    context.set_round_glyph_positions(true);
    context
}

/// One piece of a run of type: (string, style, colour, gap after it).
pub type Piece<'a> = (&'a str, &'a str, &'a str, f64);

/// A mark that lives: drawn by the panel's widget on top of the kept drawing,
/// so that it can move or blink without anything else being drawn again.
#[derive(Clone, Debug, PartialEq)]
pub enum Live {
    /// The live mark of a unit at work: a small square that blinks.
    Mark { x: f64, y: f64, size: f64, colour: String },
    /// The dial's knob: an arm and a pill round (cx, cy), pointing at `angle`.
    Knob { cx: f64, cy: f64, angle: f64 },
}

pub struct Ink<'a> {
    pub snapshot: &'a gtk::Snapshot,
    context: pango::Context,
    colours: HashMap<String, (f32, f32, f32)>,
    fonts: RefCell<HashMap<&'static str, pango::FontDescription>>,
    pub lines_only: bool,
    /// When set, the marks that live are handed over here and not drawn.
    pub live: Option<RefCell<Vec<Live>>>,
    /// How many of the screen's pixels a unit of the drawing is.
    pub pixels: f64,
    /// Where each part of the panel was drawn, in the order drawn.
    pub marks: RefCell<Vec<Mark>>,
    /// Where a click leads somewhere.
    pub opens: RefCell<Vec<Open>>,
}

/// A place in a panel that leads somewhere.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    pub x: f64,
    pub y: f64,
    pub wide: f64,
    pub high: f64,
    pub target: Target,
    /// Said above it under the pointer, where it is too small to say it itself.
    pub label: Option<String>,
}

impl<'a> Ink<'a> {
    pub fn new(snapshot: &'a gtk::Snapshot, context: &pango::Context, palette: &delos::Palette) -> Self {
        let mut colours: HashMap<String, (f32, f32, f32)> =
            palette.iter().map(|(name, colour)| (name.trim_start_matches("dl_").to_string(), delos::rgb(colour))).collect();
        let (glass, aqua) = (&palette["dl_glass"], &palette["dl_aqua"]);
        // steps of slate between the glass and the line colour, for flat fills
        for (name, share) in [("slate1", 0.07), ("slate2", 0.17), ("slate3", 0.32)] {
            colours.insert(name.to_string(), delos::rgb(&delos::mix(glass, aqua, share)));
        }
        colours.insert("#glass".into(), delos::rgb(glass));
        Ink { snapshot, context: context.clone(), colours, fonts: RefCell::default(), lines_only: false, live: None, pixels: 1.0, marks: RefCell::default(), opens: RefCell::default() }
    }

    /// Notes that a part of this kind occupies this box.
    pub fn mark(&self, part: Part, x: f64, y: f64, wide: f64, high: f64) {
        self.marks.borrow_mut().push(Mark { part, x, y, wide, high });
    }

    /// Notes that this box leads somewhere, if it does.
    pub fn opens(&self, x: f64, y: f64, wide: f64, high: f64, target: &Option<Target>, label: Option<String>) {
        if let Some(target) = target {
            self.opens.borrow_mut().push(Open { x, y, wide, high, target: target.clone(), label });
        }
    }

    // ---- the pixel grid --------------------------------------------------

    /// This place moved to the nearest edge between two pixels.
    fn edge(&self, at: f64) -> f64 {
        (at * self.pixels + 0.5).floor() / self.pixels
    }

    /// The middle of the pixel this place is in.
    fn middle(&self, at: f64) -> f64 {
        ((at * self.pixels).floor() + 0.5) / self.pixels
    }

    /// A line a unit thick, as a whole number of pixels, in units.
    pub fn hair(&self) -> f64 {
        (self.pixels + 0.5).floor().max(1.0) / self.pixels
    }

    /// This box with its edges on the pixels, never thinner than one.
    fn snapped(&self, x: f64, y: f64, wide: f64, high: f64) -> (f64, f64, f64, f64) {
        let (left, top) = (self.edge(x), self.edge(y));
        (left, top, (self.edge(x + wide) - left).max(1.0 / self.pixels), (self.edge(y + high) - top).max(1.0 / self.pixels))
    }

    /// A colour of the palette by name, or "#rrggbb" as it is.
    pub fn rgba(&self, colour: &str, alpha: f64) -> gdk::RGBA {
        let (red, green, blue) =
            self.colours.get(colour).copied().unwrap_or_else(|| if colour.starts_with('#') { delos::rgb(colour) } else { (1.0, 0.0, 1.0) });
        gdk::RGBA::new(red, green, blue, alpha as f32)
    }

    /// The glass with `share` of `colour` in it, as a colour.
    pub fn mixed(&self, colour: &str, share: f64) -> String {
        let hex = |(red, green, blue): (f32, f32, f32)| {
            format!("#{:02x}{:02x}{:02x}", (red * 255.0).round() as u8, (green * 255.0).round() as u8, (blue * 255.0).round() as u8)
        };
        let other = self.colours.get(colour).copied().unwrap_or_else(|| delos::rgb(colour));
        delos::mix(&hex(self.colours["#glass"]), &hex(other), share)
    }

    // ---- type ----------------------------------------------------------

    fn layout(&self, string: &str, name: &'static str, width: Option<f64>) -> pango::Layout {
        let (font, size, spacing) = style(name);
        let mut fonts = self.fonts.borrow_mut();
        let description = fonts.entry(name).or_insert_with(|| {
            let mut description = pango::FontDescription::from_string(font);
            description.set_absolute_size(size * pango::SCALE as f64);
            description
        });
        let layout = pango::Layout::new(&self.context);
        layout.set_font_description(Some(description));
        let attributes = pango::AttrList::new();
        attributes.insert(pango::AttrFontFeatures::new("tnum"));
        if spacing != 0.0 {
            attributes.insert(pango::AttrInt::new_letter_spacing((spacing * pango::SCALE as f64) as i32));
        }
        layout.set_attributes(Some(&attributes));
        layout.set_text(string);
        if let Some(width) = width {
            layout.set_width((width.max(1.0) * pango::SCALE as f64) as i32);
            layout.set_ellipsize(pango::EllipsizeMode::End);
        }
        layout
    }

    fn style_name(name: &str) -> &'static str {
        match name {
            "micro" => "micro",
            "mono" => "mono",
            "label" => "label",
            "tab" => "tab",
            "name" => "name",
            "vital" => "vital",
            "ident" => "ident",
            "stat" => "stat",
            "title" => "title",
            "figure" => "figure",
            _ => "numeral",
        }
    }

    pub fn measure(&self, string: &str, name: &str) -> f64 {
        let name = Self::style_name(name);
        self.layout(string, name, None).pixel_size().0 as f64 - style(name).2
    }

    /// Sets `string` on `baseline`, its left end at x.
    pub fn text(&self, x: f64, baseline: f64, string: &str, name: &str, colour: &str) -> f64 {
        self.text_at(x, baseline, string, name, colour, 1.0, 0.0, None)
    }

    /// Sets `string` on `baseline`. `align` is where x falls in it: 0 its
    /// left, 1 its right. With a `width` it is cut short with an ellipsis.
    /// Returns the width it took, without the letter-spacing after its last letter.
    #[allow(clippy::too_many_arguments)]
    pub fn text_at(
        &self, x: f64, baseline: f64, string: &str, name: &str, colour: &str, alpha: f64, align: f64, width: Option<f64>,
    ) -> f64 {
        if string.is_empty() {
            return 0.0;
        }
        let name = Self::style_name(name);
        let layout = self.layout(string, name, width);
        let wide = layout.pixel_size().0 as f64 - style(name).2;
        if self.lines_only {
            return wide;
        }
        let ascent = layout.baseline() as f64 / pango::SCALE as f64;
        // the baseline goes on a pixel, not the top of the line, so that the letters' feet are sharp
        let top = self.edge(round(baseline - ascent) + ascent) - ascent;
        self.snapshot.save();
        self.snapshot.translate(&graphene::Point::new(self.edge(round(x - wide * align)) as f32, top as f32));
        self.snapshot.append_layout(&layout, &self.rgba(colour, alpha));
        self.snapshot.restore();
        wide
    }

    /// Sets several pieces one after another. Returns the width.
    pub fn run(&self, x: f64, baseline: f64, pieces: &[Piece], align: f64) -> f64 {
        let wide: f64 = pieces.iter().map(|(string, name, _, gap)| self.measure(string, name) + gap).sum();
        let mut at = x - wide * align;
        for (string, name, colour, gap) in pieces {
            at += self.text(at, baseline, string, name, colour) + gap;
        }
        wide
    }

    /// Sets `string` reading upwards, its baseline on the vertical at x, starting at y.
    pub fn turned(&self, x: f64, y: f64, string: &str, name: &str, colour: &str) {
        self.snapshot.save();
        self.snapshot.translate(&graphene::Point::new(x as f32, y as f32));
        self.snapshot.rotate(-90.0);
        self.text(0.0, 0.0, string, name, colour);
        self.snapshot.restore();
    }

    /// Sets `string` on a circle, centred on the angle `middle` (radians,
    /// clockwise from east). `under` is for the lower half: the letters stand
    /// with their heads to the centre and read left to right. Otherwise they
    /// stand on the circle, heads outwards.
    #[allow(clippy::too_many_arguments)]
    pub fn curved(&self, cx: f64, cy: f64, radius: f64, middle: f64, string: &str, name: &str, colour: &str, under: bool) {
        let spacing = style(Self::style_name(name)).2;
        let letters: Vec<(String, f64)> =
            string.chars().map(|letter| (letter.to_string(), self.measure(&letter.to_string(), name) + spacing + 0.6)).collect();
        let total: f64 = letters.iter().map(|(_, wide)| wide).sum();
        let turn = if under { -1.0 } else { 1.0 }; // which way reading goes round
        let mut at = middle - turn * total / 2.0 / radius;
        for (letter, wide) in &letters {
            let angle = at + turn * wide / 2.0 / radius;
            self.snapshot.save();
            self.snapshot
                .translate(&graphene::Point::new((cx + radius * angle.cos()) as f32, (cy + radius * angle.sin()) as f32));
            let quarter = std::f64::consts::FRAC_PI_2;
            self.snapshot.rotate((angle + if under { -quarter } else { quarter }).to_degrees() as f32);
            self.text_at(0.0, 0.0, letter, name, colour, 1.0, 0.5, None);
            self.snapshot.restore();
            at += turn * wide / radius;
        }
    }

    // ---- shapes ----------------------------------------------------------

    /// A filled rectangle. A hairline is one of these, a pixel thick.
    pub fn block(&self, x: f64, y: f64, wide: f64, high: f64, colour: &str, alpha: f64) {
        if alpha <= 0.0 || wide <= 0.0 || high <= 0.0 {
            return;
        }
        if self.lines_only && wide > 2.5 && high > 2.5 {
            return self.outline(x, y, wide, high, colour, alpha);
        }
        let (x, y, wide, high) = self.snapped(x, y, wide, high);
        self.snapshot.append_color(&self.rgba(colour, alpha), &rect(x, y, wide, high));
    }

    /// The outline of a rectangle, a hairline thick, inside it.
    pub fn outline(&self, x: f64, y: f64, wide: f64, high: f64, colour: &str, alpha: f64) {
        let (x, y, wide, high) = self.snapped(x, y, wide, high);
        let bounds = gsk::RoundedRect::from_rect(rect(x, y, wide, high), 0.0);
        self.snapshot.append_border(&bounds, &[self.hair() as f32; 4], &[self.rgba(colour, alpha); 4]);
    }

    pub fn path(points: &[(f64, f64)], closed: bool) -> gsk::Path {
        let builder = gsk::PathBuilder::new();
        for (place, (x, y)) in points.iter().enumerate() {
            if place == 0 {
                builder.move_to(*x as f32, *y as f32);
            } else {
                builder.line_to(*x as f32, *y as f32);
            }
        }
        if closed {
            builder.close();
        }
        builder.to_path()
    }

    /// One path of many boxes (x, y, wide, high), each turned by its angle round (cx, cy). As one mark it costs
    /// the GPU one mask, where a turned box each would cost an image each.
    pub fn turned_boxes(cx: f64, cy: f64, boxes: &[(f64, (f64, f64, f64, f64))]) -> gsk::Path {
        let builder = gsk::PathBuilder::new();
        for (angle, (x, y, wide, high)) in boxes {
            let (sin, cos) = angle.sin_cos();
            for (corner, (along, across)) in [(*x, *y), (x + wide, *y), (x + wide, y + high), (*x, y + high)].into_iter().enumerate() {
                let (px, py) = ((cx + along * cos - across * sin) as f32, (cy + along * sin + across * cos) as f32);
                if corner == 0 {
                    builder.move_to(px, py);
                } else {
                    builder.line_to(px, py);
                }
            }
            builder.close();
        }
        builder.to_path()
    }

    /// A line through `points`, `wide` thick, dashed if `dash` says how. One a unit thick is a hairline: it is
    /// put on the pixels.
    pub fn stroke(&self, points: &[(f64, f64)], colour: &str, alpha: f64, wide: f64, dash: &[f32]) {
        if wide == 1.0 {
            let points: Vec<_> = points.iter().map(|(x, y)| (self.middle(*x), self.middle(*y))).collect();
            self.stroke_path(&Self::path(&points, false), colour, alpha, self.hair(), dash);
        } else {
            self.stroke_path(&Self::path(points, false), colour, alpha, wide, dash);
        }
    }

    pub fn stroke_path(&self, path: &gsk::Path, colour: &str, alpha: f64, wide: f64, dash: &[f32]) {
        let stroke = gsk::Stroke::new(wide as f32);
        if !dash.is_empty() {
            stroke.set_dash(dash);
        }
        self.snapshot.append_stroke(path, &stroke, &self.rgba(colour, alpha));
    }

    /// Fills a path; in line work, outlines it instead.
    pub fn fill_path(&self, path: &gsk::Path, colour: &str, alpha: f64) {
        if alpha <= 0.0 {
            return;
        }
        if self.lines_only {
            self.stroke_path(path, colour, alpha, 1.0, &[]);
        } else {
            self.snapshot.append_fill(path, gsk::FillRule::Winding, &self.rgba(colour, alpha));
        }
    }

    /// A circle's line, `wide` thick and centred on the radius. The GPU draws
    /// it as a round border, so it is no path.
    pub fn ring(&self, cx: f64, cy: f64, radius: f64, colour: &str, alpha: f64, wide: f64) {
        let outer = radius + wide / 2.0;
        let bounds = gsk::RoundedRect::from_rect(rect(cx - outer, cy - outer, outer * 2.0, outer * 2.0), outer as f32);
        let colour = self.rgba(colour, alpha);
        self.snapshot.append_border(&bounds, &[wide as f32; 4], &[colour; 4]);
    }

    /// A filled circle; in line work, its outline.
    pub fn dot(&self, cx: f64, cy: f64, radius: f64, colour: &str, alpha: f64) {
        if self.lines_only {
            return self.ring(cx, cy, radius, colour, alpha, 1.0);
        }
        let bounds = gsk::RoundedRect::from_rect(rect(cx - radius, cy - radius, radius * 2.0, radius * 2.0), radius as f32);
        self.snapshot.push_rounded_clip(&bounds);
        self.snapshot.append_color(&self.rgba(colour, alpha), bounds.bounds());
        self.snapshot.pop();
    }

    /// The path of a card: a rectangle with one corner cut, the bottom-left
    /// one or (`top_right`) the top-right one, its edges on the pixels.
    pub fn notched(&self, x: f64, y: f64, wide: f64, high: f64, notch: f64, top_right: bool) -> gsk::Path {
        let (x, y, wide, high) = self.snapped(x, y, wide, high);
        Self::cut(x, y, wide, high, notch, top_right)
    }

    /// The path of a card's edge, to be stroked a hairline thick: it is then inside the card.
    pub fn notched_edge(&self, x: f64, y: f64, wide: f64, high: f64, notch: f64, top_right: bool) -> gsk::Path {
        let (x, y, wide, high) = self.snapped(x, y, wide, high);
        let hair = self.hair();
        Self::cut(x + hair / 2.0, y + hair / 2.0, wide - hair, high - hair, notch, top_right)
    }

    fn cut(x: f64, y: f64, wide: f64, high: f64, notch: f64, top_right: bool) -> gsk::Path {
        let points = if top_right {
            vec![(x, y), (x + wide - notch, y), (x + wide, y + notch), (x + wide, y + high), (x, y + high)]
        } else {
            vec![(x, y), (x + wide, y), (x + wide, y + high), (x + notch, y + high), (x, y + high - notch)]
        };
        Self::path(&points, true)
    }

    /// A name in a tab with a slanted end, its top-left corner at (x, y). Returns its width.
    pub fn tab(&self, x: f64, y: f64, string: &str, fill: &str, colour: &str) -> f64 {
        let high = 14.0;
        let wide = self.measure(string, "tab") + 14.0;
        let (left, top, _, tall) = self.snapped(x, y, wide, high);
        let shape = Self::path(&[(left, top), (x + wide, top), (x + wide + high * 0.55, top + tall), (left, top + tall)], true);
        self.fill_path(&shape, fill, 1.0);
        self.text(x + 6.0, y + high - 4.0, string, "tab", colour);
        wide + high * 0.55
    }

    /// Diagonal lines over a rectangle: the mark of a thing that is out.
    pub fn hatch(&self, x: f64, y: f64, wide: f64, high: f64, colour: &str, alpha: f64) {
        let pitch = 5.0;
        let builder = gsk::PathBuilder::new();
        let mut offset = -high;
        while offset < wide {
            builder.move_to((x + offset) as f32, (y + high) as f32);
            builder.line_to((x + offset + high) as f32, y as f32);
            offset += pitch;
        }
        self.snapshot.push_clip(&rect(x, y, wide, high));
        self.stroke_path(&builder.to_path(), colour, alpha, 1.0, &[]);
        self.snapshot.pop();
    }

    /// The path of a hexagon with flat top and bottom.
    pub fn hexagon(cx: f64, cy: f64, radius: f64) -> gsk::Path {
        let points: Vec<(f64, f64)> = (0..6)
            .map(|corner| {
                let angle = corner as f64 * TAU / 6.0;
                (cx + radius * angle.cos(), cy + radius * angle.sin())
            })
            .collect();
        Self::path(&points, true)
    }

    /// The dial's knob: an arm, and a pill on it, pointing at `angle` from
    /// (cx, cy). Its turn is in its coordinates, so its edges stay sharp.
    pub fn knob(&self, cx: f64, cy: f64, angle: f64) {
        let (cos, sin) = (angle.cos(), angle.sin());
        let at = |along: f64, across: f64| (cx + along * cos - across * sin, cy + along * sin + across * cos);
        // the arm
        let arm = Self::path(&[at(33.0, -0.5), at(54.0, -0.5), at(54.0, 0.5), at(33.0, 0.5)], true);
        self.snapshot.append_fill(&arm, gsk::FillRule::Winding, &self.rgba("aqua_hi", 1.0));
        // the pill: two half circles of 6.5 round 14 and 27 along the arm
        let radius = 6.5;
        let builder = gsk::PathBuilder::new();
        let (start, far_top, far_bottom, near_bottom) = (at(14.0, -radius), at(27.0, -radius), at(27.0, radius), at(14.0, radius));
        builder.move_to(start.0 as f32, start.1 as f32);
        builder.line_to(far_top.0 as f32, far_top.1 as f32);
        builder.svg_arc_to(radius as f32, radius as f32, 0.0, false, true, far_bottom.0 as f32, far_bottom.1 as f32);
        builder.line_to(near_bottom.0 as f32, near_bottom.1 as f32);
        builder.svg_arc_to(radius as f32, radius as f32, 0.0, false, true, start.0 as f32, start.1 as f32);
        builder.close();
        let pill = builder.to_path();
        self.fill_path(&pill, "glass", 1.0);
        self.stroke_path(&pill, "aqua_hi", 1.0, 1.6, &[]);
    }
}
