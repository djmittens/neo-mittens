//! Draws the host panel: who this machine is, its four vitals, a dial of its
//! cores, its memory, disk and video memory as columns of cells, and three
//! monitors (CPU, GPU, the network link). The fleet panel is fleet.rs, which
//! shares the pieces at the top of this file.
//!
//! The forms are taken from the show's own stills (catalogued in the delos
//! repository's research/ANALYSIS.md; the parts are named in its DESIGN.md),
//! not invented: identity as a lockup (season 4's `CELL ENCLOSURES [SECURE]`),
//! vitals as `HR: 110`, the dial of Maeve's tablet, columns of cells with
//! their names turned on their side, a monitor as a trace under a slanted tab
//! beside a card of its mean and limits.
//!
//! Every mark is read from the machine or the fleet. Where the show has small
//! print for tone, these panels carry real secondary values: a mean, a peak, a
//! limit, an age, an ID. Each panel is drawn by one function onto an Ink from
//! plain data, so it can be rendered off screen as well; on the way Ink notes
//! where each part is, for its arrival (arrival.rs).

use crate::arrival::Part;
use crate::ink::{round, Ink, Live, Piece, TAU};
use crate::state::{amount, level_colour, rate, span, Host, FAIL_AT, HISTORY, TREND_SECONDS, WARN_AT};

const PI: f64 = std::f64::consts::PI;

pub fn right(ink: &Ink, x: f64, baseline: f64, string: &str, style: &str, colour: &str) -> f64 {
    ink.text_at(x, baseline, string, style, colour, 1.0, 1.0, None)
}

pub fn centred(ink: &Ink, x: f64, baseline: f64, string: &str, style: &str, colour: &str) -> f64 {
    ink.text_at(x, baseline, string, style, colour, 1.0, 0.5, None)
}

pub fn fitted(ink: &Ink, x: f64, baseline: f64, string: &str, style: &str, colour: &str, width: f64) -> f64 {
    ink.text_at(x, baseline, string, style, colour, 1.0, 0.0, Some(width))
}

// ---- pieces both panels share ------------------------------------------------

const IDENTITY_HIGH: f64 = 54.0;
pub const VITALS_HIGH: f64 = 36.0;

/// Who this is: a line of small print, then label | NAME [STATE], and a few keys at the right.
#[allow(clippy::too_many_arguments)]
fn identity(
    ink: &Ink, x: f64, y: f64, wide: f64, path: &str, note: &str, label: (&str, &str), name: &str, state: &str,
    state_colour: &str, rows: &[(&str, String)],
) -> f64 {
    ink.text(x, y + 9.0, path, "micro", "text_faint");
    right(ink, x + wide, y + 9.0, note, "micro", "text_dim");
    ink.block(x, y + 14.0, wide, 1.0, "aqua", 0.22);
    for (line, word) in [label.0, label.1].iter().enumerate() {
        right(ink, x + 36.0, y + 31.0 + line as f64 * 12.0, word, "label", "text_dim");
    }
    ink.block(x + 43.0, y + 22.0, 1.0, 24.0, "aqua", 0.6);
    let lockup: [Piece; 4] =
        [(name, "title", "aqua_hi", 12.0), ("[", "title", "aqua", 1.0), (state, "title", state_colour, 1.0), ("]", "title", "aqua", 0.0)];
    ink.run(x + 52.0, y + 45.0, &lockup, 0.0);
    for (line, (key, value)) in rows.iter().take(3).enumerate() {
        let key = format!("{key}:");
        ink.run(x + wide, y + 27.0 + line as f64 * 11.0, &[(&key, "micro", "text_faint", 6.0), (value, "micro", "text_dim", 0.0)], 1.0);
    }
    ink.mark(Part::Identity, x, y, wide, IDENTITY_HIGH + 4.0);
    y + IDENTITY_HIGH
}

/// One vital: (label, numeral, small print, colour).
pub type Reading = (String, String, String, &'static str);

/// The vitals, as the tablets set a host's: `HR: 110`, with small print under the label.
///
/// `numerals` is the style the numbers are set in: "numeral", or a size down
/// where the panel has a larger figure of its own.
pub fn vitals(ink: &Ink, x: f64, y: f64, wide: f64, readings: &[Reading], numerals: &str) -> f64 {
    let lead: Vec<f64> = readings
        .iter()
        .map(|(label, _, small, _)| ink.measure(&format!("{label}:"), "vital").max(ink.measure(small, "micro")) + 8.0)
        .collect();
    let widths: Vec<f64> =
        readings.iter().enumerate().map(|(place, (_, numeral, _, _))| lead[place] + ink.measure(numeral, numerals)).collect();
    let gap = (wide - widths.iter().sum::<f64>()) / (readings.len() as f64 - 1.0).max(1.0);
    let mut left = x;
    for (place, (label, numeral, small, colour)) in readings.iter().enumerate() {
        ink.text(round(left), y + 13.0, &format!("{label}:"), "vital", "text");
        ink.text(round(left), y + 27.0, small, "micro", "text_dim");
        ink.text(round(left + lead[place]), y + 28.0, numeral, numerals, colour);
        ink.mark(Part::Vital, round(left) - 1.0, y, widths[place] + 2.0, VITALS_HIGH + 4.0);
        left += widths[place] + gap;
    }
    ink.block(x, y + VITALS_HIGH + 6.0, wide, 1.0, "aqua", 0.14);
    ink.mark(Part::Plain, x, y + VITALS_HIGH + 5.0, wide, 3.0);
    y + VITALS_HIGH + 7.0
}

fn percent(level: f64) -> String {
    format!("{:02}", round(level * 100.0) as i64)
}

// ---- the host panel -------------------------------------------------------------

const DIAL: f64 = 268.0;
const SEGMENTS: usize = 8; // cells on a core's spoke
const COLUMN_CELLS: usize = 20;
const MONITOR_LOW: f64 = 58.0; // a monitor's height, at least
const MONITOR_HIGH: f64 = 104.0; // and at most
const RULER_HIGH: f64 = 15.0;
const CARD_WIDE: f64 = 96.0;
const LINK_FLOOR: f64 = 256.0 * 1024.0; // the link's scale never tops out lower, so idle chatter stays small

/// The least height the host panel needs.
pub fn host_height(_state: &Host) -> f64 {
    IDENTITY_HIGH + 12.0 + VITALS_HIGH + 7.0 + 12.0 + DIAL + 14.0 + 3.0 * MONITOR_LOW + 2.0 * 10.0 + RULER_HIGH
}

pub fn draw_host(ink: &Ink, wide: f64, high: f64, s: &Host) {
    let gpu = &s.gpu;
    let worst = [
        s.cpu,
        s.mem.unwrap_or(0.0),
        s.disk.unwrap_or(0.0),
        gpu.vram,
        s.cpu_heat.unwrap_or(0.0) / 100.0,
        gpu.heat / 95.0,
    ]
    .into_iter()
    .fold(0.0, f64::max);
    let (state, state_colour) =
        if worst >= FAIL_AT { ("CRITICAL", "fail") } else if worst >= WARN_AT { ("STRAINED", "warn") } else { ("NOMINAL", "ok") };
    let loads = s.loads.unwrap_or((0.0, 0.0, 0.0));
    let mut y = identity(
        ink, 0.0, 0.0, wide,
        &format!("LINUX/{}", s.kernel.to_uppercase()),
        &format!("//UP {}", span(s.uptime).to_uppercase()),
        ("HOST", "ID"),
        if s.name.is_empty() { "HOST" } else { &s.name },
        state, state_colour,
        &[
            ("LOAD", format!("{:.1} {:.1} {:.1}", loads.0, loads.1, loads.2)),
            ("TASKS", s.tasks.to_string()),
            ("SWAP", amount(s.swap_used)),
        ],
    );

    let heat = match s.cpu_heat {
        Some(heat) if heat != 0.0 => format!("{heat:.0}°C"),
        _ => format!("{} CORES", s.core_count),
    };
    let mem = s.mem.unwrap_or(0.0);
    let mut readings: Vec<Reading> = vec![
        ("CPU".into(), percent(s.cpu), heat, level_colour(s.cpu)),
        ("MEM".into(), percent(mem), format!("{:.1}/{:.1}G", s.mem_used, s.mem_total), level_colour(mem)),
    ];
    if gpu.present() {
        readings.push(("GPU".into(), percent(gpu.load), format!("{:.0}°C {:.0}W", gpu.heat, gpu.power), level_colour(gpu.load)));
        readings.push((
            "VRAM".into(),
            percent(gpu.vram),
            format!("{:.1}/{:.1}G", gpu.vram_used, gpu.vram_total),
            level_colour(gpu.vram),
        ));
    } else {
        readings.push(("GPU".into(), "--".into(), "NO CARD".into(), "text_faint"));
        readings.push(("VRAM".into(), "--".into(), String::new(), "text_faint"));
    }
    y = vitals(ink, 0.0, y + 12.0, wide, &readings, "numeral");
    y += 12.0;
    core_dial(ink, 0.0, y, DIAL, s);
    columns(ink, DIAL + 22.0, y, wide - DIAL - 22.0, s);
    y += DIAL + 14.0;
    monitors(ink, 0.0, y, wide, high - y, s);
}

/// The angle of a core's spoke: the first points up, the rest follow clockwise.
fn spoke(core: usize, count: usize) -> f64 {
    -PI / 2.0 + core as f64 * TAU / count as f64
}

/// A spoke per core: cells lit by its load, a dot where it is busy, its number at the rim.
///
/// A green line across a spoke is the most that core did in the last minute.
/// The hub's knob points at the busiest core, and the hub says which that is
/// and what it carries.
fn core_dial(ink: &Ink, x: f64, y: f64, size: f64, s: &Host) {
    let fallback = [0.0];
    let cores: &[f64] = if s.cores.is_empty() { &fallback } else { &s.cores };
    let peaks: &[f64] = if s.core_peaks.len() == cores.len() { &s.core_peaks } else { cores };
    let count = cores.len();
    let (cx, cy, rim) = (x + size / 2.0, y + size / 2.0, size / 2.0);
    let (inner, outer) = (66.0, rim - 22.0); // the bars' band
    let step = (outer - inner) / SEGMENTS as f64;
    let cell_wide = (TAU * inner / count as f64 * 0.62).min(10.0);
    let mut busiest = 0;
    for (core, load) in cores.iter().enumerate() {
        if *load > cores[busiest] {
            busiest = core;
        }
    }

    ink.tab(x, y, &format!("CORES/{count:02}"), "slate3", "text");
    ink.mark(Part::Dial, x, y, size, size);
    ink.block(x, y + size - 9.0, 1.4, 9.0, "ok", 1.0);
    ink.text(x + 7.0, y + size - 1.0, "PEAK 60S", "micro", "text_faint");
    ink.ring(cx, cy, rim - 16.0, "aqua", 0.3, 1.0);
    ink.ring(cx, cy, 50.0, "aqua", 0.55, 1.0);
    // The cells are gathered by their colour, all cores' together: one path for each.
    let mut cells: Vec<(&str, f64, Vec<_>)> = Vec::new();
    let mut add = |colour: &'static str, alpha: f64, angle: f64, left: f64, wide: f64| {
        let cell = (angle, (left, -cell_wide / 2.0, wide, cell_wide));
        match cells.iter_mut().find(|(known, at, _)| (*known, *at) == (colour, alpha)) {
            Some((_, _, boxes)) => boxes.push(cell),
            None => cells.push((colour, alpha, vec![cell])),
        }
    };
    for (core, load) in cores.iter().copied().enumerate() {
        let lit = if load >= 0.03 { (round(load * SEGMENTS as f64) as usize).min(SEGMENTS) } else { 0 };
        let tint = level_colour(load);
        let angle = spoke(core, count);
        for cell in 0..SEGMENTS {
            let (colour, alpha) = if cell < lit { (if tint == "aqua_hi" { "aqua" } else { tint }, 1.0) } else { ("aqua", 0.13) };
            add(colour, alpha, angle, inner + cell as f64 * step, step - 1.6);
        }
        let held = (round(peaks[core] * SEGMENTS as f64) as usize).min(SEGMENTS);
        if held > lit {
            add("ok", 0.9, angle, inner + held as f64 * step - 2.6, 1.4);
        }
        let (sin, cos) = angle.sin_cos();
        // the dot on the inner ring
        if load >= 0.5 {
            ink.dot(cx + 58.0 * cos, cy + 58.0 * sin, 2.1, "aqua_hi", 1.0);
        } else {
            ink.ring(cx + 58.0 * cos, cy + 58.0 * sin, 2.1, "aqua", 0.5, 1.0);
        }
        let number_at = rim - 7.0;
        centred(
            ink, cx + number_at * cos, cy + number_at * sin + 3.5, &format!("{core:02}"), "micro",
            if core == busiest { "aqua_hi" } else { "text_faint" },
        );
    }
    for (colour, alpha, boxes) in &cells {
        ink.fill_path(&Ink::turned_boxes(cx, cy, boxes), colour, *alpha);
    }

    // the hub: a knob on an arm that points at the busiest core
    let pointing = spoke(busiest, count);
    match &ink.live {
        Some(live) => live.borrow_mut().push(Live::Knob { cx, cy, angle: pointing }),
        None => ink.knob(cx, cy, pointing),
    }
    ink.ring(cx, cy, 13.0, "aqua_hi", 0.9, 1.6);
    // what the knob points at, set on a curve on the side of the hub away from it
    let under = pointing.sin() < 0.0; // the knob is in the upper half: write underneath
    let middle = if under { PI / 2.0 } else { -PI / 2.0 };
    let texts = [(-1.0, format!("CORE:[{busiest:02}]")), (1.0, format!("LOAD:[{:02}]%", round(cores[busiest] * 100.0) as i64))];
    for (side, string) in &texts {
        // reading goes anticlockwise underneath and clockwise on top: either way the first is on the left
        ink.curved(
            cx, cy, if under { 45.0 } else { 37.0 }, middle + side * 0.74 * if under { -1.0 } else { 1.0 }, string, "micro",
            "text", under,
        );
    }
}

/// Memory, disk and video memory as columns of cells, a twentieth each, with a ruler.
///
/// Each column's name stands on its side beside it, as on the tablets. What
/// is free is written under it. The video memory's cells are split between
/// whoever holds them, and a bracket ties each share to its line in the list
/// underneath.
fn columns(ink: &Ink, x: f64, y: f64, wide: f64, s: &Host) {
    let gpu = &s.gpu;
    let (cell_wide, cell_high, pitch) = (24.0, 7.0, 9.5);
    let top = y + 6.0;
    let bottom = top + COLUMN_CELLS as f64 * pitch - (pitch - cell_high);
    let column_pitch = 50.0;
    let first = x + 40.0;
    let cell_top = |cell: usize| bottom - cell_high - cell as f64 * pitch; // cell 0 is the lowest

    ink.mark(Part::Scale, x, y, 26.0, bottom + 30.0 - y);
    // the ruler, and the line above which a level is amber
    for mark in [0, 5, 10, 15, 20] {
        let edge = if mark > 0 { bottom - mark as f64 * pitch + (pitch - cell_high) / 2.0 } else { bottom };
        ink.block(x + 20.0, round(edge), 5.0, 1.0, "aqua", 0.5);
        right(ink, x + 17.0, round(edge) + 3.5, &(mark * 5).to_string(), "micro", "text_faint");
    }
    let warn_edge = round(bottom - WARN_AT * COLUMN_CELLS as f64 * pitch + (pitch - cell_high) / 2.0);
    ink.stroke(
        &[(x + 20.0, warn_edge + 0.5), (first + 2.0 * column_pitch + cell_wide + 4.0, warn_edge + 0.5)], "warn", 0.55, 1.0,
        &[3.0, 3.0],
    );

    // the video memory's holders: (first cell, cells, name, gigabytes)
    let mut shares: Vec<(usize, usize, &str, f64)> = Vec::new();
    if gpu.present() {
        let mut at = 0.0;
        for (name, size) in gpu.tenants.iter().take(3) {
            let start = at;
            at += size / gpu.vram_total * COLUMN_CELLS as f64;
            if round(at) > round(start) {
                shares.push((round(start) as usize, (round(at) - round(start)) as usize, name, *size));
            }
        }
    }

    let gauges: [(&str, Option<f64>, String); 3] = [
        ("MEM", s.mem, amount(s.mem_total - s.mem_used)),
        ("DISK", s.disk, amount(s.disk_free)),
        (
            "VRAM",
            gpu.present().then_some(gpu.vram),
            if gpu.present() { amount(gpu.vram_total - gpu.vram_used) } else { String::new() },
        ),
    ];
    for (place, (name, level, free)) in gauges.iter().enumerate() {
        let left = first + place as f64 * column_pitch;
        ink.mark(Part::Column, left - 14.0, y, column_pitch, bottom + 30.0 - y);
        ink.turned(left - 5.0, bottom, name, "label", if level.is_some() { "text_dim" } else { "text_faint" });
        let lit = round(level.unwrap_or(0.0) * COLUMN_CELLS as f64) as usize;
        let tint = level_colour(level.unwrap_or(0.0));
        for cell in 0..COLUMN_CELLS {
            if cell < lit {
                let mut share = 1.0;
                if *name == "VRAM" && !shares.is_empty() {
                    let owner = shares.iter().position(|(start, cells, _, _)| *start <= cell && cell < start + cells);
                    share = owner.map_or(0.28, |owner| [1.0, 0.62, 0.4][owner]);
                }
                ink.block(left, cell_top(cell), cell_wide, cell_high, if tint == "aqua_hi" { "aqua" } else { tint }, share);
            } else {
                ink.outline(left, cell_top(cell), cell_wide, cell_high, "aqua", 0.2);
            }
        }
        if level.is_some() {
            centred(ink, left + cell_wide / 2.0, bottom + 14.0, free, "micro", "text");
            centred(ink, left + cell_wide / 2.0, bottom + 25.0, "FREE", "micro", "text_faint");
        }
    }

    // who holds the video memory
    let bracket = first + 2.0 * column_pitch + cell_wide + 5.0;
    let mut row = bottom + 43.0;
    ink.mark(Part::List, bracket + 7.0, y, x + wide - bracket - 7.0, bottom - y);
    ink.mark(Part::List, x, bottom + 33.0, wide, 12.0 * shares.len().max(1) as f64 + 4.0);
    for (place, (start, cells, name, size)) in shares.iter().enumerate() {
        let number = format!("{:02}", place + 1);
        let (high_y, low_y) = (cell_top(start + cells - 1), cell_top(*start) + cell_high);
        if *cells > 1 {
            ink.stroke(
                &[(bracket, high_y + 0.5), (bracket + 4.5, high_y + 0.5), (bracket + 4.5, low_y - 0.5), (bracket, low_y - 0.5)],
                "aqua", 0.7, 1.0, &[],
            );
            ink.text(bracket + 9.0, (high_y + low_y) / 2.0 + 3.5, &number, "micro", "aqua");
        }
        ink.text(x, row, &number, "micro", "aqua");
        fitted(ink, x + 18.0, row, &name.to_uppercase(), "micro", "text_dim", wide - 70.0);
        right(ink, x + wide, row, &amount(*size), "micro", "text");
        row += 12.0;
    }
    if gpu.present() && shares.is_empty() {
        ink.text(x, row, "//VIDEO MEMORY UNCLAIMED", "micro", "text_faint");
    }
}

fn minutes() -> usize {
    (HISTORY as f64 * TREND_SECONDS / 60.0) as usize
}

/// Three monitors over the last ten minutes: CPU, GPU and the network link,
/// on one time ruler.
fn monitors(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, s: &Host) {
    let gap = 10.0;
    let each = ((high - RULER_HIGH - 2.0 * gap) / 3.0).clamp(MONITOR_LOW, MONITOR_HIGH).floor();
    let chart_wide = wide - CARD_WIDE - 8.0;
    let none: Vec<f64> = Vec::new();
    let parts = |top: f64| {
        ink.mark(Part::Chart, x, top, chart_wide + 1.0, each + 1.0);
        ink.mark(Part::Card, x + chart_wide + 7.0, top, CARD_WIDE + 1.0, each + 1.0);
    };
    let mut y = y;
    monitor(ink, x, y, wide, each, "CPU LOAD", "CPU", &s.trends.cpu, ("MEM", &s.trends.mem));
    parts(y);
    y += each + gap;
    if s.gpu.present() {
        monitor(ink, x, y, wide, each, "GPU LOAD", "GPU", &s.trends.gpu, ("VRAM", &s.trends.vram));
    } else {
        monitor(ink, x, y, wide, each, "GPU LOAD", "GPU", &none, ("VRAM", &none));
    }
    parts(y);
    y += each + gap;
    link(ink, x, y, wide, each, s);
    parts(y);
    y += each;
    ink.mark(Part::Scale, x, y + 1.0, wide, RULER_HIGH + 3.0);
    // the ruler the three share: a tick a minute
    let minutes = minutes();
    for minute in 0..=minutes {
        let tick = round(x + chart_wide - minute as f64 * chart_wide / minutes as f64);
        ink.block(tick.min(x + chart_wide - 1.0), y + 2.0, 1.0, if minute % 5 == 0 { 5.0 } else { 3.0 }, "aqua", 0.5);
    }
    right(ink, x + chart_wide, y + 15.0, "NOW", "micro", "text_dim");
    centred(ink, x + chart_wide / 2.0, y + 15.0, &format!("-{}M", minutes / 2), "micro", "text_faint");
    ink.text(x, y + 15.0, &format!("-{minutes}M"), "micro", "text_faint");
}

/// A monitor's chart: its name in a tab, the grid, the plot's box. Returns that box.
fn chart_frame(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, name: &str, legend: Option<&str>) -> (f64, f64, f64, f64) {
    let tab_high = 14.0;
    let top = y + tab_high;
    let plot = (x, top, wide, high - tab_high);
    ink.block(plot.0, plot.1, plot.2, plot.3, "slate1", 1.0);
    ink.block(x, top, wide, 1.0, "slate3", 1.0);
    let tab_wide = ink.tab(x, y, name, "slate3", "text");
    if let Some(legend) = legend {
        ink.stroke(&[(x + tab_wide + 10.0, y + 7.5), (x + tab_wide + 26.0, y + 7.5)], "text_dim", 1.0, 1.0, &[4.0, 2.0]);
        ink.text(x + tab_wide + 29.0, y + 11.0, legend, "micro", "text_faint");
    }
    let minutes = minutes();
    for minute in 1..minutes {
        ink.block(round(x + wide - minute as f64 * wide / minutes as f64), top + 1.0, 1.0, plot.3 - 1.0, "aqua", 0.07);
    }
    plot
}

fn trace_points(values: &[f64], plot: (f64, f64, f64, f64), top_value: f64) -> Vec<(f64, f64)> {
    let (x, y, wide, high) = plot;
    let pitch = wide / (HISTORY as f64 - 1.0);
    values
        .iter()
        .enumerate()
        .map(|(n, value)| {
            (x + wide - (values.len() - 1 - n) as f64 * pitch, y + 1.0 + (1.0 - (value / top_value).clamp(0.0, 1.0)) * (high - 2.0))
        })
        .collect()
}

/// A trace of a level, with what else moves with it dashed behind, and a card of its mean and limits.
#[allow(clippy::too_many_arguments)]
fn monitor(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, name: &str, code: &str, values: &[f64], second: (&str, &[f64])) {
    let (second_name, second_values) = second;
    let plot = chart_frame(ink, x, y, wide - CARD_WIDE - 8.0, high, name, Some(second_name));
    let (px, py, pw, ph) = plot;
    let half = round(py + 1.0 + (ph - 2.0) / 2.0);
    ink.block(px, half, pw, 1.0, "aqua", 0.1);
    ink.text(px + 4.0, half + 11.0, "50", "micro", "text_faint");
    // the line above which a level is amber, as on the columns
    let warn_edge = round(py + 1.0 + (1.0 - WARN_AT) * (ph - 2.0));
    ink.stroke(&[(px, warn_edge + 0.5), (px + pw, warn_edge + 0.5)], "warn", 0.85, 1.0, &[1.0, 3.0]);

    if second_values.len() > 1 {
        ink.stroke(&trace_points(second_values, plot, 1.0), "text_dim", 0.9, 1.0, &[4.0, 2.0]);
    }
    if values.len() > 1 {
        let points = trace_points(values, plot, 1.0);
        let last = points[points.len() - 1];
        let mut area = vec![(points[0].0, py + ph)];
        area.extend(points.iter().copied());
        area.push((last.0, py + ph));
        ink.fill_path(&Ink::path(&area, true), "aqua", 0.13);
        ink.stroke(&points, "aqua_hi", 1.0, 1.3, &[]);
        ink.block(last.0 - 3.0, last.1 - 2.0, 4.0, 4.0, "aqua_hi", 1.0);
    } else if values.is_empty() {
        centred(ink, px + pw / 2.0, py + ph / 2.0 + 4.0, "//NO SIGNAL", "micro", "text_faint");
    }

    let left = x + wide - CARD_WIDE;
    card(ink, left, y, CARD_WIDE, high, code);
    if !values.is_empty() {
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let peak = values.iter().copied().fold(f64::MIN, f64::max);
        let low = values.iter().copied().fold(f64::MAX, f64::min);
        ink.text(left + 10.0, y + 34.0, "MEAN", "micro", "text_faint");
        ink.run(left + CARD_WIDE - 9.0, y + 35.0, &[("[", "stat", "aqua", 1.0), (&percent(mean), "stat", "text", 1.0), ("]", "stat", "aqua", 0.0)], 1.0);
        ink.block(left + 10.0, y + 42.0, CARD_WIDE - 19.0, 1.0, "aqua", 0.3);
        ink.text(left + 10.0, y + 55.0, "PK", "micro", "text_faint");
        let peak_tint = level_colour(peak);
        ink.text(left + 26.0, y + 55.0, &percent(peak), "mono", if peak_tint == "aqua_hi" { "text" } else { peak_tint });
        ink.text(left + 52.0, y + 55.0, "LO", "micro", "text_faint");
        ink.text(left + 68.0, y + 55.0, &percent(low), "mono", "text_dim");
    }
}

/// A readout card: a flat block with one corner cut, its code in a tab.
fn card(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, code: &str) {
    ink.fill_path(&ink.notched(x, y, wide, high, 7.0, false), "slate1", 1.0);
    ink.stroke_path(&ink.notched_edge(x, y, wide, high, 7.0, false), "aqua", 0.3, ink.hair(), &[]);
    ink.tab(x, y, code, "slate3", "text");
}

/// The network link: what came down as bars above the line, what went up below it.
fn link(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, s: &Host) {
    let (down, up) = (&s.trends.down, &s.trends.up);
    let name = s.net.as_deref().unwrap_or("offline").to_uppercase();
    let plot = chart_frame(ink, x, y, wide - CARD_WIDE - 8.0, high, &format!("LINK {name}"), None);
    let (px, py, pw, ph) = plot;
    // bytes a second at the top of the scale
    let top = down.iter().chain(up.iter()).copied().fold(LINK_FLOOR, f64::max);
    let axis = round(py + ph * 0.62);
    ink.block(px, axis, pw, 1.0, "aqua", 0.35);
    ink.text(px + 4.0, py + 12.0, &format!("{}/S", rate(top).replace(' ', "")), "micro", "text_faint");
    let pitch = pw / (HISTORY as f64 - 1.0);
    for (values, colour, alpha, reach) in
        [(down, "aqua_hi", 0.95, -(axis - py - 3.0)), (up, "text_dim", 0.9, py + ph - axis - 3.0)]
    {
        for (n, value) in values.iter().enumerate() {
            let length = reach * (value / top).min(1.0);
            if length.abs() >= 0.5 {
                let left = px + pw - (values.len() - 1 - n) as f64 * pitch - 1.5;
                ink.block(left.max(px), axis.min(axis + length) + if length > 0.0 { 1.0 } else { 0.0 }, 2.2, length.abs(), colour, alpha);
            }
        }
    }
    let left = x + wide - CARD_WIDE;
    card(ink, left, y, CARD_WIDE, high, "LINK");
    for (line, (mark, value, colour)) in [("DN", s.net_down, "text"), ("UP", s.net_up, "text_dim")].into_iter().enumerate() {
        let base = y + 34.0 + line as f64 * 20.0;
        ink.text(left + 10.0, base, mark, "micro", "text_faint");
        right(ink, left + CARD_WIDE - 9.0, base, &rate(value).replace(' ', ""), "mono", colour);
    }
    ink.block(left + 10.0, y + 41.0, CARD_WIDE - 19.0, 1.0, "aqua", 0.3);
}
