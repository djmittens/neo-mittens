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
//! How the board opens (the delos repository's DESIGN.md section 7, read from the show's
//! footage: things arrive in turns, out of something, as an outline first,
//! and then fill and text together at one stroke). Its outline is drawn: a
//! line out of the middle that opens into the panel. Then the wings are
//! pulled out of the board's two edges. A frame's glass and what it holds
//! appear once its outline stands; what it holds then takes turns: a tile as
//! its outline and then itself, a wing part by part from the top, each part
//! as its line work and then itself. Readouts are never animated. Closing
//! undoes it faster: what the frames hold goes at once, the wings go back
//! into the edges and the board folds to its line.
//!
//! Ported from powerplant/launcher.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib, pango};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

use crate::delos::{self, Assembly};
use crate::matching::{match_score, step, COLUMNS};
use crate::wing::{self, Wings};

/// The resident process's socket and lock. Not the Python board's, so that
/// the two can run side by side.
pub const NAME: &str = "delos-board";
/// The layer's namespace, which the compositor's rules go by: the Python board's.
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
const TELEMETRY_WIDTH: i32 = 540;
const GAP: i32 = 14; // between a wing and the board

// It is meant to be over almost as soon as it starts: both frames stand
// within a sixth of a second and the last piece is in place by a quarter.
// Times are milliseconds; DELOS_BOARD_MOTION stretches them all, to study the
// motion (1 is the designed speed).
const DRAW_MS: f64 = 110.0; // the board's frame
const PULL_DELAY_MS: f64 = 40.0; // when the wings start out of the board's edges
const PULL_MS: f64 = 120.0; // and how long they take to stand
const TILE_DELAY_MS: f64 = 97.0; // when the first tile's outline appears
const TILE_STAGGER_MS: f64 = 3.0; // between a tile and the next
const TILE_FILL_MS: f64 = 24.0; // from a tile's outline to the tile itself
const BAND_MS: f64 = 10.0; // between one part of a wing and the next,
const BAND_FILL_MS: f64 = 24.0; // and from a part's line work to the part itself
const WING_PARTS: f64 = 6.0; // a wing has at most this many parts
const UNDO_MS: f64 = 80.0; // closing: the wings going back in,
const UNDO_DELAY_MS: f64 = 30.0; // then the board,
const FOLD_MS: f64 = 90.0; // folding to its line
const STAGGERED_TILES: usize = 27; // tiles that get their own turn; the rest come with the last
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

fn stylesheet(palette: &delos::Palette, motion: f64, opaque: bool) -> String {
    let colour = |name: &str| palette[name].clone();
    let (void, aqua, aqua_hi) = (colour("dl_void"), colour("dl_aqua"), colour("dl_aqua_hi"));
    let (text, text_dim, text_faint) = (colour("dl_text"), colour("dl_text_dim"), colour("dl_text_faint"));
    let rgba = delos::css_rgba;
    let glass = if opaque { 1.0 } else { 0.92 };
    // A tile is its outline first and then itself, and the tiles of a section
    // take their turns in order. Each step simply appears.
    let turns: String = (1..=STAGGERED_TILES)
        .map(|n| {
            let tile = format!(".launcher.building .launcher-item:nth-child({}{n})", if n == STAGGERED_TILES { "n+" } else { "" });
            let outline = (TILE_DELAY_MS + n as f64 * TILE_STAGGER_MS) * motion;
            format!(
                "{tile} .launcher-tile, {tile} .launcher-card {{ animation: delos-appear 1ms linear {outline}ms both; }}\n\
                 {tile} .launcher-tile > image, {tile} .launcher-name, {tile} .launcher-card > * \
                 {{ animation: delos-appear 1ms linear {}ms both; }}\n",
                outline + TILE_FILL_MS * motion
            )
        })
        .collect();
    let frames: String = [
        ("launcher", "middle", DRAW_MS, FOLD_MS, 0.0, UNDO_DELAY_MS),
        ("telemetry", "edge", PULL_MS, UNDO_MS, PULL_DELAY_MS, 0.0),
        ("telemetry-far", "edge-left", PULL_MS, UNDO_MS, PULL_DELAY_MS, 0.0),
    ]
    .iter()
    .map(|(name, build, open, close, open_delay, close_delay)| {
        delos::assemble_css(palette, &Assembly {
            name,
            build,
            open_ms: open * motion,
            close_ms: close * motion,
            open_delay_ms: open_delay * motion,
            close_delay_ms: close_delay * motion,
            opacity: glass,
        })
    })
    .collect();
    format!(
        r#"
        .launcher {{
            padding: 20px 26px 22px 26px;
            {frame}
            font-family: "Saira", "JetBrainsMono Nerd Font", sans-serif;
            font-size: 14px;
            color: {text};
        }}
        /* Frosted glass, once the board stands. GTK hands this to the
           compositor, which blurs what is behind it at its own strength; but
           GTK also draws the blur itself, over the whole of the widget that
           asks for it, whenever anything in that widget is drawn again (a
           wing: 10 to 20 ms a frame, measured). So the glass is a widget of
           its own behind each panel, with nothing in it to change. */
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
        {wings}
        {frames}
        .launcher.building .launcher-head {{ animation: delos-appear 1ms linear {head}ms both; }}
        {turns}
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
        wings = wing::css(palette, glass),
        head = TILE_DELAY_MS * motion,
    )
}

struct Widgets {
    window: gtk::Window,
    row: gtk::Box,
    panel: gtk::Box,
    stacks: [gtk::Overlay; 3], // each panel over its glass: the left wing, the board, the right wing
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
    aqua: String,
    motion: f64,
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
            let aqua = &self.aqua;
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
            .set_markup(&about.map_or(String::new(), |about| format!("<span foreground=\"{}\">\u{25a0}</span>  {about}", self.aqua)));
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

    /// Changes the classes of what unfolds and collapses: the three panels, and the glass behind each.
    fn restyle(&self, add: &[&str], remove: &[&str]) {
        let panels = [&self.widgets.panel, &self.wings.side, &self.wings.far_side];
        let glasses = self.widgets.stacks.iter().filter_map(|stack| stack.child());
        for surface in panels.into_iter().map(|panel| panel.clone().upcast::<gtk::Widget>()).chain(glasses) {
            for class in remove {
                surface.remove_css_class(class);
            }
            for class in add {
                surface.add_css_class(class);
            }
        }
    }

    fn closed(&self) {
        self.closing_timer.borrow_mut().take();
        self.widgets.window.set_visible(false);
        self.restyle(&[], &["closing"]);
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
        self.restyle(&["closing"], &["settled", "opening", "building"]);
        let close_ms = UNDO_MS.max(UNDO_DELAY_MS + FOLD_MS) * self.motion;
        let board = self.clone();
        let timer = glib::timeout_add_local_once(Duration::from_secs_f64(close_ms / 1000.0), move || board.closed());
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
        self.restyle(&["opening", "building"], &[]);
        let motion = self.motion;
        lap("laid out");
        self.wings.shown((PULL_DELAY_MS + PULL_MS * delos::STAND / 100.0) * motion, BAND_MS * motion, BAND_FILL_MS * motion);
        lap("wings read");
        widgets.window.set_visible(true);
        lap("on its way to the screen");
        widgets.query.grab_focus();
        widgets.query.set_position(-1);
        self.opened_at.set(Some(Instant::now()));
        let opening = self.opening.get() + 1;
        self.opening.set(opening);
        let later = |after_ms: f64, add: &'static [&'static str], remove: &'static [&'static str]| {
            let board = self.clone();
            glib::timeout_add_local_once(Duration::from_secs_f64(after_ms * motion / 1000.0), move || {
                if board.opening.get() == opening && board.closing_timer.borrow().is_none() && board.widgets.window.is_visible() {
                    board.restyle(add, remove);
                }
            });
        };
        later(DRAW_MS.max(PULL_DELAY_MS + PULL_MS), &[], &["opening"]);
        // When the last tile and the last part of a wing have had their turn,
        // the glass frosts. Not before: GTK draws that blur itself, over
        // whatever is drawn again, and it would cost every frame of the arrival.
        let tiles = TILE_DELAY_MS + STAGGERED_TILES as f64 * TILE_STAGGER_MS + TILE_FILL_MS;
        let wings = PULL_DELAY_MS + PULL_MS * delos::STAND / 100.0 + WING_PARTS * BAND_MS + BAND_FILL_MS;
        later(tiles.max(wings) + 8.0, &["settled"], &[]);
        later(tiles.max(wings) + 100.0 / motion, &[], &["building"]);
    }

    /// Drops the right wing, then the left one too, where the monitor is too narrow.
    fn fit_monitor(&self) {
        let mut width = 100000.0;
        if let Some(monitor) = &self.pinned {
            width = monitor.geometry().width() as f64;
        } else if let Some(monitors) = hyprctl("monitors") {
            for monitor in monitors.as_array().into_iter().flatten() {
                if monitor["focused"].as_bool().unwrap_or(false) {
                    if let Some(pixels) = monitor["width"].as_f64() {
                        width = pixels / monitor["scale"].as_f64().filter(|scale| *scale > 0.0).unwrap_or(1.0);
                    }
                }
            }
        }
        let room = width - BOARD_WIDTH as f64 - 40.0;
        let wing = (TELEMETRY_WIDTH + GAP) as f64;
        self.widgets.stacks[2].set_visible(room >= 2.0 * wing);
        self.widgets.stacks[0].set_visible(room >= wing);
    }

    fn activate(self: &Rc<Self>, item: Option<Rc<Item>>) {
        let Some(item) = item else { return };
        match &item.target {
            Target::Window(address) => {
                let focus = vec!["hyprctl".to_string(), "dispatch".to_string(), format!("hl.dsp.focus({{ window = \"address:{address}\" }})")];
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
    provider.load_from_string(&stylesheet(&palette, motion, opaque));
    // Above the user's gtk.css: that file is a whole GTK theme here, and it
    // styles text fields, scrolled areas and flow boxes. Every rule is scoped.
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_USER + 1);

    // ---- the widgets --------------------------------------------------
    let (mut heads, mut grids, mut blocks) = (Vec::new(), Vec::new(), Vec::new());
    let sections_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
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

    // a wing on each side: this machine on the left, who is at work on the
    // right. They are as tall as the board when it is the taller.
    let wings = Wings::new(&palette);
    wings.side.set_size_request(TELEMETRY_WIDTH, -1);
    wings.far_side.set_size_request(TELEMETRY_WIDTH, -1);
    // each panel stands over a pane of glass of its own size
    let over_glass = |panel: &gtk::Box| {
        let glass = gtk::Box::builder().css_classes(["delos-glass"]).build();
        let stack = gtk::Overlay::builder().child(&glass).build();
        stack.add_overlay(panel);
        stack.set_measure_overlay(panel, true);
        stack
    };
    let stacks = [over_glass(&wings.side), over_glass(&panel), over_glass(&wings.far_side)];
    stacks[1].set_valign(gtk::Align::Start);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, GAP);
    for stack in &stacks {
        row.append(stack);
    }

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
        widgets: Widgets { window, row, panel, stacks, query, scroller, sections_box, heads, grids, blocks, none, detail },
        wings,
        aqua: palette["dl_aqua"].clone(),
        motion,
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
        // made now, so that the first opening does not wait for them.
        None => {
            let window = board.widgets.window.clone();
            glib::idle_add_local_once(move || gtk::prelude::WidgetExt::realize(&window));
        }
    }
    glib::MainLoop::new(None, false).run();
    drop(monitor);
    0
}
