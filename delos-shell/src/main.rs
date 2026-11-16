//! delos-board: the Super+R board, open windows, apps and actions as tiles,
//! with a telemetry wing on each side.
//!
//!   delos-board [show]        open the board, or close it if it is open
//!   delos-board show QUERY    open it with QUERY already typed
//!   delos-board open QUERY    open what QUERY selects, without showing the board
//!   delos-board daemon        run the board's process without showing it
//!   delos-board render OUT.png SCENE.json [full|lines]
//!                             draw both wings off screen from a canned scene
//!
//! A resident process owns the board so that it appears at once; `show` only
//! sends it a message, and becomes it first if there is none.

mod board;
mod delos;
mod draw;
mod ink;
mod matching;
mod state;
mod telemetry;
mod wing;

use gtk::prelude::*;
use gtk::{gdk, graphene, gsk};

/// Draws both wings side by side into a PNG, laid out as the Python
/// reference render (scratch draw/render.py) lays them, so the two compare.
fn render(out: &str, scene: &str, lines: bool) -> Result<(), String> {
    gtk::init().map_err(|error| error.to_string())?;
    let palette = delos::load_palette();
    let scene: state::Scene =
        serde_json::from_str(&std::fs::read_to_string(scene).map_err(|error| error.to_string())?).map_err(|error| error.to_string())?;
    let context = ink::type_context(&gtk::Label::new(None));
    let (panel, pad_x, pad_top, pad_bottom) = (540.0, 22.0, 20.0, 22.0);
    let least = draw::host_height(&scene.host).max(draw::fleet_height(&scene.fleet));
    let panel_high = (least + pad_top + pad_bottom).max(795.0);
    let (wide, high) = (panel * 2.0 + 60.0, panel_high + 40.0);
    let snapshot = gtk::Snapshot::new();
    let bounds = graphene::Rect::new(0.0, 0.0, wide as f32, high as f32);
    snapshot.append_color(&gdk::RGBA::new(0.11, 0.12, 0.14, 1.0), &bounds);
    for place in 0..2 {
        let left = 20.0 + place as f64 * (panel + 20.0);
        let (red, green, blue) = delos::rgb(&palette["dl_glass"]);
        let frame = graphene::Rect::new(left as f32, 20.0, panel as f32, panel_high as f32);
        snapshot.append_color(&gdk::RGBA::new(red, green, blue, 0.92), &frame);
        let (red, green, blue) = delos::rgb(&palette["dl_aqua"]);
        snapshot.append_border(&gsk::RoundedRect::from_rect(frame, 0.0), &[1.0; 4], &[gdk::RGBA::new(red, green, blue, 0.34); 4]);
        snapshot.save();
        snapshot.translate(&graphene::Point::new((left + pad_x) as f32, (20.0 + pad_top) as f32));
        let mut ink = ink::Ink::new(&snapshot, &context, &palette);
        ink.lines_only = lines;
        let (inner, inner_high) = (panel - 2.0 * pad_x, panel_high - pad_top - pad_bottom);
        let bands = if place == 0 {
            draw::draw_host(&ink, inner, inner_high, &scene.host)
        } else {
            draw::draw_fleet(&ink, inner, inner_high, &scene.fleet, true)
        };
        eprintln!("{} bands end at {:?}", if place == 0 { "host" } else { "fleet" }, bands);
        snapshot.restore();
    }
    let node = snapshot.to_node().ok_or("nothing drawn")?;
    let renderer = gsk::CairoRenderer::new();
    renderer.realize(None::<&gdk::Surface>).map_err(|error| error.to_string())?;
    let texture = renderer.render_texture(&node, Some(&bounds));
    renderer.unrealize();
    texture.save_to_png(out).map_err(|error| error.to_string())
}

/// Prints the width Pango gives a few strings, to compare with the Python panels'.
fn measure() -> i32 {
    if gtk::init().is_err() {
        return 1;
    }
    let palette = delos::load_palette();
    let snapshot = gtk::Snapshot::new();
    let ink = ink::Ink::new(&snapshot, &ink::type_context(&gtk::Label::new(None)), &palette);
    for (string, style) in [
        ("L", "micro"), ("LOAD: 6.5 4.2 3.1", "micro"), ("CORE:[17]", "micro"), ("Notification auto-dismiss timeout", "mono"),
        ("REDBOX", "title"), ("18", "numeral"), ("CPU:", "vital"), ("NEO-MITTENS-08", "name"),
    ] {
        println!("rust {style:8} {string:22.20} measure {:.2}", ink.measure(string, style));
    }
    0
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let code = match words.as_slice() {
        ["render", out, scene] => render(out, scene, false).map_or_else(|error| { eprintln!("delos-board: {error}"); 1 }, |_| 0),
        ["render", out, scene, mode] => render(out, scene, *mode == "lines").map_or_else(|error| { eprintln!("delos-board: {error}"); 1 }, |_| 0),
        ["measure"] => measure(),
        ["daemon"] => board::run_daemon(None),
        ["open", query] if !query.trim().is_empty() => {
            let message = [b"open\0", query.as_bytes()].concat();
            if delos::send(board::NAME, &message) { 0 } else { board::run_daemon(Some(message)) }
        }
        [] | ["show"] | ["show", _] => {
            let message = match words.get(1) {
                Some(query) => [b"show\0", query.as_bytes()].concat(),
                None => b"toggle".to_vec(),
            };
            // no board process yet: become it, and open
            if delos::send(board::NAME, &message) { 0 } else { board::run_daemon(Some(message)) }
        }
        _ => {
            eprintln!("usage: delos-board [show [QUERY] | open QUERY | daemon | render OUT.png SCENE.json [full|lines]]");
            2
        }
    };
    std::process::exit(code);
}
