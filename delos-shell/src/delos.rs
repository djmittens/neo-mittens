//! What the Delos surfaces share: the palette, the panel frame drawn from it
//! (and how that frame is built and undone), and the plumbing of a popup that
//! stays resident so that it appears at once: one process, reached over a
//! datagram socket.
//!
//! The frame is CSS background layers, as in powerplant/delos.py, which this
//! was ported from: GTK has no clip-path, so the cut corner is a gradient that
//! starts transparent and every line is its own layer. That is also what lets
//! the frame be animated: `assemble_css` moves and stretches the layers.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;

pub type Palette = HashMap<String, String>;

/// Used when the palette file is missing or lacks a colour.
const PALETTE_DEFAULTS: &[(&str, &str)] = &[
    ("dl_void", "#030709"),
    ("dl_glass", "#0d1b20"),
    ("dl_line_dim", "#1f4a4c"),
    ("dl_aqua", "#52ddd3"),
    ("dl_aqua_hi", "#a8fff4"),
    ("dl_flash", "#effffc"),
    ("dl_text", "#d2ece8"),
    ("dl_text_dim", "#86aeaa"),
    ("dl_text_faint", "#4f7471"),
    ("dl_ok", "#93e46a"),
    ("dl_warn", "#f4b740"),
    ("dl_fail", "#ff3d3a"),
    ("dl_idle", "#5d7f7e"),
    ("dl_busy", "#7fa8ff"),
];

/// The palette: delos/palette.css of this checkout (or the file `DELOS_PALETTE`
/// names), over the defaults.
pub fn load_palette() -> Palette {
    let mut palette: Palette =
        PALETTE_DEFAULTS.iter().map(|(name, colour)| (name.to_string(), colour.to_string())).collect();
    let file = std::env::var("DELOS_PALETTE")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../delos/palette.css").to_string());
    for line in fs::read_to_string(file).unwrap_or_default().lines() {
        let mut words = line.split_whitespace();
        if words.next() != Some("@define-color") {
            continue;
        }
        if let (Some(name), Some(colour)) = (words.next(), words.next()) {
            let colour = colour.trim_end_matches(';');
            if colour.len() == 7 && colour.starts_with('#') && colour[1..].chars().all(|c| c.is_ascii_hexdigit()) {
                palette.insert(name.to_string(), colour.to_string());
            }
        }
    }
    palette
}

/// "#rrggbb" as three levels from 0 to 1.
pub fn rgb(colour: &str) -> (f32, f32, f32) {
    let channel = |at: usize| u8::from_str_radix(colour.get(at..at + 2).unwrap_or("00"), 16).unwrap_or(0) as f32 / 255.0;
    (channel(1), channel(3), channel(5))
}

pub fn css_rgba(colour: &str, alpha: f64) -> String {
    let (red, green, blue) = rgb(colour);
    format!("rgba({}, {}, {}, {})", (red * 255.0).round(), (green * 255.0).round(), (blue * 255.0).round(), alpha)
}

/// `colour` with `share` of it replaced by `other`.
pub fn mix(colour: &str, other: &str, share: f64) -> String {
    let (a, b) = (rgb(colour), rgb(other));
    let blend = |a: f32, b: f32| ((a as f64 * (1.0 - share) + b as f64 * share) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", blend(a.0, b.0), blend(a.1, b.1), blend(a.2, b.2))
}

/// The background layers of a Delos panel, as (name, image, size, position)
/// when it stands: 1 px lines, bright ticks on three corners, the fourth cut.
/// The last two are "leaders": bright lines that only exist while a frame is
/// being drawn, like the head of a line that is being traced.
fn frame_layers(palette: &Palette, opacity: f64) -> Vec<(&'static str, String, &'static str, &'static str)> {
    let (tick, aqua) = (&palette["dl_aqua_hi"], &palette["dl_aqua"]);
    let (line, glass) = (css_rgba(aqua, 0.34), css_rgba(&palette["dl_glass"], opacity));
    let solid = format!("linear-gradient({tick}, {tick})");
    let plain = format!("linear-gradient({line}, {line})");
    vec![
        ("tick_tl_h", solid.clone(), "10px 1px", "0% 0%"),
        ("tick_tl_v", solid.clone(), "1px 10px", "0% 0%"),
        ("tick_bl_h", solid.clone(), "10px 1px", "0% 100%"),
        ("tick_bl_v", solid.clone(), "1px 10px", "0% 100%"),
        ("tick_br_h", solid.clone(), "10px 1px", "100% 100%"),
        ("tick_br_v", solid.clone(), "1px 10px", "100% 100%"),
        (
            "cut",
            format!("linear-gradient(45deg, transparent 8.5px, {aqua} 8.5px, {aqua} 9.9px, transparent 9.9px)"),
            "13px 13px",
            "100% 0%",
        ),
        ("top", format!("linear-gradient(to left, transparent 13px, {line} 13px)"), "100% 1px", "50% 0%"),
        ("right", format!("linear-gradient(to bottom, transparent 13px, {line} 13px)"), "1px 100%", "100% 50%"),
        ("left", plain.clone(), "1px 100%", "0% 50%"),
        ("bottom", plain, "100% 1px", "50% 100%"),
        ("fill", format!("linear-gradient(225deg, transparent 9.19px, {glass} 9.19px)"), "100% 100%", "50% 50%"),
        ("leader_a", solid.clone(), "0px 0px", "50% 50%"),
        ("leader_b", solid, "0px 0px", "50% 50%"),
    ]
}

/// The background properties that draw a Delos panel.
pub fn frame_css(palette: &Palette, opacity: f64) -> String {
    let layers = frame_layers(palette, opacity);
    let join = |pick: fn(&(&str, String, &str, &str)) -> String| layers.iter().map(pick).collect::<Vec<_>>().join(", ");
    format!(
        "background-image: {}; background-size: {}; background-position: {}; background-repeat: no-repeat;",
        join(|layer| layer.1.clone()),
        join(|layer| layer.2.to_string()),
        join(|layer| layer.3.to_string())
    )
}

/// How far into a build a frame's outline stands, as a percentage. Its glass
/// and what it holds arrive together then, at one stroke: the order the show
/// draws a panel in (a callout on the control room's map, episode 6: four
/// frames of outline growing out of its marker, then fill and text in one).
pub const STAND: f64 = 88.0;

type Stage = (f64, &'static [(&'static str, &'static str, &'static str)]);
/// Every layer's (size, position) at one moment of a build.
type Layers = HashMap<&'static str, (&'static str, &'static str)>;

/// How a frame is drawn, as (size, position) of each layer at the stages of
/// the build. A layer that a stage does not name keeps what it had.
///
/// "middle": a line draws out from the middle, then opens into the panel.
/// "edge" pulls the panel out of its right edge, as out of the panel standing
/// beside it; "edge-left" is its mirror image. The line being drawn is bright
/// (a leader); once the frame stands, the leaders draw back.
///
/// The stages are played at an even pace: GTK applies an easing curve to an
/// animation as a whole, not between each pair of stages, so the slowing-down
/// is in the stages themselves.
fn build(name: &str) -> &'static [Stage] {
    const MIDDLE: &[Stage] = &[
        (0.0, &[
            ("top", "0% 1px", "50% 50%"), ("bottom", "0% 1px", "50% 50%"),
            ("leader_a", "0% 1px", "50% 50%"), ("leader_b", "0% 1px", "50% 50%"),
            ("left", "1px 0%", "0% 50%"), ("right", "1px 0%", "100% 50%"),
            ("fill", "100% 0%", "50% 50%"),
            ("tick_tl_h", "0px 1px", "0% 50%"), ("tick_tl_v", "1px 0px", "0% 50%"),
            ("tick_bl_h", "0px 1px", "0% 50%"), ("tick_bl_v", "1px 0px", "0% 50%"),
            ("tick_br_h", "0px 1px", "100% 50%"), ("tick_br_v", "1px 0px", "100% 50%"),
            ("cut", "0px 0px", "100% 50%"),
        ]),
        (36.0, &[
            ("top", "100% 1px", "50% 50%"), ("bottom", "100% 1px", "50% 50%"),
            ("leader_a", "100% 1px", "50% 50%"), ("leader_b", "100% 1px", "50% 50%"),
            ("tick_tl_h", "10px 1px", "0% 50%"), ("tick_bl_h", "10px 1px", "0% 50%"),
            ("tick_br_h", "10px 1px", "100% 50%"),
        ]),
        (58.0, &[
            ("top", "100% 1px", "50% 12%"), ("bottom", "100% 1px", "50% 88%"),
            ("leader_a", "100% 1px", "50% 12%"), ("leader_b", "100% 1px", "50% 88%"),
            ("left", "1px 76%", "0% 50%"), ("right", "1px 76%", "100% 50%"),
            ("fill", "100% 76%", "50% 50%"),
            ("tick_tl_h", "10px 1px", "0% 12%"), ("tick_tl_v", "1px 10px", "0% 12%"),
            ("tick_bl_h", "10px 1px", "0% 88%"), ("tick_bl_v", "1px 10px", "0% 88%"),
            ("tick_br_h", "10px 1px", "100% 88%"), ("tick_br_v", "1px 10px", "100% 88%"),
            ("cut", "13px 13px", "100% 12%"),
        ]),
        (88.0, &[
            ("top", "100% 1px", "50% 0%"), ("bottom", "100% 1px", "50% 100%"),
            ("leader_a", "100% 1px", "50% 0%"), ("leader_b", "100% 1px", "50% 100%"),
            ("left", "1px 100%", "0% 50%"), ("right", "1px 100%", "100% 50%"),
            ("fill", "100% 100%", "50% 50%"),
            ("tick_tl_h", "10px 1px", "0% 0%"), ("tick_tl_v", "1px 10px", "0% 0%"),
            ("tick_bl_h", "10px 1px", "0% 100%"), ("tick_bl_v", "1px 10px", "0% 100%"),
            ("tick_br_h", "10px 1px", "100% 100%"), ("tick_br_v", "1px 10px", "100% 100%"),
            ("cut", "13px 13px", "100% 0%"),
        ]),
        (100.0, &[("leader_a", "0% 1px", "50% 0%"), ("leader_b", "0% 1px", "50% 100%")]),
    ];
    const EDGE: &[Stage] = &[
        (0.0, &[
            ("right", "1px 0%", "100% 50%"), ("leader_a", "1px 0%", "100% 50%"),
            ("leader_b", "0px 0px", "100% 50%"),
            ("top", "0% 1px", "100% 0%"), ("bottom", "0% 1px", "100% 100%"),
            ("left", "1px 0%", "100% 50%"), ("fill", "0% 100%", "100% 50%"),
            ("tick_tl_h", "0px 1px", "100% 0%"), ("tick_tl_v", "1px 0px", "100% 0%"),
            ("tick_bl_h", "0px 1px", "100% 100%"), ("tick_bl_v", "1px 0px", "100% 100%"),
            ("tick_br_h", "0px 1px", "100% 100%"), ("tick_br_v", "1px 0px", "100% 100%"),
            ("cut", "0px 0px", "100% 0%"),
        ]),
        (30.0, &[
            ("right", "1px 100%", "100% 50%"), ("leader_a", "1px 100%", "100% 50%"),
            ("left", "1px 100%", "100% 50%"),
            ("tick_br_h", "10px 1px", "100% 100%"), ("tick_br_v", "1px 10px", "100% 100%"),
            ("cut", "13px 13px", "100% 0%"),
            ("tick_tl_v", "1px 10px", "100% 0%"), ("tick_bl_v", "1px 10px", "100% 100%"),
        ]),
        (58.0, &[
            ("leader_a", "1px 100%", "24% 50%"), ("left", "1px 100%", "24% 50%"),
            ("top", "76% 1px", "100% 0%"), ("bottom", "76% 1px", "100% 100%"),
            ("fill", "76% 100%", "100% 50%"),
            ("tick_tl_h", "10px 1px", "24% 0%"), ("tick_tl_v", "1px 10px", "24% 0%"),
            ("tick_bl_h", "10px 1px", "24% 100%"), ("tick_bl_v", "1px 10px", "24% 100%"),
        ]),
        (88.0, &[
            ("leader_a", "1px 100%", "0% 50%"), ("left", "1px 100%", "0% 50%"),
            ("top", "100% 1px", "100% 0%"), ("bottom", "100% 1px", "100% 100%"),
            ("fill", "100% 100%", "100% 50%"),
            ("tick_tl_h", "10px 1px", "0% 0%"), ("tick_tl_v", "1px 10px", "0% 0%"),
            ("tick_bl_h", "10px 1px", "0% 100%"), ("tick_bl_v", "1px 10px", "0% 100%"),
        ]),
        (100.0, &[("leader_a", "1px 0%", "0% 50%")]),
    ];
    const EDGE_LEFT: &[Stage] = &[
        (0.0, &[
            ("left", "1px 0%", "0% 50%"), ("leader_a", "1px 0%", "0% 50%"),
            ("leader_b", "0px 0px", "0% 50%"),
            ("top", "0% 1px", "0% 0%"), ("bottom", "0% 1px", "0% 100%"),
            ("right", "1px 0%", "0% 50%"), ("fill", "0% 100%", "0% 50%"),
            ("tick_tl_h", "0px 1px", "0% 0%"), ("tick_tl_v", "1px 0px", "0% 0%"),
            ("tick_bl_h", "0px 1px", "0% 100%"), ("tick_bl_v", "1px 0px", "0% 100%"),
            ("tick_br_h", "0px 1px", "0% 100%"), ("tick_br_v", "1px 0px", "0% 100%"),
            ("cut", "0px 0px", "0% 0%"),
        ]),
        (30.0, &[
            ("left", "1px 100%", "0% 50%"), ("leader_a", "1px 100%", "0% 50%"),
            ("right", "1px 100%", "0% 50%"),
            ("tick_tl_h", "10px 1px", "0% 0%"), ("tick_tl_v", "1px 10px", "0% 0%"),
            ("tick_bl_h", "10px 1px", "0% 100%"), ("tick_bl_v", "1px 10px", "0% 100%"),
            ("tick_br_v", "1px 10px", "0% 100%"),
        ]),
        (58.0, &[
            ("leader_a", "1px 100%", "76% 50%"), ("right", "1px 100%", "76% 50%"),
            ("top", "76% 1px", "0% 0%"), ("bottom", "76% 1px", "0% 100%"),
            ("fill", "76% 100%", "0% 50%"),
            ("tick_br_h", "10px 1px", "76% 100%"), ("tick_br_v", "1px 10px", "76% 100%"),
            ("cut", "13px 13px", "76% 0%"),
        ]),
        (88.0, &[
            ("leader_a", "1px 100%", "100% 50%"), ("right", "1px 100%", "100% 50%"),
            ("top", "100% 1px", "0% 0%"), ("bottom", "100% 1px", "0% 100%"),
            ("fill", "100% 100%", "0% 50%"),
            ("tick_br_h", "10px 1px", "100% 100%"), ("tick_br_v", "1px 10px", "100% 100%"),
            ("cut", "13px 13px", "100% 0%"),
        ]),
        (100.0, &[("leader_a", "1px 0%", "100% 50%")]),
    ];
    match name {
        "middle" => MIDDLE,
        "edge" => EDGE,
        _ => EDGE_LEFT,
    }
}

/// How one frame is built and undone, in milliseconds.
pub struct Assembly<'a> {
    pub name: &'a str,
    pub build: &'a str,
    pub open_ms: f64,
    pub close_ms: f64,
    pub open_delay_ms: f64,
    pub close_delay_ms: f64,
    pub opacity: f64,
}

impl Assembly<'_> {
    /// When, into the opening, the frame stands and what it holds appears.
    pub fn content_ms(&self) -> f64 {
        self.open_delay_ms + self.open_ms * STAND / 100.0
    }
}

/// Keyframes and classes that draw a panel's frame, and undo it.
///
/// A Delos panel does not fade in and is never a white box: its outline is
/// drawn, line by line, and its glass and what it holds appear at one stroke
/// once it stands. Only the frame's own layers move; nothing is blurred,
/// scaled or made see-through, so this costs the renderer next to nothing.
///
/// The panel carries the class `opening` while it is drawn and `closing`
/// while it is undone, which is the same in reverse.
pub fn assemble_css(palette: &Palette, how: &Assembly) -> String {
    let layers = frame_layers(palette, how.opacity);
    let mut state: Layers = layers.iter().map(|layer| (layer.0, ("0px 0px", layer.3))).collect();
    let mut frames: Vec<(f64, Layers)> = Vec::new();
    for (percent, changes) in build(how.build) {
        for (key, size, position) in changes.iter() {
            state.insert(key, (size, position));
        }
        let mut stage = state.clone();
        let empty = ("0px 0px", stage["fill"].1);
        if *percent < STAND {
            stage.insert("fill", empty);
        } else if *percent == STAND {
            // the outline stands, still empty; the next moment it is glass
            let mut before = stage.clone();
            before.insert("fill", empty);
            frames.push((STAND - 0.01, before));
        }
        frames.push((*percent, stage));
    }
    let keyframes = |stages: &[(f64, Layers)]| {
        stages
            .iter()
            .map(|(percent, stage)| {
                let pick = |which: usize| {
                    layers
                        .iter()
                        .map(|layer| if which == 0 { stage[layer.0].0 } else { stage[layer.0].1 })
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                format!("{percent}% {{ background-size: {}; background-position: {}; }}", pick(0), pick(1))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let undone: Vec<_> =
        frames.iter().rev().map(|(percent, stage)| (((100.0 - percent) * 100.0).round() / 100.0, stage.clone())).collect();
    let name = how.name;
    format!(
        "@keyframes {name}-draw {{\n{draw}\n}}\n@keyframes {name}-undo {{\n{undo}\n}}\n\
         @keyframes delos-appear {{ from {{ opacity: 0; }} to {{ opacity: 1; }} }}\n\
         @keyframes delos-vanish {{ from {{ opacity: 0; }} to {{ opacity: 0; }} }}\n\
         .{name}.opening {{ animation: {name}-draw {open}ms linear {open_delay}ms backwards; }}\n\
         .{name}.closing {{ animation: {name}-undo {close}ms linear {close_delay}ms both; }}\n\
         /* what it holds simply appears, at its turn; nothing fades */\n\
         .{name}.opening > * {{ animation: delos-appear 1ms linear {content}ms both; }}\n\
         .{name}.closing > * {{ animation: delos-vanish 1ms linear both; }}\n",
        draw = keyframes(&frames),
        undo = keyframes(&undone),
        open = how.open_ms,
        open_delay = how.open_delay_ms,
        close = how.close_ms,
        close_delay = how.close_delay_ms,
        content = how.content_ms(),
    )
}

// ---- a resident process, reached over a datagram socket ---------------------

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })))
}

fn socket_path(name: &str) -> PathBuf {
    runtime_dir().join(format!("{name}.sock"))
}

/// Sends `message` to the resident process called `name`. False if there is none.
pub fn send(name: &str, message: &[u8]) -> bool {
    let Ok(socket) = UnixDatagram::unbound() else { return false };
    socket.set_nonblocking(true).is_ok() && socket.send_to(message, socket_path(name)).is_ok()
}

/// Makes this process the resident one called `name`.
///
/// Returns its socket, bound and non-blocking, or None when another process
/// already is it. A lock decides that, not the socket: several commands
/// racing to start the process (a held key) would otherwise each replace the
/// socket of the one before and leave it running but unreachable. The lock is
/// held for the life of the process.
pub fn claim(name: &str) -> Option<UnixDatagram> {
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(runtime_dir().join(format!("{name}.lock")))
        .ok()?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return None;
    }
    std::mem::forget(lock);
    let path = socket_path(name);
    let _ = fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path).ok()?;
    socket.set_nonblocking(true).ok()?;
    Some(socket)
}

/// The datagrams waiting on a resident process's socket.
pub fn messages(socket: &UnixDatagram) -> Vec<Vec<u8>> {
    let mut waiting = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match socket.recv(&mut buffer) {
            Ok(size) => waiting.push(buffer[..size].to_vec()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return waiting,
        }
    }
}
