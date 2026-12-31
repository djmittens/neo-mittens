//! The board: open windows, apps and actions as tiles, under a line to type on.
//!
//! It has three sections:
//!   WINDOWS  the open windows as cards, most recently used first;
//!   APPS     the applications as tiles: the ones you launch, most launched
//!            first, until you type; then whatever matches;
//!   ACTIONS  the desktop entries in wofi/applications (emoji, calculator,
//!            audio output, screenshots, run a command, power).
//! Typing narrows all three at once and selects the best match. The arrows
//! move over the grid, Tab and Ctrl+N / Ctrl+P step through it, Return opens
//! the selection, Escape or Ctrl+C closes the board.
//!
//! A telemetry wing stands on each side of the board (wing.rs).
//!
//! How the board opens (the delos repository's DESIGN.md section 7, read from
//! the show's footage). Nothing is zoomed, faded or grown out of its middle:
//! each of those reads as depth, and the show's screens are flat. The board's
//! top strip stands first, at its place: its top edge and the line you type on.
//! The rest unrolls from under that strip, a bright line riding the edge
//! (unroll.rs), and what it passes is there. That is the part you act on, and
//! it stands within a seventh of a second.
//!
//! The wings are built off the board, as the show builds a screen in a chain
//! from the thing that was touched. A strip as high as the board's grows
//! sideways out of each of its top corners; where the strip ends, the wing's
//! outline is traced down; then it stands and its instruments assemble one
//! after another (arrival.rs). That takes about half a second and holds nothing
//! up. The frosted glass comes last, when nothing moves any more. Closing is
//! quick: the board rolls back up to its strip, the wings' strips draw back
//! into it, and it is gone.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

use crate::delos;
use crate::matching::{match_score, step, COLUMNS};
use crate::session::{self, Then};
use crate::state;
use crate::unroll::{Motion, Side, Unroll};
use crate::wing::{self, Wings, WING_WIDE};

/// The resident process's socket and lock.
pub const NAME: &str = "delos-board";
/// The layer's namespace, which the compositor's rules go by (hypr/hyprland.lua).
const NAMESPACE: &str = "launcher";

const SECTIONS: [&str; 3] = ["windows", "apps", "actions"];
const IDLE_APPS: usize = 18; // apps shown before anything is typed, at most
const FOUND_APPS: usize = 27; // apps shown for a query at most
/// Desktop entries in a folder of this name are the ACTIONS section; bootstrap
/// links wofi/applications there.
const ACTIONS_FOLDER: &str = "/wofi-sys/";

// The board keeps its width and its top edge whatever it holds, so the query
// line stays where it is while typing; it grows downwards.
const BOARD_WIDTH: i32 = 1124;
const TOP_MARGIN: i32 = 320;
const GAP: i32 = 14; // between a wing and the board

// How large the type is. The sizes here and in the wings were set in pixels,
// and a pixel is not a size: on the 57-inch G9 (7680x2160 on 1.4 m of glass,
// 139 to the inch) the wings' small print stood 1.8 mm tall, where the
// terminal's type on that monitor is 2.9 mm and the bar's small print 2.4. So
// the smallest print is given a size on the glass, and the monitor the board
// opens on says how many pixels that is (sizes_for):
//   - the wings are drawings: they are shown larger as a whole;
//   - the board is widgets: its type is made larger, and nothing else.
// Neither is ever made smaller than it was drawn.
const SMALL_PRINT_MM: f64 = 2.4; // the em of the smallest print: 13 px on that G9
const WING_SMALL_PRINT: f64 = 10.0; // the smallest type in the wings' drawings (ink.rs's styles)
const BOARD_SMALL_PRINT: f64 = 12.0; // the smallest type in the board's stylesheet, in px
const MOST: f64 = 1.6; // nothing grows past this, whatever a monitor says of itself (a television's size is often wrong)

// The motion. Times are milliseconds; DELOS_BOARD_MOTION stretches them all, to
// study it (1 is the designed speed).
const HOLD_MS: f64 = 24.0; // the board's top strip standing alone
const UNROLL_MS: f64 = 110.0; // the board unrolling from under it
const WING_DELAY_MS: f64 = 30.0; // when the wings' strips start out of the board's corners,
const WING_GROW_MS: f64 = 60.0; // how long a strip takes to grow,
const WING_TRACE_MS: f64 = 60.0; // and the outline to be traced down from it
const WING_STAND_MS: f64 = WING_DELAY_MS + WING_GROW_MS + 20.0; // when the instruments start
const WING_TEMPO: f64 = 0.85; // the pace of the instruments' assembly (1 takes about 500 ms)
const FROST_MS: f64 = WING_STAND_MS + 520.0 * WING_TEMPO + 30.0; // everything stands: the glass frosts
const ROLL_UP_MS: f64 = 80.0; // closing: everything back up to its strip,
const CLOSE_MS: f64 = ROLL_UP_MS + 12.0; // and gone
const STRIP: f64 = 82.0; // how high the top strips are: the line you type on; a wing's name and state
const DOUBLE_TAP_SECONDS: f64 = 0.4; // a second press this soon after opening is ignored

#[derive(Clone)]
enum Target {
    Window(String), // its address
    App(String),    // its desktop file, or file:action
}

/// A tile: something to switch to or to start.
struct Item {
    name: String,
    extra: String,  // also searched, at half the worth
    detail: String, // said about it under the board when it is selected
    icon: gio::Icon,
    target: Target,
    meta: String,     // a window's app, under its title
    tag: String,      // a window's workspace
    idle: bool,       // shown before anything is typed
    place: Cell<i32>, // position in its section right now; -1 is hidden
    child: gtk::FlowBoxChild,
}

fn cache_home() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"))
}

/// How often each app was launched, by desktop file. Starts from the counts wofi kept.
fn load_counts() -> HashMap<String, u64> {
    if let Ok(counts) = serde_json::from_str(&std::fs::read_to_string(cache_home().join("launcher-counts.json")).unwrap_or_default()) {
        return counts;
    }
    // "<count> <desktop file>" lines
    std::fs::read_to_string(cache_home().join("wofi-drun"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (count, path) = line.split_once(' ')?;
            Some((path.to_string(), count.parse().ok()?)).filter(|_| path.ends_with(".desktop"))
        })
        .collect()
}

/// An app's desktop file, from a target that may name one of its actions.
fn desktop_file(target: &str) -> String {
    let file = target.split_once(".desktop:").map_or(target, |(file, _)| file);
    format!("{}.desktop", file.strip_suffix(".desktop").unwrap_or(file))
}

/// Starts a program and forgets it. GLib reaps it.
fn spawn(argv: &[&str]) {
    let argv: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
    if let Err(error) = gio::Subprocess::newv(&argv, gio::SubprocessFlags::NONE) {
        eprintln!("delos-board: {}: {error}", argv[0].to_string_lossy());
    }
}

fn hyprctl(what: &str) -> Option<serde_json::Value> {
    let reply = Command::new("hyprctl").args([what, "-j"]).output().ok()?;
    serde_json::from_slice(&reply.stdout).ok()
}

/// How much larger things are shown than they were drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sizes {
    wings: f64, // the wings, as a whole
    type_: f64, // the board's type
}

impl Sizes {
    const AS_DRAWN: Sizes = Sizes { wings: 1.0, type_: 1.0 };

    fn wing_width(self) -> i32 {
        (WING_WIDE * self.wings).round() as i32
    }
}

/// The sizes for a monitor whose pixels (its logical ones) are this many
/// millimetres across. One that does not say gets everything as drawn.
fn sizes_for(pixel_mm: f64) -> Sizes {
    if !pixel_mm.is_finite() || pixel_mm <= 0.0 {
        return Sizes::AS_DRAWN;
    }
    // in steps of a twentieth, so that it does not differ between two monitors that are nearly alike
    let larger = |drawn: f64| ((SMALL_PRINT_MM / pixel_mm / drawn * 20.0).round() / 20.0).clamp(1.0, MOST);
    Sizes { wings: larger(WING_SMALL_PRINT), type_: larger(BOARD_SMALL_PRINT) }
}

/// A stylesheet with its type made this much larger: every "font-size: 14px".
/// To whole pixels: GTK's GPU renderer cuts the tops off letters at some sizes
/// in between (4.24.2; Saira at 14.3 px loses the upper stroke of an E).
fn enlarge_type(styles: &str, larger: f64) -> String {
    const KEY: &str = "font-size: ";
    let mut parts = styles.split(KEY);
    let mut enlarged = parts.next().unwrap_or("").to_string();
    for part in parts {
        enlarged += KEY;
        match part.split_once("px").and_then(|(size, rest)| Some((size.parse::<f64>().ok()?, rest))) {
            Some((size, rest)) => enlarged += &format!("{}px{rest}", (size * larger).round()),
            None => enlarged += part,
        }
    }
    enlarged
}

/// The board's styles at these sizes: its type that much larger, the wings' margins too.
fn stylesheet(palette: &delos::Palette, sizes: Sizes, opaque: bool) -> String {
    let colour = |name: &str| palette[name].clone();
    let (void, aqua, aqua_hi) = (colour("dl_void"), colour("dl_aqua"), colour("dl_aqua_hi"));
    let (text, text_dim, text_faint) = (colour("dl_text"), colour("dl_text_dim"), colour("dl_text_faint"));
    let rgba = delos::css_rgba;
    let glass = if opaque { 1.0 } else { 0.92 };
    let styles = format!(
        r#"
        .launcher {{
            padding: 20px 26px 22px 26px;
            {frame}
            font-family: "Saira", "JetBrainsMono Nerd Font", sans-serif;
            font-size: 14px;
            color: {text};
        }}
        /* Frosted glass, once everything stands. It is a widget of its own
           behind each panel, with nothing in it to change: GTK makes a
           widget's backdrop blur again whenever anything inside that widget is
           drawn again (10 to 20 ms a frame for a wing, measured). */
        .delos-glass.settled {{ backdrop-filter: blur(12px); }}

        /* the query: a line to type on, in the mono of codes and IDs */
        .launcher-query {{
            margin: 0 22px 6px 0;
            padding: 0 2px 10px 2px;
            box-shadow: inset 0 -1px 0 {line};
        }}
        .launcher-prompt {{ margin-right: 12px; font-size: 22px; color: {aqua}; }}
        .launcher-query text {{
            min-height: 0;
            background: none;
            font-family: "Share Tech Mono", "JetBrainsMono Nerd Font", monospace;
            font-size: 19px;
            color: {aqua_hi};
            caret-color: {aqua_hi};
        }}
        .launcher-query text > placeholder {{ color: {text_faint}; }}
        .launcher-query text > selection {{ background-color: {selection}; }}

        .launcher scrolledwindow, .launcher viewport, .launcher flowbox {{
            margin: 0; padding: 0; border: none; background: none; box-shadow: none;
        }}
        .launcher scrolledwindow undershoot, .launcher scrolledwindow overshoot {{ background: none; }}

        /* a small filled square leads every label; its count sits in brackets */
        .launcher-head {{
            margin: 16px 0 8px 2px;
            font-size: 12px;
            font-weight: 600;
            font-stretch: semi-expanded;
            letter-spacing: 0.16em;
            color: {text_dim};
        }}

        .launcher flowboxchild {{
            margin: 0; padding: 4px; border: none; border-radius: 0;
            background: none; box-shadow: none; outline: none;
        }}

        /* a tile: the rounded square of the tablets' bottom row */
        .launcher-tile {{
            min-width: 64px;
            min-height: 64px;
            border-radius: 12px;
            background-color: {tile};
            box-shadow: inset 0 0 0 1px {tile_line};
        }}
        .launcher-tile.small {{ min-width: 44px; min-height: 44px; border-radius: 8px; }}
        .launcher-name {{ margin-top: 8px; font-size: 13px; color: {text_dim}; }}
        /* icons keep their full colour only where the selection is */
        .launcher-item image {{ filter: saturate(0.5) brightness(0.9); }}
        .launcher-item.selected image {{ filter: none; }}
        .launcher-item.selected .launcher-tile {{
            background-color: {tile_selected};
            box-shadow: inset 0 0 0 1px {aqua_hi}, 0 0 16px {tile_glow};
        }}
        .launcher-item.selected .launcher-name {{ color: {aqua_hi}; }}

        /* a window's card: a hairline box with a strong left edge */
        .launcher-card {{
            padding: 10px 12px;
            background-color: {card};
            box-shadow: inset 0 0 0 1px {card_line}, inset 2px 0 0 {card_edge};
        }}
        .launcher-item.selected .launcher-card {{
            background-color: {card_line};
            box-shadow: inset 0 0 0 1px {aqua}, inset 2px 0 0 {aqua_hi}, 0 0 14px {card_glow};
        }}
        .launcher-title {{ font-size: 14px; }}
        .launcher-item.selected .launcher-title {{ color: {aqua_hi}; }}
        .launcher-meta, .launcher-tag {{
            font-family: "Share Tech Mono", "JetBrainsMono Nerd Font", monospace;
            font-size: 12px;
            color: {text_faint};
        }}
        .launcher-tag {{ color: {aqua}; }}
        .launcher-none {{ margin: 28px 0 12px 2px; color: {text_faint}; letter-spacing: 0.16em; }}

        .launcher-foot {{
            margin-top: 14px;
            padding: 12px 2px 0 2px;
            box-shadow: inset 0 1px 0 {foot_line};
        }}
        .launcher-detail {{ color: {text_dim}; }}
        .launcher-keys {{
            font-family: "Share Tech Mono", "JetBrainsMono Nerd Font", monospace;
            font-size: 12px;
            color: {text_faint};
        }}
        {backdrop}
        "#,
        frame = delos::frame_css(palette, glass),
        line = rgba(&aqua, 0.34),
        selection = rgba(&aqua, 0.35),
        tile = delos::mix(&void, &aqua, 0.09),
        tile_line = rgba(&aqua, 0.3),
        tile_selected = delos::mix(&void, &aqua, 0.24),
        tile_glow = rgba(&aqua, 0.45),
        card = rgba(&aqua, 0.035),
        card_line = rgba(&aqua, 0.14),
        card_edge = rgba(&aqua, 0.5),
        card_glow = rgba(&aqua, 0.25),
        foot_line = rgba(&aqua, 0.2),
        backdrop = if opaque { format!("window.delos-shot {{ background-color: {void}; }}") } else { String::new() },
    );
    enlarge_type(&styles, sizes.type_) + &wing::css(palette, glass, sizes.wings)
}

struct Widgets {
    window: gtk::Window,
    row: gtk::Box,
    unrolls: [Unroll; 3], // what brings each panel on screen: the left wing, the board, the right wing
    glasses: [gtk::Box; 3], // the pane behind each
    query: gtk::Text,
    scroller: gtk::ScrolledWindow,
    sections_box: gtk::Box,
    heads: Vec<gtk::Label>,
    grids: Vec<gtk::FlowBox>,
    blocks: Vec<gtk::Box>,
    none: gtk::Label,
    detail: gtk::Label,
}

struct Board {
    widgets: Widgets,
    wings: Wings,
    palette: delos::Palette,
    provider: gtk::CssProvider,
    sizes: Cell<Sizes>, // in force, for the monitor the board last opened on
    motion: f64,
    opaque: bool,
    pinned: Option<gdk::Monitor>, // a test copy's monitor
    fallback_icon: gio::Icon,
    icon_theme: gtk::IconTheme,
    counts: RefCell<HashMap<String, u64>>,
    apps_by_class: RefCell<HashMap<String, (String, gio::Icon)>>, // lower-case window class -> its app's name and icon
    items: RefCell<[Vec<Rc<Item>>; 3]>,   // per section, every item it has
    showing: RefCell<[Vec<Rc<Item>>; 3]>, // per section, the items on the board, in order
    at: Cell<(usize, usize)>,             // the selection: (section, place)
    opened_at: Cell<Option<Instant>>,
    opening: Cell<u64>, // counts the openings, so that a timer of an earlier one does nothing
    closing_timer: RefCell<Option<glib::SourceId>>,
    after_close: RefCell<Option<Vec<String>>>, // what to run once the board is off the screen
}

fn tile(item: &Item) -> gtk::Box {
    let image = gtk::Image::from_gicon(&item.icon);
    image.set_pixel_size(40);
    image.set_hexpand(true);
    let face = gtk::Box::builder().css_classes(["launcher-tile"]).halign(gtk::Align::Center).build();
    face.append(&image);
    let name = gtk::Label::builder()
        .label(&item.name)
        .css_classes(["launcher-name"])
        .justify(gtk::Justification::Center)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .lines(2)
        .ellipsize(pango::EllipsizeMode::End)
        .width_chars(11)
        .max_width_chars(11)
        .build();
    let tile = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tile.append(&face);
    tile.append(&name);
    tile
}

fn card(item: &Item) -> gtk::Box {
    let image = gtk::Image::from_gicon(&item.icon);
    image.set_pixel_size(28);
    image.set_hexpand(true);
    let face = gtk::Box::builder().css_classes(["launcher-tile", "small"]).valign(gtk::Align::Start).build();
    face.append(&image);
    let title = gtk::Label::builder()
        .label(&item.name)
        .css_classes(["launcher-title"])
        .xalign(0.0)
        .yalign(0.0)
        .vexpand(true)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .lines(2)
        .ellipsize(pango::EllipsizeMode::End)
        .width_chars(18)
        .max_width_chars(18)
        .build();
    let meta = gtk::Label::builder()
        .label(&item.meta)
        .css_classes(["launcher-meta"])
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .max_width_chars(10)
        .build();
    let tag = gtk::Label::builder().label(format!("[{}]", item.tag)).css_classes(["launcher-tag"]).xalign(1.0).build();
    let foot = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    foot.append(&meta);
    foot.append(&tag);
    let words = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).hexpand(true).build();
    words.append(&title);
    words.append(&foot);
    let card = gtk::Box::builder().spacing(12).css_classes(["launcher-card"]).build();
    card.append(&face);
    card.append(&words);
    card
}

/// The item a tile on a grid stands for.
fn item_of(child: &gtk::FlowBoxChild) -> Option<Rc<Item>> {
    // set in Board::add, on every child the grids get
    unsafe { child.data::<Rc<Item>>("delos-item").map(|item| item.as_ref().clone()) }
}

impl Board {
    #[allow(clippy::too_many_arguments)]
    fn item(&self, section: usize, name: String, extra: String, icon: gio::Icon, target: Target, detail: String, meta: String, tag: String, idle: bool) -> Rc<Item> {
        let child = gtk::FlowBoxChild::builder().css_classes(["launcher-item"]).focusable(false).build();
        let item = Rc::new(Item { name, extra, detail, icon, target, meta, tag, idle, place: Cell::new(-1), child });
        item.child.set_child(Some(&if section == 0 { card(&item) } else { tile(&item) }));
        unsafe { item.child.set_data("delos-item", item.clone()) };
        self.widgets.grids[section].append(&item.child);
        item
    }

    /// Empties a section. A tile and its item hold each other, so they are parted first.
    fn clear(&self, section: usize) {
        for item in self.items.borrow_mut()[section].drain(..) {
            unsafe { item.child.steal_data::<Rc<Item>>("delos-item") };
        }
        self.showing.borrow_mut()[section].clear();
        self.widgets.grids[section].remove_all();
    }

    fn load_apps(self: &Rc<Self>) {
        for section in [1, 2] {
            self.clear(section);
        }
        self.apps_by_class.borrow_mut().clear();
        for app in gio::AppInfo::all() {
            let Ok(app) = app.downcast::<gio_unix::DesktopAppInfo>() else { continue };
            let Some(path) = app.filename().filter(|_| app.should_show()) else { continue };
            let path = path.to_string_lossy().into_owned();
            let section = if path.contains(ACTIONS_FOLDER) { 2 } else { 1 };
            let name = app.display_name().to_string();
            let icon = app.icon().unwrap_or_else(|| self.fallback_icon.clone());
            let file = path.rsplit('/').next().unwrap_or("").to_string();
            let said = |text: Option<glib::GString>| text.map(|text| text.to_string()).filter(|text| !text.is_empty());
            let (generic, description) = (said(app.generic_name()), said(app.description()));
            let keywords = app.keywords().iter().map(|word| word.to_string()).collect::<Vec<_>>().join(" ");
            let extra = [generic.clone().unwrap_or_default(), description.clone().unwrap_or_default(), keywords, file.clone()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let detail = description.or(generic).unwrap_or_default();
            let mut found = vec![self.item(
                section, name.clone(), extra.clone(), icon.clone(), Target::App(path.clone()), detail.clone(), String::new(), String::new(), true,
            )];
            // an app's own actions ("New private window") are found by typing
            for action in app.list_actions() {
                found.push(self.item(
                    section, format!("{name}: {}", app.action_name(&action)), extra.clone(), icon.clone(),
                    Target::App(format!("{path}:{action}")), detail.clone(), String::new(), String::new(), false,
                ));
            }
            self.items.borrow_mut()[section].extend(found);
            let class = said(app.startup_wm_class());
            for key in [class, file.strip_suffix(".desktop").map(str::to_string)].into_iter().flatten() {
                self.apps_by_class.borrow_mut().entry(key.to_lowercase()).or_insert_with(|| (name.clone(), icon.clone()));
            }
        }
        self.refresh();
    }

    /// The mapped windows other than the focused one, most recently used first.
    fn load_windows(&self) {
        self.clear(0);
        let mut clients: Vec<serde_json::Value> = hyprctl("clients")
            .and_then(|reply| reply.as_array().cloned())
            .unwrap_or_default() // not on Hyprland: the board is apps and actions
            .into_iter()
            .filter(|client| client["mapped"].as_bool().unwrap_or(false) && client["focusHistoryID"].as_i64() != Some(0))
            .collect();
        clients.sort_by_key(|client| client["focusHistoryID"].as_i64().unwrap_or(0));
        let items = clients
            .iter()
            .map(|client| {
                let app = client["class"].as_str().unwrap_or("");
                let (app_name, mut icon) =
                    self.apps_by_class.borrow().get(&app.to_lowercase()).cloned().unwrap_or_else(|| (app.to_string(), self.fallback_icon.clone()));
                if !app.is_empty() && self.icon_theme.has_icon(app) {
                    icon = gio::ThemedIcon::new(app).upcast();
                }
                let workspace = client["workspace"]["name"].as_str().unwrap_or("");
                let workspace = workspace.strip_prefix("special:").unwrap_or(workspace).to_uppercase();
                let title = client["title"].as_str().filter(|title| !title.is_empty()).unwrap_or(app);
                let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                self.item(
                    0, title.clone(), format!("{app} {app_name} window"), icon,
                    Target::Window(client["address"].as_str().unwrap_or("").to_string()), title, app_name, workspace, true,
                )
            })
            .collect();
        self.items.borrow_mut()[0] = items;
    }

    fn launches(&self, item: &Item) -> u64 {
        match &item.target {
            Target::App(target) => self.counts.borrow().get(&desktop_file(target)).copied().unwrap_or(0),
            Target::Window(_) => 0,
        }
    }

    /// Decides what shows for the query, lays it out and selects the best.
    fn refresh(self: &Rc<Self>) {
        let typed = self.widgets.query.text().trim().to_string();
        let mut best: Option<(f64, usize)> = None;
        #[allow(clippy::needless_range_loop)] // a section is an index into several lists at once
        for section in 0..3 {
            let all = self.items.borrow()[section].clone();
            let mut shown: Vec<Rc<Item>>;
            if !typed.is_empty() {
                let mut found: Vec<(f64, u64, usize)> = all
                    .iter()
                    .enumerate()
                    .map(|(n, item)| (match_score(&typed, &item.name, &item.extra), self.launches(item), n))
                    .filter(|(score, _, _)| *score > 0.0)
                    .collect();
                found.sort_by(|one, other| other.0.total_cmp(&one.0).then(other.1.cmp(&one.1)).then(one.2.cmp(&other.2)));
                shown = found.iter().map(|(_, _, n)| all[*n].clone()).collect();
                if let Some((score, _, _)) = found.first() {
                    if best.is_none_or(|(top, _)| *score > top) {
                        best = Some((*score, section));
                    }
                }
            } else {
                shown = all.iter().filter(|item| item.idle).cloned().collect();
                if section > 0 {
                    // stable sorts: the most launched first, the rest in name order
                    shown.sort_by_key(|item| item.name.to_lowercase());
                    shown.sort_by_key(|item| std::cmp::Reverse(self.launches(item)));
                }
                if section == 1 && shown.iter().any(|item| self.launches(item) > 0) {
                    // the apps in use, not the head of the alphabet
                    shown.retain(|item| self.launches(item) > 0);
                }
            }
            if section == 1 {
                shown.truncate(if typed.is_empty() { IDLE_APPS } else { FOUND_APPS });
            }
            for item in &all {
                item.place.set(-1);
            }
            for (place, item) in shown.iter().enumerate() {
                item.place.set(place as i32);
            }
            let widgets = &self.widgets;
            widgets.grids[section].invalidate_filter();
            widgets.grids[section].invalidate_sort();
            widgets.blocks[section].set_visible(!shown.is_empty());
            let aqua = &self.palette["dl_aqua"];
            widgets.heads[section].set_markup(&format!(
                "<span foreground=\"{aqua}\">■</span>  {}  <span foreground=\"{aqua}\">[</span>{}<span foreground=\"{aqua}\">]</span>",
                SECTIONS[section].to_uppercase(),
                shown.len()
            ));
            self.showing.borrow_mut()[section] = shown;
        }
        let first = (0..3).find(|section| !self.showing.borrow()[*section].is_empty());
        self.widgets.none.set_visible(first.is_none());
        self.select((best.map_or(first.unwrap_or(0), |(_, section)| section), 0));
    }

    fn selected(&self) -> Option<Rc<Item>> {
        let (section, place) = self.at.get();
        self.showing.borrow()[section].get(place).cloned()
    }

    fn select(self: &Rc<Self>, place: (usize, usize)) {
        if let Some(old) = self.selected() {
            old.child.remove_css_class("selected");
        }
        self.at.set(place);
        let new = self.selected();
        if let Some(new) = &new {
            new.child.add_css_class("selected");
            let (board, child) = (self.clone(), new.child.clone());
            glib::idle_add_local_once(move || board.reveal(&child));
        }
        // a small filled square leads every label
        let about = new.map(|item| glib::markup_escape_text(if item.detail.is_empty() { &item.name } else { &item.detail }).to_string());
        self.widgets
            .detail
            .set_markup(&about.map_or(String::new(), |about| format!("<span foreground=\"{}\">\u{25a0}</span>  {about}", self.palette["dl_aqua"])));
    }

    /// Scrolls so that the selected tile is on the board.
    fn reveal(&self, child: &gtk::FlowBoxChild) {
        let Some(bounds) = child.compute_bounds(&self.widgets.sections_box) else { return };
        let scroll = self.widgets.scroller.vadjustment();
        let (top, bottom) = (bounds.y() as f64, (bounds.y() + bounds.height()) as f64);
        if top < scroll.value() {
            scroll.set_value((top - 40.0).max(0.0));
        } else if bottom > scroll.value() + scroll.page_size() {
            scroll.set_value(bottom - scroll.page_size());
        }
    }

    // ---- opening, closing, acting ----------------------------------------

    /// Frosts the glass behind the panels, or clears it. Frosting is one slow frame (about 10 ms), so it waits
    /// until nothing moves.
    fn frost(&self, frosted: bool) {
        for glass in &self.widgets.glasses {
            if frosted {
                glass.add_css_class("settled");
            } else {
                glass.remove_css_class("settled");
            }
        }
    }

    /// Goes where something in a wing leads, and puts the board away.
    fn open_target(self: &Rc<Self>, target: &state::Target) {
        match target {
            state::Target::Url(address) => spawn(&["xdg-open", address]),
            state::Target::Session(pid) => {
                let (then, said) = session::go(*pid, false);
                eprintln!("delos-board: {said}");
                match then {
                    Then::Start(argv) => spawn(&argv.iter().map(String::as_str).collect::<Vec<_>>()),
                    // once the board has let go of the keyboard
                    Then::Focus(address) => *self.after_close.borrow_mut() = Some(session::focus(&address)),
                    Then::Nothing => {}
                }
            }
        }
        self.hide();
    }

    fn closed(&self) {
        self.closing_timer.borrow_mut().take();
        self.widgets.window.set_visible(false);
        self.wings.hidden();
        self.widgets.query.set_text("");
        if let Some(argv) = self.after_close.borrow_mut().take() {
            spawn(&argv.iter().map(String::as_str).collect::<Vec<_>>());
        }
    }

    fn hide(self: &Rc<Self>) {
        if !self.widgets.window.is_visible() || self.closing_timer.borrow().is_some() {
            return;
        }
        self.frost(false);
        let ms = ROLL_UP_MS * self.motion;
        let [host, board, fleet] = &self.widgets.unrolls;
        board.run(Motion::Close { roll: ms });
        host.run(Motion::Retract { side: Side::Left, ms });
        fleet.run(Motion::Retract { side: Side::Right, ms });
        let board = self.clone();
        let timer = glib::timeout_add_local_once(Duration::from_secs_f64(CLOSE_MS * self.motion / 1000.0), move || board.closed());
        *self.closing_timer.borrow_mut() = Some(timer);
    }

    fn show(self: &Rc<Self>, typed: &str) {
        let widgets = &self.widgets;
        if let Some(timer) = self.closing_timer.borrow_mut().take() {
            timer.remove();
            self.closed();
        }
        if widgets.window.is_visible() {
            widgets.query.set_text(typed);
            widgets.query.set_position(-1);
            return;
        }
        let started = Instant::now();
        let timing = std::env::var_os("DELOS_BOARD_TIMING").is_some();
        let lap = |what: &str| {
            if timing {
                eprintln!("TIMING show:{what} at {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
            }
        };
        spawn(&["pkill", "-x", "wofi"]); // one menu at a time, whichever kind
        self.load_windows();
        lap("windows");
        if widgets.query.text().as_str() == typed {
            self.refresh();
        } else {
            widgets.query.set_text(typed); // refreshes through its "changed"
        }
        widgets.scroller.vadjustment().set_value(0.0);
        self.fit_monitor();
        let motion = self.motion;
        lap("laid out");
        self.wings.shown(WING_STAND_MS * motion, WING_TEMPO * motion, self.sizes.get().wings);
        lap("wings read");
        let emerge = |side| Motion::Emerge { side, delay: WING_DELAY_MS * motion, grow: WING_GROW_MS * motion, trace: WING_TRACE_MS * motion };
        let [host, board, fleet] = &widgets.unrolls;
        board.run(Motion::Open { hold: HOLD_MS * motion, unroll: UNROLL_MS * motion });
        host.run(emerge(Side::Left));
        fleet.run(emerge(Side::Right));
        widgets.window.set_visible(true);
        lap("on its way to the screen");
        widgets.query.grab_focus();
        widgets.query.set_position(-1);
        self.opened_at.set(Some(Instant::now()));
        let opening = self.opening.get() + 1;
        self.opening.set(opening);
        let board = self.clone();
        glib::timeout_add_local_once(Duration::from_secs_f64(FROST_MS * motion / 1000.0), move || {
            if board.opening.get() == opening && board.closing_timer.borrow().is_none() && board.widgets.window.is_visible() {
                board.frost(true);
            }
        });
    }

    /// Fits the board to the monitor it is about to open on.
    ///
    /// Its type and its wings are sized for that monitor's pixels (sizes_for).
    /// The right wing is dropped, then the left one too, where the monitor is
    /// too narrow for them.
    fn fit_monitor(&self) {
        // (its width in logical pixels, in millimetres)
        let monitor = match &self.pinned {
            Some(monitor) => Some((monitor.geometry().width() as f64, monitor.width_mm() as f64)),
            None => hyprctl("monitors").and_then(|monitors| {
                let focused = monitors.as_array()?.iter().find(|monitor| monitor["focused"].as_bool().unwrap_or(false))?;
                let scale = focused["scale"].as_f64().filter(|scale| *scale > 0.0).unwrap_or(1.0);
                Some((focused["width"].as_f64()? / scale, focused["physicalWidth"].as_f64().unwrap_or(0.0)))
            }),
        };
        let (width, sizes) = monitor.map_or((100000.0, self.sizes.get()), |(width, mm)| (width, sizes_for(mm / width)));
        if self.sizes.replace(sizes) != sizes {
            self.provider.load_from_string(&stylesheet(&self.palette, sizes, self.opaque));
            for side in [&self.wings.side, &self.wings.far_side] {
                side.set_size_request(sizes.wing_width(), -1);
            }
        }
        let room = width - BOARD_WIDTH as f64 - 40.0;
        let wing = (sizes.wing_width() + GAP) as f64;
        self.widgets.unrolls[2].set_visible(room >= 2.0 * wing);
        self.widgets.unrolls[0].set_visible(room >= wing);
    }

    fn activate(self: &Rc<Self>, item: Option<Rc<Item>>) {
        let Some(item) = item else { return };
        match &item.target {
            Target::Window(address) => {
                let focus = session::focus(address);
                if self.widgets.window.is_visible() {
                    // once the board has let go of the keyboard
                    *self.after_close.borrow_mut() = Some(focus);
                } else {
                    spawn(&focus.iter().map(String::as_str).collect::<Vec<_>>());
                }
            }
            Target::App(target) => {
                *self.counts.borrow_mut().entry(desktop_file(target)).or_insert(0) += 1;
                if std::fs::create_dir_all(cache_home()).is_ok() {
                    if let Ok(counts) = serde_json::to_string_pretty(&*self.counts.borrow()) {
                        let _ = std::fs::write(cache_home().join("launcher-counts.json"), counts);
                    }
                }
                spawn(&["uwsm-app", "--", target]);
            }
        }
        self.hide();
    }

    fn on_key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        let control = state.contains(gdk::ModifierType::CONTROL_MASK);
        let movement = match key {
            gdk::Key::Down if !control => Some("down"),
            gdk::Key::Up if !control => Some("up"),
            gdk::Key::Left if !control => Some("left"),
            gdk::Key::Right if !control => Some("right"),
            gdk::Key::Tab if !control => Some("next"),
            gdk::Key::ISO_Left_Tab if !control => Some("prev"),
            gdk::Key::n if control => Some("next"),
            gdk::Key::p if control => Some("prev"),
            _ => None,
        };
        if key == gdk::Key::Escape || (control && key == gdk::Key::c) {
            self.hide();
        } else if key == gdk::Key::Return || key == gdk::Key::KP_Enter {
            self.activate(self.selected());
        } else if let Some(movement) = movement {
            let counts = { let showing = self.showing.borrow(); [showing[0].len(), showing[1].len(), showing[2].len()] };
            self.select(step(counts, self.at.get(), movement));
        } else {
            return glib::Propagation::Proceed; // typing: the query line takes it
        }
        glib::Propagation::Stop
    }

    fn handle(self: &Rc<Self>, message: &[u8]) {
        let message = String::from_utf8_lossy(message);
        let (command, typed) = message.split_once('\0').unwrap_or((&message, ""));
        let visible = self.widgets.window.is_visible();
        match command {
            "show" => self.show(typed),
            "open" => {
                if !visible {
                    self.load_windows();
                    self.widgets.query.set_text(typed);
                    self.activate(self.selected());
                    self.widgets.query.set_text("");
                }
            }
            _ if visible && self.closing_timer.borrow().is_none() => {
                if self.opened_at.get().is_none_or(|at| at.elapsed().as_secs_f64() >= DOUBLE_TAP_SECONDS) {
                    self.hide();
                }
            }
            _ => self.show(""),
        }
    }
}

/// Becomes the board's resident process, unless there is one already.
/// `first_message` is what the command that started it wanted done.
pub fn run_daemon(first_message: Option<Vec<u8>>) -> i32 {
    let Some(socket) = delos::claim(NAME) else {
        if let Some(message) = first_message {
            delos::send(NAME, &message);
        }
        return 0;
    };
    if gtk::init().is_err() || !gtk4_layer_shell::is_supported() {
        eprintln!("delos-board: needs a Wayland compositor with layer-shell");
        return 1;
    }
    let Some(display) = gdk::Display::default() else { return 1 };
    // A test copy: it never takes the keyboard, it can be pinned to a monitor
    // by its connector's name, and for photographs its glass can be opaque.
    let test = std::env::var_os("DELOS_BOARD_TEST").is_some();
    let opaque = std::env::var_os("DELOS_BOARD_SHOT").is_some();
    let motion: f64 = std::env::var("DELOS_BOARD_MOTION").ok().and_then(|motion| motion.parse().ok()).filter(|m| *m > 0.0).unwrap_or(1.0);
    let pinned = std::env::var("DELOS_BOARD_MONITOR").ok().and_then(|wanted| {
        let monitors = display.monitors();
        (0..monitors.n_items()).filter_map(|at| monitors.item(at).and_downcast::<gdk::Monitor>()).find(|monitor| monitor.connector().as_deref() == Some(wanted.as_str()))
    });

    let palette = delos::load_palette();
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&stylesheet(&palette, Sizes::AS_DRAWN, opaque));
    // Above the user's gtk.css: that file is a whole GTK theme here, and it
    // styles text fields, scrolled areas and flow boxes. Every rule is scoped.
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);

    // ---- the widgets --------------------------------------------------
    let (mut heads, mut grids, mut blocks) = (Vec::new(), Vec::new(), Vec::new());
    // at the top of its space, at its own height: slack goes under it, not into its cards
    let sections_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Start).build();
    for columns in COLUMNS {
        let head = gtk::Label::builder().css_classes(["launcher-head"]).xalign(0.0).build();
        let grid = gtk::FlowBox::builder()
            .homogeneous(true)
            .min_children_per_line(columns as u32)
            .max_children_per_line(columns as u32)
            .selection_mode(gtk::SelectionMode::None)
            .activate_on_single_click(true)
            .focusable(false)
            .build();
        grid.set_filter_func(|child| item_of(child).is_some_and(|item| item.place.get() >= 0));
        // What shows comes first, in its order, and what is hidden after it:
        // a tile's turn to appear goes by its position among its siblings.
        grid.set_sort_func(|one, other| {
            let place = |child: &gtk::FlowBoxChild| item_of(child).map(|item| item.place.get()).filter(|place| *place >= 0).unwrap_or(1_000_000);
            place(one).cmp(&place(other)).into()
        });
        let block = gtk::Box::new(gtk::Orientation::Vertical, 0);
        block.append(&head);
        block.append(&grid);
        sections_box.append(&block);
        heads.push(head);
        grids.push(grid);
        blocks.push(block);
    }
    let none = gtk::Label::builder().label("NO MATCH").css_classes(["launcher-none"]).xalign(0.0).visible(false).build();
    sections_box.append(&none);

    let scroller = gtk::ScrolledWindow::builder()
        .child(&sections_box)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(1000)
        .focusable(false)
        .vexpand(true)
        .build();

    let query = gtk::Text::builder().placeholder_text("windows, apps, actions").hexpand(true).build();
    let query_row = gtk::Box::builder().css_classes(["launcher-query"]).build();
    query_row.append(&gtk::Label::builder().label("›").css_classes(["launcher-prompt"]).build());
    query_row.append(&query);

    // under the board: what the selected tile is, and the keys
    let detail =
        gtk::Label::builder().css_classes(["launcher-detail"]).xalign(0.0).hexpand(true).ellipsize(pango::EllipsizeMode::End).max_width_chars(20).build();
    let foot = gtk::Box::builder().css_classes(["launcher-foot"]).spacing(24).build();
    foot.append(&detail);
    foot.append(&gtk::Label::builder().label("\u{21b5} OPEN    \u{21e5} NEXT    ESC CLOSE").css_classes(["launcher-keys"]).xalign(1.0).build());

    let panel = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["launcher"]).build();
    panel.set_size_request(BOARD_WIDTH, -1);
    panel.append(&query_row);
    panel.append(&scroller);
    panel.append(&foot);

    // A wing on each side: this machine on the left, who is at work on the
    // right. All three are one height, that of the tallest: the board takes up
    // the slack between its tiles and the line at its foot, so the three frames
    // end on one line and nothing jumps as you type.
    let opened: Rc<RefCell<std::rc::Weak<Board>>> = Rc::default(); // the board, once it is made
    let opening = opened.clone();
    let wings = Wings::new(&palette, move |target| {
        let board = opening.borrow().upgrade();
        if let Some(board) = board {
            board.open_target(target);
        }
    });
    for side in [&wings.side, &wings.far_side] {
        side.set_size_request(Sizes::AS_DRAWN.wing_width(), -1); // until a monitor has said how large (fit_monitor)
    }
    let glasses = [(); 3].map(|_| gtk::Box::builder().css_classes(["delos-glass"]).build());
    let (red, green, blue) = delos::rgb(&palette["dl_aqua_hi"]);
    let bright = gdk::RGBA::new(red, green, blue, 1.0);
    let panels = [&wings.side, &panel, &wings.far_side];
    let row = gtk::Box::new(gtk::Orientation::Horizontal, GAP);
    let unrolls = [0, 1, 2].map(|at| {
        let both = gtk::Overlay::builder().child(&glasses[at]).build();
        both.add_overlay(panels[at]);
        both.set_measure_overlay(panels[at], true);
        let unroll = Unroll::new(&both, bright, STRIP);
        row.append(&unroll);
        unroll
    });

    let window = gtk::Window::builder().child(&row).resizable(false).build();
    window.remove_css_class("background"); // the theme paints that class opaque
    if opaque {
        window.add_css_class("delos-shot");
    }
    window.init_layer_shell();
    window.set_namespace(Some(NAMESPACE));
    window.set_layer(Layer::Overlay);
    window.set_anchor(Edge::Top, true);
    window.set_margin(Edge::Top, TOP_MARGIN);
    window.set_keyboard_mode(if test { KeyboardMode::None } else { KeyboardMode::Exclusive });
    if let Some(monitor) = &pinned {
        window.set_monitor(Some(monitor));
    }

    let board = Rc::new(Board {
        widgets: Widgets { window, row, unrolls, glasses, query, scroller, sections_box, heads, grids, blocks, none, detail },
        wings,
        palette,
        provider,
        sizes: Cell::new(Sizes::AS_DRAWN),
        motion,
        opaque,
        pinned,
        fallback_icon: gio::ThemedIcon::new("application-x-executable").upcast(),
        icon_theme: gtk::IconTheme::for_display(&display),
        counts: RefCell::new(load_counts()),
        apps_by_class: RefCell::default(),
        items: RefCell::default(),
        showing: RefCell::default(),
        at: Cell::new((0, 0)),
        opened_at: Cell::new(None),
        opening: Cell::new(0),
        closing_timer: RefCell::new(None),
        after_close: RefCell::new(None),
    });
    *opened.borrow_mut() = Rc::downgrade(&board);

    for grid in &board.widgets.grids {
        let activating = board.clone();
        grid.connect_child_activated(move |_grid, child| activating.activate(item_of(child)));
    }
    // a click beside the panels, on the bare part of the window, closes the board
    let click = gtk::GestureClick::new();
    let clicked = board.clone();
    click.connect_pressed(move |_gesture, _presses, x, y| {
        let row = &clicked.widgets.row;
        if row.pick(x, y, gtk::PickFlags::DEFAULT).is_none_or(|picked| picked == *row.upcast_ref::<gtk::Widget>()) {
            clicked.hide();
        }
    });
    board.widgets.row.add_controller(click);

    let keys = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
    let typing = board.clone();
    keys.connect_key_pressed(move |_controller, key, _code, state| typing.on_key(key, state));
    board.widgets.window.add_controller(keys);
    let narrowing = board.clone();
    board.widgets.query.connect_changed(move |_| narrowing.refresh());

    board.load_apps();
    let monitor = gio::AppInfoMonitor::get();
    let reloading = board.clone();
    monitor.connect_changed(move |_| reloading.load_apps());
    let listening = board.clone();
    // GIO watches a second handle on the socket for the main loop; the messages are read from the first
    let Some(watched) = socket.try_clone().ok().and_then(|copy| gio::Socket::from_fd(copy.into()).ok()) else { return 1 };
    let arrived = move |_socket: &gio::Socket, _condition: glib::IOCondition| {
        for message in delos::messages(&socket) {
            listening.handle(&message);
        }
        glib::ControlFlow::Continue
    };
    gio::prelude::SocketExtManual::create_source(
        &watched, glib::IOCondition::IN, gio::Cancellable::NONE, Some("delos-board messages"), glib::Priority::DEFAULT, arrived,
    )
    .attach(None);
    match first_message {
        Some(message) => board.handle(&message),
        // Nothing to show yet: get the window's surface and GTK's renderer
        // made now, and the styles for the monitor in use, so that the first
        // opening does not wait for them.
        None => {
            let board = board.clone();
            glib::idle_add_local_once(move || {
                board.fit_monitor();
                gtk::prelude::WidgetExt::realize(&board.widgets.window);
                board.wings.warm(board.sizes.get().wings);
            });
        }
    }
    glib::MainLoop::new(None, false).run();
    drop(monitor);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_the_type_by_the_monitor() {
        assert_eq!(sizes_for(1400.0 / 7680.0), Sizes { wings: 1.3, type_: 1.1 }); // the G9
        assert_eq!(sizes_for(1600.0 / 1920.0), Sizes::AS_DRAWN); // a television
        assert_eq!(sizes_for(0.0), Sizes::AS_DRAWN); // one that does not say
        assert_eq!(sizes_for(f64::NAN), Sizes::AS_DRAWN);
        assert_eq!(enlarge_type("a { font-size: 14px; } b { font-size: 12px; margin: 2px; }", 1.1), "a { font-size: 15px; } b { font-size: 13px; margin: 2px; }");
    }
}
