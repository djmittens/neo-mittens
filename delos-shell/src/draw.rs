//! Draws the board's two telemetry panels, in the manner of the show's screens.
//!
//!   host panel    this machine: who it is, its four vitals, a dial of its
//!                 cores, its memory, disk and video memory as columns of
//!                 cells, and three monitors (CPU, GPU, the network link)
//!   fleet panel   who is at work: the Claude sessions here and the fleet's
//!                 workspaces as tiles on a bus, what the busy ones are doing,
//!                 the fleet's nodes as a honeycomb, and its services
//!
//! The forms are taken from the show's own stills (catalogued in the delos
//! repository's research/ANALYSIS.md), not invented: identity as a
//! lockup, vitals as `HR: 110`, the dial of Maeve's tablet, columns of cells
//! with their names turned on their side, a monitor as a trace under a
//! slanted tab beside a card of its mean and limits, many like things as
//! tiles on a bus, clusters as honeycombs.
//!
//! Every mark is read from the machine or the fleet. Each panel is drawn by
//! one function onto an Ink from plain data, so it can be rendered off screen
//! as well. A panel's function returns where its parts end, top to bottom:
//! a panel arrives part by part (wing.rs).

use gtk::prelude::*;

use crate::ink::{round, Ink, Live, Piece, TAU};
use crate::state::{self, amount, level_colour, rate, span, Fleet, Host, FAIL_AT, HISTORY, TREND_SECONDS, WARN_AT};

const PI: f64 = std::f64::consts::PI;

/// How a thing's state is drawn: (colour, share of it in the fill).
fn state_look(status: &str) -> (&'static str, f64) {
    match status {
        "busy" => ("busy", 0.26),    // at work
        "shell" => ("aqua", 0.16),   // waiting on something it started
        "waiting" => ("warn", 0.12), // waiting on you
        "fail" => ("fail", 0.0),     // broken: hatched
        _ => ("aqua", 0.0),          // idle: an outline
    }
}

fn right(ink: &Ink, x: f64, baseline: f64, string: &str, style: &str, colour: &str) -> f64 {
    ink.text_at(x, baseline, string, style, colour, 1.0, 1.0, None)
}

fn centred(ink: &Ink, x: f64, baseline: f64, string: &str, style: &str, colour: &str) -> f64 {
    ink.text_at(x, baseline, string, style, colour, 1.0, 0.5, None)
}

fn fitted(ink: &Ink, x: f64, baseline: f64, string: &str, style: &str, colour: &str, width: f64) -> f64 {
    ink.text_at(x, baseline, string, style, colour, 1.0, 0.0, Some(width))
}

// ---- pieces both panels share ------------------------------------------------

const IDENTITY_HIGH: f64 = 54.0;
const VITALS_HIGH: f64 = 36.0;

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
    y + IDENTITY_HIGH
}

/// One vital: (label, numeral, small print, colour).
type Reading = (String, String, String, &'static str);

/// The vitals, as the tablets set a host's: `HR: 110`, with small print under the label.
fn vitals(ink: &Ink, x: f64, y: f64, wide: f64, readings: &[Reading]) -> f64 {
    let lead: Vec<f64> = readings
        .iter()
        .map(|(label, _, small, _)| ink.measure(&format!("{label}:"), "vital").max(ink.measure(small, "micro")) + 8.0)
        .collect();
    let widths: Vec<f64> =
        readings.iter().enumerate().map(|(place, (_, numeral, _, _))| lead[place] + ink.measure(numeral, "numeral")).collect();
    let gap = (wide - widths.iter().sum::<f64>()) / (readings.len() as f64 - 1.0).max(1.0);
    let mut left = x;
    for (place, (label, numeral, small, colour)) in readings.iter().enumerate() {
        ink.text(round(left), y + 13.0, &format!("{label}:"), "vital", "text");
        ink.text(round(left), y + 27.0, small, "micro", "text_dim");
        ink.text(round(left + lead[place]), y + 28.0, numeral, "numeral", colour);
        left += widths[place] + gap;
    }
    ink.block(x, y + VITALS_HIGH + 6.0, wide, 1.0, "aqua", 0.14);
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

/// Draws the host panel. Returns where its parts end, top to bottom, the last at `high`.
pub fn draw_host(ink: &Ink, wide: f64, high: f64, s: &Host) -> Vec<f64> {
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
    let mut bands = vec![y + 6.0];
    y = vitals(ink, 0.0, y + 12.0, wide, &readings);
    bands.push(y + 6.0);

    y += 12.0;
    core_dial(ink, 0.0, y, DIAL, s);
    columns(ink, DIAL + 22.0, y, wide - DIAL - 22.0, s);
    y += DIAL + 14.0;
    bands.push(y - 7.0);
    bands.extend(monitors(ink, 0.0, y, wide, high - y, s));
    bands.push(high);
    bands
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
    ink.block(x, y + size - 9.0, 1.4, 9.0, "ok", 1.0);
    ink.text(x + 7.0, y + size - 1.0, "PEAK 60S", "micro", "text_faint");
    ink.ring(cx, cy, rim - 16.0, "aqua", 0.3, 1.0);
    ink.ring(cx, cy, 50.0, "aqua", 0.55, 1.0);
    for (core, load) in cores.iter().copied().enumerate() {
        let lit = if load >= 0.03 { (round(load * SEGMENTS as f64) as usize).min(SEGMENTS) } else { 0 };
        let tint = level_colour(load);
        let angle = spoke(core, count);
        ink.snapshot.save();
        ink.snapshot.translate(&gtk::graphene::Point::new(cx as f32, cy as f32));
        ink.snapshot.rotate(angle.to_degrees() as f32);
        for cell in 0..SEGMENTS {
            let (colour, alpha) = if cell < lit { (if tint == "aqua_hi" { "aqua" } else { tint }, 1.0) } else { ("aqua", 0.13) };
            ink.block(inner + cell as f64 * step, -cell_wide / 2.0, step - 1.6, cell_wide, colour, alpha);
        }
        let held = (round(peaks[core] * SEGMENTS as f64) as usize).min(SEGMENTS);
        if held > lit {
            ink.block(inner + held as f64 * step - 2.6, -cell_wide / 2.0, 1.4, cell_wide, "ok", 0.9);
        }
        // the dot on the inner ring
        if load >= 0.5 {
            ink.dot(58.0, 0.0, 2.1, "aqua_hi", 1.0);
        } else {
            ink.ring(58.0, 0.0, 2.1, "aqua", 0.5, 1.0);
        }
        ink.snapshot.restore();
        let number_at = rim - 7.0;
        centred(
            ink, cx + number_at * angle.cos(), cy + number_at * angle.sin() + 3.5, &format!("{core:02}"), "micro",
            if core == busiest { "aqua_hi" } else { "text_faint" },
        );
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
/// on one time ruler. Returns where the first two end.
fn monitors(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, s: &Host) -> Vec<f64> {
    let gap = 10.0;
    let each = ((high - RULER_HIGH - 2.0 * gap) / 3.0).clamp(MONITOR_LOW, MONITOR_HIGH).floor();
    let chart_wide = wide - CARD_WIDE - 8.0;
    let none: Vec<f64> = Vec::new();
    let mut y = y;
    monitor(ink, x, y, wide, each, "CPU LOAD", "CPU", &s.trends.cpu, ("MEM", &s.trends.mem));
    y += each + gap;
    let mut ends = vec![y - gap / 2.0];
    if s.gpu.present() {
        monitor(ink, x, y, wide, each, "GPU LOAD", "GPU", &s.trends.gpu, ("VRAM", &s.trends.vram));
    } else {
        monitor(ink, x, y, wide, each, "GPU LOAD", "GPU", &none, ("VRAM", &none));
    }
    y += each + gap;
    ends.push(y - gap / 2.0);
    link(ink, x, y, wide, each, s);
    y += each;
    // the ruler the three share: a tick a minute
    let minutes = minutes();
    for minute in 0..=minutes {
        let tick = round(x + chart_wide - minute as f64 * chart_wide / minutes as f64);
        ink.block(tick.min(x + chart_wide - 1.0), y + 2.0, 1.0, if minute % 5 == 0 { 5.0 } else { 3.0 }, "aqua", 0.5);
    }
    right(ink, x + chart_wide, y + 15.0, "NOW", "micro", "text_dim");
    centred(ink, x + chart_wide / 2.0, y + 15.0, &format!("-{}M", minutes / 2), "micro", "text_faint");
    ink.text(x, y + 15.0, &format!("-{minutes}M"), "micro", "text_faint");
    ends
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
    ink.fill_path(&Ink::notched(x, y, wide, high, 7.0, false), "slate1", 1.0);
    ink.stroke_path(&Ink::notched(x + 0.5, y + 0.5, wide - 1.0, high - 1.0, 7.0, false), "aqua", 0.3, 1.0, &[]);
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

// ---- the fleet panel ------------------------------------------------------------

const TILE_HIGH: f64 = 50.0;
const TILE_GAP: f64 = 6.0;
const TILES_ACROSS: usize = 6;
const BUS_INDENT: f64 = 22.0;
const AT_WORK_ROWS: usize = 4;
const READOUT_HIGH: f64 = 36.0;
const CLUSTER_HIGH: f64 = 150.0;

/// One session or workspace, as its tile and its readout show it.
struct Tile {
    tag: String,
    id: String,
    status: &'static str,
    state: String,
    held: f64,
    name: String,
    about: String,
}

fn joined(parts: &[&str], with: &str) -> String {
    parts.iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join(with)
}

/// The tiles of the fleet panel: for the sessions and for the workspaces.
fn units_of(s: &Fleet) -> (Vec<Tile>, Vec<Tile>) {
    let sessions = s
        .sessions
        .iter()
        .map(|session| {
            // a session's tag and ID: `neo-mittens-08` is NEO-MITTENS, 08
            let name = &session.name;
            let (tag, id) = match name.rsplit_once('-') {
                Some((head, tail)) if !tail.is_empty() && tail.chars().count() <= 3 => (head.to_uppercase(), tail.to_uppercase()),
                _ => (name.to_uppercase(), name.chars().take(2).collect::<String>().to_uppercase()),
            };
            let status = match session.status.as_str() {
                "busy" => "busy",
                "shell" => "shell",
                "waiting" => "waiting",
                "fail" => "fail",
                _ => "idle",
            };
            Tile {
                tag,
                id,
                status,
                state: if session.status == "waiting" { "ON YOU".into() } else { session.status.to_uppercase() },
                held: session.held,
                name: name.to_uppercase(),
                about: joined(&[&session.title, &session.doing], "  ›  "),
            }
        })
        .collect();
    let workspaces = s
        .workspaces
        .iter()
        .map(|unit| {
            let status = match unit.state.as_str() {
                "working" => "busy",
                "error" => "fail",
                "blocked" => "waiting",
                "waiting_slot" => "shell",
                _ => "idle",
            };
            let state = match (unit.step, unit.state.as_str()) {
                (Some(step), _) if step != 0 && status == "busy" => format!("STEP{step}"),
                (_, "no_turn") => "IDLE".into(),
                (_, "waiting_slot") => "QUEUED".into(),
                (_, "blocked") => "HELD".into(),
                (_, "working") => "BUSY".into(),
                (_, other) => other.to_uppercase(),
            };
            let doing = joined(&[&unit.tool, &unit.arg], " ");
            let mason = if unit.mason.is_empty() { "?".to_string() } else { unit.mason.to_uppercase() };
            let id = unit.ident.clone().filter(|ident| !ident.is_empty()).unwrap_or_else(|| "--".into());
            Tile {
                name: format!("{mason} {}{id}", if unit.ticket.unwrap_or(0) != 0 { "#" } else { "" }),
                tag: mason,
                id,
                status,
                state,
                held: unit.held,
                about: joined(&[&unit.repo, &doing], "  ›  "),
            }
        })
        .collect();
    (sessions, workspaces)
}

fn rows_for(count: usize) -> f64 {
    count.div_ceil(TILES_ACROSS).max(1) as f64
}

/// The units that are not idle: the busy first, then the broken, those waiting on you, those in a shell.
fn at_work<'a>(units: impl Iterator<Item = &'a Tile>) -> Vec<&'a Tile> {
    let order = ["busy", "fail", "waiting", "shell"];
    let mut found: Vec<&Tile> = units.filter(|unit| order.contains(&unit.status)).collect();
    found.sort_by_key(|unit| order.iter().position(|status| *status == unit.status));
    found
}

/// The least height the fleet panel needs for what it has to show.
pub fn fleet_height(s: &Fleet) -> f64 {
    let (sessions, workspaces) = units_of(s);
    let mut high = IDENTITY_HIGH + 12.0 + VITALS_HIGH + 7.0 + 14.0;
    high += 12.0 + 22.0 + rows_for(sessions.len()) * (TILE_HIGH + TILE_GAP);
    if !workspaces.is_empty() {
        high += 8.0 + 22.0 + rows_for(workspaces.len()) * (TILE_HIGH + TILE_GAP);
    }
    let working = at_work(sessions.iter().chain(workspaces.iter())).len();
    high += 12.0 + 16.0 + working.clamp(1, AT_WORK_ROWS) as f64 * READOUT_HIGH;
    high + 14.0 + CLUSTER_HIGH
}

/// Draws the fleet panel. Returns where its parts end, top to bottom, the last at `high`.
pub fn draw_fleet(ink: &Ink, wide: f64, high: f64, s: &Fleet, blink_on: bool) -> Vec<f64> {
    let fleet = &s.fleet;
    let (sessions, workspaces) = units_of(s);
    let working = workspaces.iter().filter(|unit| unit.status == "busy").count();
    let host = fleet.host.as_deref().unwrap_or("FLEET").to_uppercase();

    let (name, state, state_colour) = match (fleet.reachable, &fleet.shift) {
        (None, _) => ("LOCAL".to_string(), "NO FLEET".to_string(), "idle"),
        (Some(false), _) => (host, "UNREACHABLE".to_string(), "fail"),
        (_, None) => (host, "ASKING".to_string(), "idle"),
        (_, Some(shift)) if !shift.loaded => (host, "NO SHIFT".to_string(), "idle"),
        (_, Some(shift)) if shift.paused => (host, "PAUSED".to_string(), "warn"),
        (_, Some(shift)) => (host, shift.name.as_deref().unwrap_or("SHIFT").to_uppercase(), "ok"),
    };
    let node = s.node.to_uppercase();
    let note = match &fleet.agent {
        Some(agent) if agent.active => format!("//NODE {node} ONLINE {}", span(agent.up).to_uppercase()),
        Some(agent) => format!("//NODE {node} AGENT {}", agent.state.to_uppercase()),
        None => String::new(),
    };
    let mut rows = Vec::new();
    if fleet.reachable == Some(true) {
        rows = vec![
            ("NODES", fleet.nodes.len().to_string()),
            ("VRAM FREE", fleet.vram_free.clone().filter(|free| !free.is_empty()).unwrap_or_else(|| "--".into())),
            ("BUILD", fleet.version.clone().filter(|version| !version.is_empty()).unwrap_or_else(|| "--".into()).to_uppercase()),
        ];
    }
    let path = if fleet.reachable.is_some() { format!("WARDEN/{name}") } else { "CLAUDE/SESSIONS".to_string() };
    let mut y = identity(ink, 0.0, 0.0, wide, &path, &note, ("FLEET", "LINK"), &name, &state, state_colour, &rows);
    let mut bands = vec![y + 6.0];

    if fleet.reachable.is_none() {
        // no fleet: the vitals are the sessions'
        let count = |status: &str| format!("{:02}", sessions.iter().filter(|unit| unit.status == status).count());
        let waiting = count("waiting");
        y = vitals(ink, 0.0, y + 12.0, wide, &[
            ("SESSIONS".into(), format!("{:02}", sessions.len()), "ON THIS HOST".into(), "aqua_hi"),
            ("BUSY".into(), count("busy"), "AT WORK".into(), "aqua_hi"),
            ("SHELL".into(), count("shell"), "IN A COMMAND".into(), "aqua_hi"),
            ("WAITING".into(), waiting.clone(), "ON YOU".into(), if waiting != "00" { "warn" } else { "aqua_hi" }),
        ]);
        bands.push(y + 7.0);
        y = bus(ink, 0.0, y + 14.0, wide, s, &sessions, &workspaces, blink_on);
        let room = ((high - y - 28.0) / READOUT_HIGH).floor().max(1.0) as usize;
        readouts(ink, 0.0, y + 12.0, wide, &at_work(sessions.iter()), room);
        bands.extend([y + 6.0, high]);
        return bands;
    }
    let shift = fleet.shift.clone().unwrap_or_default();
    let old = shift.age.filter(|age| *age != 0.0).map(|age| format!("{} OLD", span(age).to_uppercase()));
    let mut readings: Vec<Reading> = if shift.loaded {
        vec![
            ("MASONS".into(), format!("{:02}", shift.masons), old.clone().unwrap_or_else(|| format!("{working} AT WORK")), "aqua_hi"),
            ("QUEUE".into(), format!("{:02}", shift.queued), old.clone().unwrap_or_else(|| "PLANNED".into()), "aqua_hi"),
            ("CLOSED".into(), format!("{:02}", shift.closed), old.clone().unwrap_or_else(|| "THIS SHIFT".into()), "aqua_hi"),
        ]
    } else {
        ["MASONS", "QUEUE", "CLOSED"].iter().map(|label| (label.to_string(), "--".to_string(), String::new(), "text_faint")).collect()
    };
    match &fleet.needs {
        None => readings.push((
            "NEEDS".into(),
            "--".into(),
            if fleet.reachable == Some(true) { "ASKING".into() } else { String::new() },
            "text_faint",
        )),
        Some(needs) => {
            let small = match (needs.age.filter(|age| *age != 0.0), needs.kinds.first()) {
                (Some(age), _) => format!("{} OLD", span(age).to_uppercase()),
                (None, Some((kind, count))) => format!("{count} {}", kind.to_uppercase()).chars().take(12).collect(),
                (None, None) => "CLEAR".into(),
            };
            readings.push(("NEEDS".into(), format!("{:02}", needs.total), small, if needs.total > 0 { "warn" } else { "aqua_hi" }));
        }
    }
    y = vitals(ink, 0.0, y + 12.0, wide, &readings);
    bands.push(y + 7.0);

    y = bus(ink, 0.0, y + 14.0, wide, s, &sessions, &workspaces, blink_on);
    bands.push(y + 6.0);
    let room = ((high - CLUSTER_HIGH - 14.0 - (y + 12.0) - 16.0) / READOUT_HIGH).floor().max(1.0) as usize;
    y = readouts(ink, 0.0, y + 12.0, wide, &at_work(sessions.iter().chain(workspaces.iter())), room);
    let top = (y + 14.0).max(high - CLUSTER_HIGH);
    cluster(ink, 0.0, top, wide, CLUSTER_HIGH, s);
    bands.extend([top - 7.0, high]);
    bands
}

/// The sessions and the workspaces as tiles on a bus: a block each, hung from one trunk.
#[allow(clippy::too_many_arguments)]
fn bus(ink: &Ink, x: f64, y: f64, wide: f64, s: &Fleet, sessions: &[Tile], workspaces: &[Tile], blink_on: bool) -> f64 {
    let trunk = x + 6.0;
    ink.block(x + 3.0, y + 5.0, wide - 6.0, 2.0, "aqua", 1.0);
    for end in [trunk, x + wide - 6.0] {
        ink.node(end, y + 6.0, 7.0, "aqua_hi");
    }
    let local = if s.node.is_empty() { "LOCAL" } else { &s.node };
    let mut blocks: Vec<(&str, &str, &[Tile])> = vec![(local, "SESSIONS", sessions)];
    if !workspaces.is_empty() {
        blocks.push((s.fleet.host.as_deref().filter(|host| !host.is_empty()).unwrap_or("FLEET"), "WORKSPACES", workspaces));
    }
    let mut at = y + 12.0;
    let mut last_stub = at;
    for (block, unit, tiles) in blocks {
        at += 4.0;
        let mut left = x + BUS_INDENT;
        left += ink.tab(left, at, "BLOCK", "slate2", "text_dim") + 6.0;
        left += ink.text(left, at + 11.0, &block.to_uppercase(), "name", "text");
        ink.text(left, at + 11.0, &format!("/{unit}"), "name", "text_dim");
        let mut tally: Vec<(String, &str)> = Vec::new();
        for (status, word) in [("busy", "BUSY"), ("shell", "SHELL"), ("waiting", "WAIT"), ("fail", "FAILED"), ("idle", "IDLE")] {
            let count = tiles.iter().filter(|tile| tile.status == status).count();
            if count > 0 {
                tally.push((format!("//{count} {word}"), if status == "idle" { "text_faint" } else { state_look(status).0 }));
            }
        }
        if !tally.is_empty() {
            let last = tally.len() - 1;
            let pieces: Vec<Piece> = tally
                .iter()
                .enumerate()
                .map(|(place, (string, colour))| (string.as_str(), "micro", *colour, if place == last { 0.0 } else { 9.0 }))
                .collect();
            ink.run(x + wide, at + 11.0, &pieces, 1.0);
        }
        at += 18.0;
        let tile_wide = (wide - BUS_INDENT - (TILES_ACROSS as f64 - 1.0) * TILE_GAP) / TILES_ACROSS as f64;
        let shown = &tiles[..tiles.len().min(TILES_ACROSS * 3)];
        for (place, tile) in shown.iter().enumerate() {
            let (column, row) = (place % TILES_ACROSS, place / TILES_ACROSS);
            let top = at + row as f64 * (TILE_HIGH + TILE_GAP);
            if column == 0 {
                last_stub = top + (TILE_HIGH / 2.0).floor();
                ink.block(trunk, last_stub, BUS_INDENT - 6.0, 1.0, "aqua", 0.8);
                ink.node(trunk, last_stub + 0.5, 5.0, "aqua_hi");
            }
            unit_tile(ink, round(x + BUS_INDENT + column as f64 * (tile_wide + TILE_GAP)), top, round(tile_wide), TILE_HIGH, tile, blink_on);
        }
        if tiles.is_empty() {
            ink.text(x + BUS_INDENT, at + 20.0, "//NONE RUNNING", "micro", "text_faint");
        }
        at += rows_for(shown.len()) * (TILE_HIGH + TILE_GAP);
    }
    ink.block(trunk - 0.5, y + 6.0, 1.5, last_stub - y - 6.0, "aqua", 0.8);
    at
}

/// One session or workspace: its tag, its ID large, its state and how long it has held.
fn unit_tile(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, tile: &Tile, blink_on: bool) {
    let (colour, fill) = state_look(tile.status);
    let idle = tile.status == "idle";
    if fill > 0.0 {
        ink.fill_path(&Ink::notched(x, y, wide, high, 7.0, true), &ink.mixed(colour, fill), 1.0);
    }
    if tile.status == "fail" {
        ink.hatch(x + 1.0, y + 1.0, wide - 2.0, high - 2.0, "fail", 0.45);
    }
    ink.stroke_path(&Ink::notched(x + 0.5, y + 0.5, wide - 1.0, high - 1.0, 7.0, true), colour, if idle { 0.24 } else { 0.95 }, 1.0, &[]);
    if !idle {
        // a strong left edge, as a thing that is live has
        ink.block(x, y, 2.0, high, colour, 1.0);
    }
    fitted(ink, x + 7.0, y + 13.0, &tile.tag, "micro", if idle { "text_faint" } else { "text_dim" }, wide - 22.0);
    if tile.status == "busy" {
        match &ink.live {
            Some(live) => live.borrow_mut().push(Live::Mark { x: x + wide - 19.0, y: y + 6.0, size: 5.0, colour: colour.to_string() }),
            None if blink_on => ink.block(x + wide - 19.0, y + 6.0, 5.0, 5.0, colour, 1.0),
            None => {}
        }
    }
    ink.text(x + 7.0, y + 33.0, &tile.id, "ident", if idle { "text_faint" } else if fill > 0.0 { "text" } else { colour });
    right(ink, x + wide - 6.0, y + high - 6.0, &span(tile.held).to_uppercase(), "micro", if idle { "text_faint" } else { colour });
    ink.text(x + 7.0, y + high - 6.0, &tile.state, "micro", if idle { "text_faint" } else { colour });
}

/// What each unit that is not idle is doing: its ID in a chip, its name, its state, the step in hand.
fn readouts(ink: &Ink, x: f64, y: f64, wide: f64, units: &[&Tile], room: usize) -> f64 {
    let shown = &units[..units.len().min(room)];
    let tab_wide = ink.tab(x, y, "ACTIVE", "slate3", "text");
    ink.block(x, y + 14.0, wide, 1.0, "slate3", 1.0);
    ink.run(x + tab_wide + 8.0, y + 11.0, &[("[", "micro", "aqua", 3.0), (&format!("{:02}", units.len()), "micro", "text", 3.0), ("]", "micro", "aqua", 0.0)], 0.0);
    if units.len() > shown.len() {
        right(ink, x + wide, y + 11.0, &format!("//{} MORE", units.len() - shown.len()), "micro", "text_faint");
    }
    let mut y = y + 16.0;
    if shown.is_empty() {
        ink.text(x, y + 22.0, "//EVERY UNIT IDLE", "micro", "text_faint");
        return y + READOUT_HIGH;
    }
    for unit in shown {
        let colour = state_look(unit.status).0;
        let chip_wide = (ink.measure(&unit.id, "tab") + 10.0).max(24.0);
        ink.block(x, y + 6.0, chip_wide, 14.0, colour, 1.0);
        centred(ink, x + chip_wide / 2.0, y + 17.0, &unit.id, "tab", "void");
        fitted(ink, x + chip_wide + 9.0, y + 17.0, &unit.name, "name", "text", wide - chip_wide - 130.0);
        right(ink, x + wide, y + 17.0, &format!("//{} {}", unit.state, span(unit.held).to_uppercase()), "micro", colour);
        ink.block(x + chip_wide / 2.0, y + 20.0, 1.0, 9.0, colour, 0.7);
        ink.block(x + chip_wide / 2.0, y + 28.0, chip_wide / 2.0 + 4.0, 1.0, colour, 0.7);
        fitted(ink, x + chip_wide + 9.0, y + 32.0, if unit.about.is_empty() { "—" } else { &unit.about }, "mono", "text_dim", wide - chip_wide - 9.0);
        y += READOUT_HIGH;
    }
    y
}

/// The fleet's nodes as a honeycomb round the foreman, and the services as flat tiles beside it.
fn cluster(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, s: &Fleet) {
    let fleet = &s.fleet;
    let tab_wide = ink.tab(x, y, "CLUSTER", "slate3", "text");
    ink.block(x, y + 14.0, wide, 1.0, "slate3", 1.0);
    if fleet.reachable == Some(true) {
        let down = fleet.nodes.iter().flat_map(|node| node.runtimes.iter()).filter(|(_, ok, _)| !ok).count();
        let words =
            if down > 0 { format!("//{down} RUNTIME{} DOWN", if down == 1 { "" } else { "S" }) } else { "//EVERY RUNTIME READY".to_string() };
        ink.text(x + tab_wide + 8.0, y + 11.0, &words, "micro", if down > 0 { "fail" } else { "text_faint" });
    }
    let comb_wide = 258.0; // a node on each side of the foreman, each with its chips beyond it
    honeycomb(ink, x, y + 18.0, comb_wide, high - 18.0, s);
    services(ink, x + comb_wide + 10.0, y + 22.0, wide - comb_wide - 10.0, high - 22.0, s);
}

fn runtime_code(runtime: &str) -> String {
    match runtime {
        "comfyui" => "CMF".into(),
        "llama" => "LLM".into(),
        "tunnel" => "TUN".into(),
        other => other.chars().take(3).collect::<String>().to_uppercase(),
    }
}

fn honeycomb(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, s: &Fleet) {
    let fleet = &s.fleet;
    let (cx, cy) = (x + wide / 2.0, y + (high - 22.0) / 2.0 + 2.0);
    let (big, small) = (27.0, 13.5);
    match fleet.reachable {
        None => {
            ink.text(x, y + 20.0, "//THIS MACHINE IS IN NO FLEET", "micro", "text_faint");
            return;
        }
        Some(false) => {
            ink.stroke_path(&Ink::hexagon(cx, cy, big), "fail", 0.9, 1.2, &[]);
            ink.hatch(cx - big, cy - big, big * 2.0, big * 2.0, "fail", 0.25);
            centred(ink, cx, cy + 3.5, "FOREMAN", "micro", "fail");
            let error = fleet.error.as_deref().filter(|error| !error.is_empty()).unwrap_or("UNREACHABLE").to_uppercase();
            fitted(ink, x, y + high - 6.0, &format!("//{error}"), "micro", "fail", wide);
            return;
        }
        Some(true) => {}
    }

    // the foreman in the middle
    ink.fill_path(&Ink::hexagon(cx, cy, big), "slate3", 1.0);
    centred(ink, cx, cy - 1.0, "FOREMAN", "micro", "text");
    centred(ink, cx, cy + 10.0, if fleet.ok { "OK" } else { "DEGRADED" }, "micro", if fleet.ok { "ok" } else { "warn" });
    // its nodes beside it: this machine on the left, the next on the right, more above and below
    let mut ordered: Vec<&state::Node> = fleet.nodes.iter().collect();
    ordered.sort_by_key(|node| node.name != s.node);
    let reach = big * 2.0 + 14.0;
    let slots = [(-reach, 0.0), (reach, 0.0), (0.0, -big * 1.9), (0.0, big * 1.9)];
    let mut trouble: Option<(&str, &str, &str)> = None;
    for ((dx, dy), node) in slots.iter().zip(ordered) {
        let (nx, ny) = (cx + dx, cy + dy);
        let mine = node.name == s.node;
        if *dx != 0.0 {
            ink.block(cx.min(nx) + big, cy - 1.0, reach - 2.0 * big, 2.0, "aqua", 0.85);
        }
        ink.fill_path(&Ink::hexagon(nx, ny, big), "slate2", 1.0);
        ink.stroke_path(
            &Ink::hexagon(nx, ny, big - 0.5), if mine { "text" } else { "aqua" }, if mine { 0.95 } else { 0.55 },
            if mine { 1.4 } else { 1.0 }, &[],
        );
        ink.text_at(nx, ny - 1.0, &node.name.to_uppercase(), "micro", "text", 1.0, 0.5, Some(big * 1.7));
        let holder = node.holder.as_deref().filter(|holder| !holder.is_empty());
        ink.text_at(
            nx, ny + 10.0, &holder.unwrap_or("GPU FREE").to_uppercase(), "micro",
            if holder.is_some() { "busy" } else { "text_faint" }, 1.0, 0.5, Some(big * 1.6),
        );
        // its runtimes as chips on its far side
        let outward = if *dx < 0.0 { -1.0 } else { 1.0 };
        let runtimes = &node.runtimes[..node.runtimes.len().min(3)];
        for (index, (runtime, ok, reason)) in runtimes.iter().enumerate() {
            let offset = (index as f64 - (runtimes.len() as f64 - 1.0) / 2.0) * (small * 2.0 + 3.0);
            let (rx, ry) = (nx + outward * (big + small + 5.0), ny + offset);
            ink.fill_path(&Ink::hexagon(rx, ry, small), if *ok { "slate2" } else { "fail" }, if *ok { 1.0 } else { 0.9 });
            ink.stroke_path(&Ink::hexagon(rx, ry, small - 0.5), if *ok { "aqua" } else { "fail" }, if *ok { 0.6 } else { 1.0 }, 1.0, &[]);
            centred(ink, rx, ry + 3.5, &runtime_code(runtime), "micro", if *ok { "text" } else { "void" });
            if !ok && trouble.is_none() {
                trouble = Some((&node.name, runtime, reason));
            }
        }
    }
    if let Some((node, runtime, reason)) = trouble {
        let what = format!("//{}/{} NOT READY", node.to_uppercase(), runtime.to_uppercase());
        let why: String = reason.to_uppercase().chars().take(28).collect();
        ink.run(x, y + high - 6.0, &[(&what, "micro", "fail", 8.0), (&why, "micro", "text_dim", 0.0)], 0.0);
    } else if fleet.nodes.is_empty() {
        ink.text(x, y + high - 6.0, "//NO NODE ENROLLED", "micro", "text_faint");
    }
}

/// A service's tile: (caption, value, small print, tint, a gauge's level and ceiling).
type ServiceTile = (&'static str, String, String, Option<&'static str>, Option<(f64, f64)>);

/// CI, the local model, the GPU queue and the providers' quota: a mosaic of flat tiles.
fn services(ink: &Ink, x: f64, y: f64, wide: f64, high: f64, s: &Fleet) {
    let fleet = &s.fleet;
    let mut tiles: Vec<ServiceTile> = Vec::new();
    if let Some(ci) = &fleet.ci {
        let value = if ci.is_empty() { "IDLE".to_string() } else { format!("{} JOB{}", ci.len(), if ci.len() == 1 { "" } else { "S" }) };
        let small = ci.first().map_or("THIS NODE".to_string(), |job| job.to_uppercase());
        tiles.push(("CI", value, small, (!ci.is_empty()).then_some("busy"), None));
    }
    if let Some(llm) = &fleet.llm {
        tiles.push((
            "LLM",
            format!("{:.0} TOK/S", llm.speed),
            format!("{} IN {}M", llm.answers, llm.window),
            (llm.last < 60.0).then_some("busy"),
            None,
        ));
    }
    if fleet.reachable == Some(true) {
        let (leases, waiting) = (fleet.leases, fleet.waiting);
        tiles.push((
            "GPU",
            format!("{leases} LEASE{}", if leases == 1 { "" } else { "S" }),
            if waiting > 0 { format!("{waiting} WAITING") } else { "NONE WAITING".into() },
            (leases > 0 || waiting > 0).then_some("busy"),
            None,
        ));
    }
    if let Some((provider, used, ceiling)) = fleet.quota.first() {
        let level = used / 100.0;
        let tint = if level >= FAIL_AT { Some("fail") } else if level >= WARN_AT { Some("warn") } else { None };
        tiles.push(("QUOTA", format!("{used:.0}%"), provider.to_uppercase(), tint, Some((level, *ceiling))));
    }
    let gap = 6.0;
    let (tile_wide, tile_high) = ((wide - gap) / 2.0, (high - gap - 2.0) / 2.0);
    for (place, (caption, value, small, tint, gauge)) in tiles.iter().take(4).enumerate() {
        let left = round(x + (place % 2) as f64 * (tile_wide + gap));
        let top = round(y + (place / 2) as f64 * (tile_high + gap));
        let fill = tint.map_or("slate1".to_string(), |tint| ink.mixed(tint, 0.17));
        ink.block(left, top, round(tile_wide), round(tile_high), &fill, 1.0);
        if let Some(tint) = tint {
            ink.block(left, top, 2.0, round(tile_high), tint, 1.0);
        }
        ink.text(left + 8.0, top + 13.0, caption, "micro", "text_dim");
        ink.text(left + 8.0, top + 31.0, value, "name", "text");
        if let Some((level, ceiling)) = gauge {
            let cells = 10;
            let cell_wide = (tile_wide - 16.0 - 9.0 * 2.0) / 10.0;
            for cell in 0..cells {
                let lit = (cell as f64) < round(level * cells as f64);
                ink.block(left + 8.0 + cell as f64 * (cell_wide + 2.0), top + tile_high - 16.0, cell_wide, 4.0, "aqua", if lit { 1.0 } else { 0.18 });
            }
            ink.block(left + 8.0 + ceiling * (tile_wide - 16.0), top + tile_high - 19.0, 1.0, 10.0, "warn", 1.0);
            right(ink, left + tile_wide - 8.0, top + 13.0, small, "micro", "text_faint");
        } else {
            fitted(ink, left + 8.0, top + tile_high - 8.0, small, "micro", "text_faint", tile_wide - 14.0);
        }
    }
}
