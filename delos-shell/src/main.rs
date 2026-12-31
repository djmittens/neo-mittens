//! delos-board: the Super+R board, open windows, apps and actions as tiles,
//! with a telemetry wing on each side.
//!
//! A resident process owns the board so that it appears at once; `show` only
//! sends it a message, and becomes it first if there is none.

mod arrival;
mod board;
mod delos;
mod draw;
mod fleet;
mod ink;
mod matching;
mod obelisk;
mod session;
mod state;
mod telemetry;
mod unroll;
mod wing;

use gtk::prelude::*;
use gtk::{gdk, graphene, gsk};

const USAGE: &str = "delos-board: the Super+R board

  delos-board [show]          open the board, or close it if it is open
  delos-board show QUERY      open it with QUERY already typed
  delos-board open QUERY      open what QUERY selects, without showing the board
  delos-board daemon          run the board's process without showing it
  delos-board goto [--look] PID
                              bring the Claude session with this process to the front
                              (--look: only say where it is)
  delos-board sources         say how each way into the fleet answers
  delos-board render OUT.png SCENE.json [full|lines|MS] [ZOOM] [HIGH]
                              draw both wings off screen from a canned scene: as they stand, their
                              line work, or MS milliseconds into their arrival; ZOOM pixels to a
                              unit, HIGH units high";

/// What of the wings a render shows.
enum Moment {
    Full,
    Lines,
    Arriving(f64),
}

/// Draws both wings side by side into a PNG.
fn render(out: &str, scene: &str, moment: Moment, zoom: f64, high: f64) -> Result<(), String> {
    gtk::init().map_err(|error| error.to_string())?;
    let palette = delos::load_palette();
    let scene = std::fs::read_to_string(scene).map_err(|error| error.to_string())?;
    let scene: state::Scene = serde_json::from_str(&scene).map_err(|error| error.to_string())?;
    let context = ink::type_context(&gtk::Label::new(None));
    let (pad, pad_top) = ((wing::PADDING * zoom).round(), (wing::PADDING_TOP * zoom).round());
    let panel = (wing::WING_WIDE * zoom).round();
    let inner = (panel - 2.0 * pad) / zoom;
    let least = draw::host_height(&scene.host).max(fleet::fleet_height(&scene.fleet, inner));
    let inner_high = least.max(high - wing::PADDING - wing::PADDING_TOP);
    let panel_high = (inner_high * zoom).round() + pad + pad_top;
    let (picture_wide, picture_high) = (panel * 2.0 + 60.0, panel_high + 40.0);
    let snapshot = gtk::Snapshot::new();
    let bounds = graphene::Rect::new(0.0, 0.0, picture_wide as f32, picture_high as f32);
    snapshot.append_color(&gdk::RGBA::new(0.11, 0.12, 0.14, 1.0), &bounds);
    let tint = |colour: &str, alpha: f32| {
        let (red, green, blue) = delos::rgb(&palette[colour]);
        gdk::RGBA::new(red, green, blue, alpha)
    };
    for place in 0..2 {
        let left = 20.0 + place as f64 * (panel + 20.0);
        let frame = graphene::Rect::new(left as f32, 20.0, panel as f32, panel_high as f32);
        snapshot.append_color(&tint("dl_glass", 0.92), &frame);
        snapshot.append_border(&gsk::RoundedRect::from_rect(frame, 0.0), &[1.0; 4], &[tint("dl_aqua", 0.34); 4]);
        let pass = |lines_only: bool| {
            let snapshot = gtk::Snapshot::new();
            let mut ink = ink::Ink::new(&snapshot, &context, &palette);
            ink.lines_only = lines_only;
            ink.pixels = zoom;
            if place == 0 {
                draw::draw_host(&ink, inner, inner_high, &scene.host);
            } else {
                fleet::draw_fleet(&ink, inner, inner_high, &scene.fleet);
            }
            let marks = ink.marks.take();
            (snapshot.to_node(), marks)
        };
        let (drawing, marks) = pass(matches!(moment, Moment::Lines));
        let drawing = drawing.ok_or("nothing drawn")?;
        snapshot.save();
        snapshot.translate(&graphene::Point::new((left + pad) as f32, (20.0 + pad_top) as f32));
        snapshot.scale(zoom as f32, zoom as f32);
        match moment {
            Moment::Arriving(since) => {
                let arrival = arrival::Arrival::new(drawing, pass(true).0.ok_or("nothing drawn")?, &marks, 1.0);
                arrival.paint(&snapshot, since);
                eprintln!("{} stands after {:.0} ms", if place == 0 { "host" } else { "fleet" }, arrival.done());
            }
            _ => snapshot.append_node(&drawing),
        }
        snapshot.restore();
    }
    let node = snapshot.to_node().ok_or("nothing drawn")?;
    let renderer = gsk::CairoRenderer::new();
    renderer.realize(None::<&gdk::Surface>).map_err(|error| error.to_string())?;
    let texture = renderer.render_texture(&node, Some(&bounds));
    renderer.unrealize();
    texture.save_to_png(out).map_err(|error| error.to_string())
}

fn usage() -> i32 {
    eprintln!("{USAGE}");
    2
}

/// `render` with its optional words: [full|lines|MS] [ZOOM] [HIGH].
fn render_command(out: &str, scene: &str, options: &[&str]) -> i32 {
    let moment = match options.first() {
        None | Some(&"full") => Some(Moment::Full),
        Some(&"lines") => Some(Moment::Lines),
        Some(since) => since.parse().ok().map(Moment::Arriving),
    };
    let number = |at: usize, otherwise: f64| options.get(at).map_or(Some(otherwise), |word| word.parse().ok().filter(|number: &f64| *number > 0.0));
    let (Some(moment), Some(zoom), Some(high), true) = (moment, number(1, 1.0), number(2, 795.0), options.len() <= 3) else { return usage() };
    match render(out, scene, moment, zoom, high) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("delos-board: {error}");
            1
        }
    }
}

fn goto(pid: &str, look: bool) -> i32 {
    let Ok(pid) = pid.parse() else { return usage() };
    let (then, said) = session::go(pid, look);
    println!("{said}");
    if look {
        return 0;
    }
    let argv = match then {
        session::Then::Focus(address) => session::focus(&address),
        session::Then::Start(argv) => argv,
        session::Then::Nothing => return 1,
    };
    let started = std::process::Command::new(&argv[0]).args(&argv[1..]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn();
    if started.is_ok() { 0 } else { 1 }
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let code = match words.as_slice() {
        ["render", out, scene, options @ ..] => render_command(out, scene, options),
        ["sources"] => obelisk::report(),
        ["goto", "--look", pid] => goto(pid, true),
        ["goto", pid] => goto(pid, false),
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
        ["help" | "-h" | "--help"] => {
            println!("{USAGE}");
            0
        }
        _ => usage(),
    };
    std::process::exit(code);
}
