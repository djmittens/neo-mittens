//! What the Delos surfaces share: the palette, the panel frame drawn from it,
//! and the plumbing of a popup that stays resident so that it appears at once:
//! one process, reached over a datagram socket. How a panel comes on screen
//! and goes is unroll.rs.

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

/// The background properties that draw a Delos panel: hairlines, bright ticks
/// on three corners, the fourth cut. GTK has no clip-path, so the cut corner is
/// a gradient that starts transparent and every line is a layer of its own.
pub fn frame_css(palette: &Palette, opacity: f64) -> String {
    let (tick, aqua) = (&palette["dl_aqua_hi"], &palette["dl_aqua"]);
    let (line, glass) = (css_rgba(aqua, 0.34), css_rgba(&palette["dl_glass"], opacity));
    let solid = format!("linear-gradient({tick}, {tick})");
    let plain = format!("linear-gradient({line}, {line})");
    // (image, size, position), the topmost first
    let layers = [
        (solid.clone(), "10px 1px", "0% 0%"),
        (solid.clone(), "1px 10px", "0% 0%"),
        (solid.clone(), "10px 1px", "0% 100%"),
        (solid.clone(), "1px 10px", "0% 100%"),
        (solid.clone(), "10px 1px", "100% 100%"),
        (solid, "1px 10px", "100% 100%"),
        (format!("linear-gradient(45deg, transparent 8.5px, {aqua} 8.5px, {aqua} 9.9px, transparent 9.9px)"), "13px 13px", "100% 0%"),
        (format!("linear-gradient(to left, transparent 13px, {line} 13px)"), "100% 1px", "50% 0%"),
        (format!("linear-gradient(to bottom, transparent 13px, {line} 13px)"), "1px 100%", "100% 50%"),
        (plain.clone(), "1px 100%", "0% 50%"),
        (plain, "100% 1px", "50% 100%"),
        (format!("linear-gradient(225deg, transparent 9.19px, {glass} 9.19px)"), "100% 100%", "50% 50%"),
    ];
    let join = |pick: fn(&(String, &str, &str)) -> String| layers.iter().map(pick).collect::<Vec<_>>().join(", ");
    format!(
        "background-image: {}; background-size: {}; background-position: {}; background-repeat: no-repeat;",
        join(|layer| layer.0.clone()),
        join(|layer| layer.1.to_string()),
        join(|layer| layer.2.to_string())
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
