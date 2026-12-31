//! Draws the fleet panel.
//!
//! One question owns it: does anything need you? Everything that waits on a
//! person is gathered into one list, the most pressing first, and that list is
//! the panel's figure. Who is at work (the Claude sessions here and the fleet's
//! workspaces), what they are doing and the state of the machinery are support:
//! small, underneath, and only loud where they turn into something that needs
//! you (then they are in the list too).
//!
//! What each means of the design language is spent on:
//!   size        the one huge numeral is how many things wait; names are the
//!               things themselves; everything else is small print
//!   place       what waits is at the top and gets all the room that is left
//!   solid fill  only on what waits on a person and is serious; all else is
//!               outline, so the solid shapes are read first
//!   colour      red: something is stopped or broken; amber: something waits on
//!               a person; aqua: routine, and structure; blue: at work; faint: idle
//!   brackets    a count or a state; two slashes, a status note
//!   chips       a numbered chip and a leader for each thing in the list
//!   a ruler     how long each thing has waited, all on one scale

use crate::arrival::Part;
use crate::draw::{centred, fitted, right, vitals, Reading, VITALS_HIGH};
use crate::ink::{round, Ink, Live, Piece};
use crate::state::{self, span, Fleet, Target, WARN_AT};

const NEED_HIGH: f64 = 34.0; // a row of the list
const NEED_ROWS: f64 = 4.0; // the fewest rows the list is given
const FIGURE_HIGH: f64 = 58.0 + VITALS_HIGH + 7.0; // its strip, the numeral, the count by kind
const CELL_WIDE: f64 = 34.0; // a unit in the roster
const CELL_HIGH: f64 = 22.0;
const CELL_GAP: f64 = 4.0;
const ROSTER_LABEL: f64 = 58.0;
const DOING_HIGH: f64 = 13.0;
const DOING_ROWS: usize = 3; // the lines kept for the units at work however long the list above them is
const UNIT_ID_WIDE: f64 = 34.0; // the column a unit's ID is written in
const MACHINERY_HIGH: f64 = 62.0;

/// The kinds of things that wait, the most pressing first: (kind, its name, its colour, whether its chip is solid).
const KINDS: [(&str, &str, &str, bool); 4] = [
    ("you", "ON YOU", "warn", true),       // a session on this machine waits for your answer
    ("down", "DOWN", "fail", true),        // a part of the machinery does not answer
    ("andon", "ANDON", "fail", true),      // a ticket is stopped for want of access no mason has
    ("shelved", "SHELVED", "warn", true),  // the fleet gave a ticket up until someone takes it off the shelf
];

/// The colour of a unit in this state.
fn state_colour(status: &str) -> &'static str {
    match status {
        "busy" => "busy",
        "waiting" => "warn",
        "fail" => "fail",
        _ => "aqua", // in a shell: waiting on something it started; or idle
    }
}

fn joined(parts: &[&str], with: &str) -> String {
    parts.iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join(with)
}

fn age(seconds: f64) -> String {
    span(seconds).to_uppercase()
}

/// Something that waits on a person.
struct Waiting {
    kind: String,
    about: String, // what it is called
    title: String, // what is wrong, in words
    age: Option<f64>,
    open: Option<Target>,
}

impl Waiting {
    /// Its kind's name, its colour, and whether its chip is solid.
    fn look(&self) -> (String, &'static str, bool) {
        match KINDS.iter().find(|(kind, ..)| *kind == self.kind) {
            Some((_, name, colour, solid)) => (name.to_string(), colour, *solid),
            // a kind the fleet has that is not known here is shown under its own name
            None => (self.kind.replace('_', " ").to_uppercase(), "text_dim", false),
        }
    }
}

/// Everything that waits on a person, the most pressing first, the longest-waiting first within a kind.
///
/// From three places: the sessions on this machine that wait for your answer,
/// the machinery that does not answer, and the fleet's own list of what needs a
/// person.
fn waiting(s: &Fleet) -> Vec<Waiting> {
    let fleet = &s.fleet;
    let mut found: Vec<Waiting> = s
        .sessions
        .iter()
        .filter(|session| session.status == "waiting")
        .map(|session| Waiting {
            kind: "you".into(),
            about: session.name.clone(),
            title: if session.title.is_empty() { "a session here waits for your answer".into() } else { session.title.clone() },
            age: Some(session.held),
            open: session.pid.map(Target::Session),
        })
        .collect();
    let mut down = |about: String, title: String| found.push(Waiting { kind: "down".into(), about, title, age: None, open: None });
    if fleet.reachable == Some(false) {
        let error = fleet.error.as_deref().unwrap_or("unreachable");
        down(fleet.host.clone().unwrap_or("fleet".into()), format!("the fleet does not answer: {error}"));
    } else {
        for (part, reason) in &fleet.faults {
            down(part.clone(), format!("does not answer: {reason}"));
        }
    }
    if let Some(agent) = fleet.agent.as_ref().filter(|agent| !agent.active) {
        down(format!("{}/agent", s.node), format!("this machine's place in the cluster (k3s-agent) is {}", agent.state));
    }
    for node in &fleet.nodes {
        for (runtime, _, reason) in node.runtimes.iter().filter(|(_, ready, _)| !ready) {
            down(format!("{}/{runtime}", node.name), format!("not ready: {reason}"));
        }
    }
    for (provider, used, ceiling) in &fleet.quota {
        if *used >= ceiling * 100.0 {
            down(format!("quota/{provider}"), format!("{used:.0}% used, at its ceiling of {:.0}%", ceiling * 100.0));
        }
    }
    for item in fleet.needs.iter().flat_map(|needs| &needs.items) {
        found.push(Waiting {
            kind: item.kind.clone(),
            about: if item.about.is_empty() { item.kind.clone() } else { item.about.clone() },
            title: item.title.clone(),
            age: item.since.filter(|since| *since > 0.0 && s.now > 0.0).map(|since| (s.now - since).max(0.0)),
            open: (!item.href.is_empty()).then(|| Target::Url(item.href.clone())),
        });
    }
    let order = |item: &Waiting| KINDS.iter().position(|(kind, ..)| *kind == item.kind).unwrap_or(KINDS.len());
    let waited = |item: &Waiting| item.age.unwrap_or(0.0);
    found.sort_by(|one, other| order(one).cmp(&order(other)).then(waited(other).total_cmp(&waited(one))));
    found
}

/// One session or workspace.
struct Unit {
    /// What waits on a person about it and stops or holds it (a session that
    /// waits for your answer, a ticket with its andon pulled or shelved), as
    /// (its kind's name, its colour, how long it has waited). Such a unit is
    /// drawn filled in that colour, as its row in the list of what waits is.
    waits: Option<(String, &'static str, Option<f64>)>,
    id: String,
    /// busy, fail, waiting (on you), shell (on something it started) or idle
    status: &'static str,
    state: String,
    held: f64,
    name: String,
    about: String,
    open: Option<Target>,
}

impl Unit {
    /// Its state and how long it has been in it: what waits on a person about it, if anything does.
    fn standing(&self) -> String {
        match &self.waits {
            Some((label, _, Some(waited))) => format!("{label} {}", age(*waited)),
            Some((label, _, None)) => label.clone(),
            None => format!("{} {}", self.state, age(self.held)),
        }
    }

    fn idle(&self) -> bool {
        self.status == "idle" && self.waits.is_none()
    }

    fn colour(&self) -> &'static str {
        self.waits.as_ref().map_or_else(|| state_colour(self.status), |(_, colour, _)| colour)
    }

    /// Its ID, as much as a cell holds.
    fn short(&self) -> String {
        self.id.chars().take(4).collect()
    }
}

/// Who is at work: the sessions on this machine, and the fleet's open workspaces.
fn units_of(s: &Fleet, items: &[Waiting]) -> (Vec<Unit>, Vec<Unit>) {
    // what waits about a thing, by what it is called (a session's name, "repo#number"): the most pressing
    let waits = |about: &str| {
        items.iter().find(|item| item.look().2 && item.about == about).map(|item| {
            let (label, colour, _) = item.look();
            (label, colour, item.age)
        })
    };
    let sessions = s
        .sessions
        .iter()
        .map(|session| {
            // `neo-mittens-08` is 08
            let name = &session.name;
            let id = match name.rsplit_once('-') {
                Some((head, tail)) if !head.is_empty() && (1..=3).contains(&tail.chars().count()) => tail.to_string(),
                _ => name.chars().take(2).collect(),
            };
            let status = ["busy", "shell", "waiting", "fail"].into_iter().find(|status| *status == session.status).unwrap_or("idle");
            Unit {
                waits: waits(name),
                id: id.to_uppercase(),
                status,
                state: if status == "waiting" { "ON YOU".into() } else { session.status.to_uppercase() },
                held: session.held,
                name: name.to_uppercase(),
                about: joined(&[&session.title, &session.doing], "  ›  "),
                open: session.pid.map(Target::Session),
            }
        })
        .collect();
    let workspaces = s
        .workspaces
        .iter()
        .map(|unit| {
            let (status, state) = match (unit.state.as_str(), unit.step) {
                ("working", Some(step)) => ("busy", format!("STEP{step}")),
                ("working", None) => ("busy", "BUSY".into()),
                ("waiting", _) => ("shell", "QUEUED".into()),
                ("error", _) => ("fail", "ERROR".into()),
                (other, _) => ("idle", other.to_uppercase()),
            };
            let mason = unit.mason.to_uppercase();
            // a thing that waits names a ticket or a pull request: this workspace's, if either number is its own
            let numbers = [unit.ticket, unit.pull];
            Unit {
                waits: numbers.iter().flatten().find_map(|number| waits(&format!("{}#{number}", unit.repo))),
                status,
                state,
                held: unit.held,
                name: format!("{mason} {}{}", if unit.ticket.is_some() { "#" } else { "" }, unit.ident),
                id: unit.ident.clone(),
                about: joined(&[&unit.repo, &joined(&[&unit.tool, &unit.arg], " ")], "  ›  "),
                // the forge sends an issue's address on to the pull request, where the number is one's
                open: s.fleet.forge.as_ref().zip(numbers.into_iter().flatten().next())
                    .map(|(forge, number)| Target::Url(format!("{forge}/{}/issues/{number}", unit.repo))),
            }
        })
        .collect();
    (sessions, workspaces)
}

/// The units that are not idle: the busy first, then the broken, those waiting on you, those in a shell.
fn at_work<'a>(units: impl IntoIterator<Item = &'a Unit>) -> Vec<&'a Unit> {
    let order = |unit: &Unit| ["busy", "fail", "waiting", "shell"].iter().position(|status| *status == unit.status);
    let mut found: Vec<&Unit> = units.into_iter().filter(|unit| order(unit).is_some()).collect();
    found.sort_by_key(|unit| order(unit));
    found
}

/// The idle units, the one that was at work last first.
fn rested(units: &[Unit]) -> Vec<&Unit> {
    let mut found: Vec<&Unit> = units.iter().filter(|unit| unit.status == "idle").collect();
    found.sort_by(|one, other| one.held.total_cmp(&other.held));
    found
}

/// How many units stand in a row of the roster.
fn across(wide: f64) -> usize {
    ((wide - ROSTER_LABEL + CELL_GAP) / (CELL_WIDE + CELL_GAP)).floor().max(1.0) as usize
}

fn roster_rows(count: usize, wide: f64) -> f64 {
    count.div_ceil(across(wide)).min(2) as f64
}

/// The height of what stands under the list: who is at work, in the least room, and the machinery.
fn support_height(sessions: &[Unit], workspaces: &[Unit], wide: f64) -> f64 {
    let roster: f64 = [sessions, workspaces].iter().map(|units| roster_rows(units.len(), wide) * (CELL_HIGH + CELL_GAP) + 2.0).sum();
    18.0 + roster + at_work(sessions.iter().chain(workspaces)).len().min(DOING_ROWS) as f64 * DOING_HIGH + 12.0 + MACHINERY_HIGH
}

/// The least height the fleet panel needs for what it has to show, at this width.
pub fn fleet_height(s: &Fleet, wide: f64) -> f64 {
    let (sessions, workspaces) = units_of(s, &waiting(s));
    let list = 18.0 + NEED_ROWS * NEED_HIGH + 12.0;
    FIGURE_HIGH + 8.0 + 28.0 + 10.0 + list + support_height(&sessions, &workspaces, wide)
}

/// Draws the fleet panel: what waits on you, and under it who is at work and on what machinery.
pub fn draw_fleet(ink: &Ink, wide: f64, high: f64, s: &Fleet) {
    let fleet = &s.fleet;
    let items = waiting(s);
    let (sessions, workspaces) = units_of(s, &items);
    let asked = fleet.reachable == Some(true);

    let note = match (fleet.reachable, &fleet.shift) {
        (None, _) if fleet.host.is_none() => s.node.to_uppercase(),
        (None, _) => "//NO FLEET".into(),
        (Some(false), _) => "//UNREACHABLE".into(),
        (_, None) => "//DISPATCH SILENT".into(),
        (_, Some(shift)) if !shift.loaded => "//NO SHIFT".into(),
        (_, Some(shift)) if shift.paused => "//SHIFT PAUSED".into(),
        (_, Some(shift)) => format!("//SHIFT {}", shift.name.as_deref().unwrap_or("").to_uppercase()),
    };
    // Nothing said about what waits is not "nothing waits": either the fleet is
    // still working it out, or dispatch does not answer.
    let asking = asked && fleet.needs.is_none() && fleet.shift.is_some();
    let unknown = match &fleet.needs {
        Some(needs) => needs.age.map(|old| format!("{} OLD", age(old))),
        None if asking => Some("ASKING".into()),
        None => fleet.reachable.map(|_| "UNKNOWN".into()),
    };
    // what is gravest among them names the state: something stopped or broken before something that only waits
    let gravest = ["fail", "warn"].iter().find_map(|tint| items.iter().find(|item| item.look().1 == *tint)).or(items.first());
    let (state, colour) = match gravest {
        Some(item) => {
            let (label, colour, _) = item.look();
            (format!("{} {label}", items.iter().filter(|other| other.kind == item.kind).count()), colour)
        }
        None if asking => ("ASKING".into(), "text_dim"),
        None if asked && fleet.needs.is_none() => ("UNKNOWN".into(), "text_dim"),
        None => ("CLEAR".into(), "ok"),
    };
    let rows: Vec<(&str, u64)> = match fleet.shift.as_ref().filter(|shift| shift.loaded) {
        Some(shift) => vec![("MASONS", shift.masons), ("QUEUE", shift.queued), ("CLOSED", shift.closed)],
        None => Vec::new(),
    };
    let reading = |name: &str, kinds: &[&str], none: &str| -> Reading {
        let mine: Vec<&Waiting> = items.iter().filter(|item| kinds.contains(&item.kind.as_str())).collect();
        let Some(first) = mine.first() else { return (name.into(), "--".into(), none.into(), "text_faint") };
        let longest = mine.iter().filter_map(|item| item.age).reduce(f64::max);
        (name.into(), format!("{:02}", mine.len()), longest.map_or("NOW".into(), |longest| format!("MAX {}", age(longest))), first.look().1)
    };
    let host = fleet.host.as_deref().unwrap_or("fleet").to_uppercase();
    let path = if fleet.reachable.is_some() { format!("DISPATCH/{host}") } else { "CLAUDE/SESSIONS".into() };
    let readings = [
        reading("HERE", &["you", "down"], "ALL WELL"),
        reading("ANDON", &["andon"], unknown.as_deref().unwrap_or("LINE RUNS")),
        reading("SHELVED", &["shelved"], unknown.as_deref().unwrap_or("NONE")),
    ];
    let local = fleet.host.is_none() && fleet.reachable.is_none();
    let readings = if local { &readings[..1] } else { &readings[..] };
    let mut y = figure(ink, wide, (&path, &note), &format!("{:02}", items.len()), &state, colour, &rows, readings);
    y = age_ruler(ink, y + 8.0, wide, &items);

    // The list is as long as what waits, up to what leaves the support
    // underneath its least. Who is at work comes right under it and is written
    // out in whatever room is left above the machinery, which keeps the panel's
    // foot: when little waits on you, the panel tells you more about who is at
    // work.
    let under = support_height(&sessions, &workspaces, wide);
    let room = ((high - under - (y + 10.0) - 18.0 - 12.0) / NEED_HIGH).floor().max(NEED_ROWS) as usize;
    let nothing = if asking {
        ("//ASKING THE FLEET WHAT WAITS", "text_dim")
    } else if asked && fleet.needs.is_none() {
        ("//DISPATCH DOES NOT SAY WHAT WAITS", "text_dim")
    } else {
        ("//NOTHING WAITS ON YOU", "ok")
    };
    y = needs_list(ink, y + 10.0, wide, &items, room, nothing);

    y = roster(ink, y + 12.0, wide, s, &sessions, &workspaces);
    let bottom = if local { high } else { high - MACHINERY_HIGH };
    doing(ink, y, wide, &sessions, &workspaces, bottom - 12.0 - y);
    if !local {
        machinery(ink, bottom, wide, s);
    }
}

/// The panel's figure: how many things wait on you, the largest thing on it.
///
/// Beside the numeral, what is gravest among them in brackets, and under that
/// the count by kind in small numerals, each with how long its oldest has
/// waited. `rows` are a few keys at the right.
#[allow(clippy::too_many_arguments)]
fn figure(ink: &Ink, wide: f64, strip: (&str, &str), count: &str, state: &str, colour: &str, rows: &[(&str, u64)], readings: &[Reading]) -> f64 {
    ink.text(0.0, 9.0, strip.0, "micro", "text_faint");
    right(ink, wide, 9.0, strip.1, "micro", "text_dim");
    ink.block(0.0, 14.0, wide, 1.0, "aqua", 0.22);
    ink.mark(Part::Identity, 0.0, 0.0, wide, 17.0);
    let numeral_wide = ink.measure(count, "figure");
    ink.text(-3.0, 92.0, count, "figure", colour);
    ink.mark(Part::Vital, 0.0, 18.0, numeral_wide + 2.0, FIGURE_HIGH - 18.0);
    let left = numeral_wide + 14.0;
    for (line, word) in ["WAITS", "ON YOU"].iter().enumerate() {
        right(ink, left + 36.0, 31.0 + line as f64 * 12.0, word, "label", "text_dim");
    }
    ink.block(left + 43.0, 22.0, 1.0, 24.0, "aqua", 0.6);
    let lockup: [Piece; 3] = [("[", "title", "aqua", 1.0), (state, "title", colour, 1.0), ("]", "title", "aqua", 0.0)];
    ink.run(left + 52.0, 45.0, &lockup, 0.0);
    for (line, (key, value)) in rows.iter().enumerate() {
        let (key, value) = (format!("{key}:"), format!("{value:02}"));
        ink.run(wide, 27.0 + line as f64 * 11.0, &[(&key, "micro", "text_faint", 6.0), (&value, "micro", "text_dim", 0.0)], 1.0);
    }
    ink.mark(Part::Identity, numeral_wide + 2.0, 18.0, wide - numeral_wide - 2.0, 34.0);
    vitals(ink, left, 58.0, wide - left, readings, "stat")
}

/// Every waiting thing as a tick on one scale of how long it has waited.
///
/// Ten minutes at the left, a month at the right, each tenfold the same width:
/// a fresh thing and a forgotten one are both plain to see.
fn age_ruler(ink: &Ink, y: f64, wide: f64, items: &[Waiting]) -> f64 {
    let (low, top) = (600.0_f64, 30.0 * 86400.0_f64);
    ink.mark(Part::Scale, 0.0, y, wide, 28.0);
    ink.text(0.0, y + 14.0, "WAITED", "label", "text_faint");
    let (left, length) = (54.0, wide - 54.0 - 2.0);
    let place = |seconds: f64| left + length * (seconds.clamp(low, top).ln() - low.ln()) / (top.ln() - low.ln());
    ink.block(left, y + 15.0, length + 1.0, 1.0, "aqua", 0.4);
    for (seconds, name, align) in [(low, "10M", 0.0), (3600.0, "1H", 0.5), (86400.0, "1D", 0.5), (864000.0, "10D", 0.5), (top, "30D", 1.0)] {
        ink.block(round(place(seconds)), y + 15.0, 1.0, 4.0, "aqua", 0.6);
        ink.text_at(place(seconds), y + 27.0, name, "micro", "text_faint", 1.0, align, None);
    }
    // the most pressing are drawn last, on top
    for item in items.iter().rev() {
        if let Some(waited) = item.age {
            ink.block(round(place(waited)), y + 3.0, 2.0, 11.0, item.look().1, 0.9);
        }
    }
    y + 28.0
}

/// What waits, one thing to a row: a numbered chip, what it is called, its kind and its wait, what is wrong.
/// `nothing`: what is said, and in which colour, where there is none.
fn needs_list(ink: &Ink, y: f64, wide: f64, items: &[Waiting], room: usize, nothing: (&str, &str)) -> f64 {
    let shown = &items[..items.len().min(room)];
    let tab_wide = ink.tab(0.0, y, "WAITING", "slate3", "text");
    ink.block(0.0, y + 14.0, wide, 1.0, "slate3", 1.0);
    ink.mark(Part::Plain, 0.0, y, wide, 16.0);
    let count = format!("{:02}", items.len());
    ink.run(tab_wide + 8.0, y + 11.0, &[("[", "micro", "aqua", 3.0), (&count, "micro", "text", 3.0), ("]", "micro", "aqua", 0.0)], 0.0);
    if items.len() > shown.len() {
        right(ink, wide, y + 11.0, &format!("//{} MORE", items.len() - shown.len()), "micro", "text_faint");
    }
    let mut y = y + 18.0;
    if shown.is_empty() {
        ink.mark(Part::Line, 0.0, y, wide, NEED_HIGH);
        ink.text(0.0, y + 20.0, nothing.0, "micro", nothing.1);
        return y + NEED_HIGH;
    }
    for (place, item) in shown.iter().enumerate() {
        let (label, colour, solid) = item.look();
        let waited = item.age.map_or(String::new(), |waited| format!(" {}", age(waited)));
        ink.opens(0.0, y, wide, NEED_HIGH, &item.open, None);
        y = row(ink, y, wide, &Row {
            chip: 24.0,
            id: &format!("{:02}", place + 1),
            name: &item.about.to_uppercase(),
            tail: &format!("//{label}{waited}"),
            under: &item.title,
            colour,
            solid,
            live: false,
            idle: false,
        });
    }
    y
}

/// A thing in full: a chip, its name, its state at the right, and under them, on a leader from the chip, a line about it.
struct Row<'a> {
    chip: f64, // how wide the chip is
    id: &'a str,
    name: &'a str,
    tail: &'a str,
    under: &'a str,
    colour: &'a str,
    solid: bool,
    live: bool, // an outlined chip with a strong left edge, as a thing that is live has
    idle: bool,
}

fn row(ink: &Ink, y: f64, wide: f64, r: &Row) -> f64 {
    let (chip, colour) = (r.chip, r.colour);
    ink.mark(Part::Plain, 0.0, y + 2.0, chip + 6.0, NEED_HIGH - 5.0);
    ink.mark(Part::Line, chip + 6.0, y + 2.0, wide - chip - 6.0, 16.0);
    ink.mark(Part::Line, chip + 6.0, y + 19.0, wide - chip - 6.0, 14.0);
    if r.solid {
        ink.block(0.0, y + 4.0, chip, 14.0, colour, 1.0);
    } else {
        ink.outline(0.0, y + 4.0, chip, 14.0, colour, if r.idle { 0.28 } else { 0.85 });
    }
    if r.live {
        ink.block(0.0, y + 4.0, 2.0, 14.0, colour, 1.0);
    }
    let faint = |otherwise| if r.idle { "text_faint" } else { otherwise };
    centred(ink, chip / 2.0 + if r.live { 1.0 } else { 0.0 }, y + 15.0, r.id, "tab", if r.solid { "void" } else { faint(colour) });
    let tail = right(ink, wide, y + 15.0, r.tail, "micro", faint(colour));
    fitted(ink, chip + 9.0, y + 15.0, r.name, "name", if r.idle { "text_dim" } else { "text" }, wide - chip - 22.0 - tail);
    let leader = if r.idle { 0.28 } else { 0.7 };
    ink.block(chip / 2.0, y + 18.0, 1.0, 9.0, colour, leader);
    ink.block(chip / 2.0, y + 26.0, chip / 2.0 + 4.0, 1.0, colour, leader);
    fitted(ink, chip + 9.0, y + 30.0, r.under, "mono", faint("text_dim"), wide - chip - 9.0);
    y + NEED_HIGH
}

/// Who is at work, small: a cell for each session here and each of the fleet's workspaces.
fn roster(ink: &Ink, y: f64, wide: f64, s: &Fleet, sessions: &[Unit], workspaces: &[Unit]) -> f64 {
    let tab_wide = ink.tab(0.0, y, "AT WORK", "slate3", "text");
    ink.block(0.0, y + 14.0, wide, 1.0, "slate3", 1.0);
    ink.mark(Part::Plain, 0.0, y, wide, 16.0);
    let mut tally: Vec<(String, &str)> = Vec::new();
    for (status, word) in [("busy", "BUSY"), ("shell", "SHELL"), ("waiting", "WAIT"), ("fail", "FAILED"), ("idle", "IDLE")] {
        let count = sessions.iter().chain(workspaces).filter(|unit| unit.status == status).count();
        if count > 0 {
            tally.push((format!("//{count} {word}"), if status == "idle" { "text_faint" } else { state_colour(status) }));
        }
    }
    let pieces: Vec<Piece> = tally
        .iter()
        .enumerate()
        .map(|(place, (string, colour))| (string.as_str(), "micro", *colour, if place + 1 == tally.len() { 0.0 } else { 9.0 }))
        .collect();
    ink.run(wide, y + 11.0, &pieces, 1.0);
    if tally.is_empty() {
        ink.text(tab_wide + 8.0, y + 11.0, "//NOBODY", "micro", "text_faint");
    }
    let mut y = y + 18.0;
    let across = across(wide);
    let here = if s.node.is_empty() { "LOCAL" } else { &s.node };
    for (name, units) in [(here, sessions), (s.fleet.host.as_deref().unwrap_or("FLEET"), workspaces)] {
        if units.is_empty() {
            continue;
        }
        ink.text(0.0, y + 15.0, &name.to_uppercase().chars().take(8).collect::<String>(), "micro", "text_faint");
        let shown = &units[..units.len().min(across * 2)];
        for (place, unit) in shown.iter().enumerate() {
            let (column, line) = ((place % across) as f64, (place / across) as f64);
            unit_cell(ink, ROSTER_LABEL + column * (CELL_WIDE + CELL_GAP), y + line * (CELL_HIGH + CELL_GAP), unit);
        }
        y += roster_rows(shown.len(), wide) * (CELL_HIGH + CELL_GAP) + 2.0;
    }
    y
}

/// One session or workspace as a small cell: outlined when idle, edged when at work, hatched when broken.
fn unit_cell(ink: &Ink, x: f64, y: f64, unit: &Unit) {
    let (colour, idle) = (unit.colour(), unit.idle());
    ink.mark(Part::Tile, x, y, CELL_WIDE, CELL_HIGH);
    ink.opens(x - 1.0, y - 1.0, CELL_WIDE + 2.0, CELL_HIGH + 2.0, &unit.open, Some(format!("{}  //{}", unit.name, unit.standing())));
    let waits = unit.waits.is_some();
    if waits {
        // filled, as whatever waits on a person is
        ink.fill_path(&ink.notched(x, y, CELL_WIDE, CELL_HIGH, 5.0, true), colour, 1.0);
    } else {
        if unit.status == "fail" {
            ink.hatch(x + 1.0, y + 1.0, CELL_WIDE - 2.0, CELL_HIGH - 2.0, "fail", 0.45);
        }
        ink.stroke_path(&ink.notched_edge(x, y, CELL_WIDE, CELL_HIGH, 5.0, true), colour, if idle { 0.22 } else { 0.95 }, ink.hair(), &[]);
        if !idle {
            ink.block(x, y, 2.0, CELL_HIGH, colour, 1.0);
        }
    }
    if unit.status == "busy" {
        // the live mark, above the ID, clear of its last figure
        let (at, size, colour) = ((x + CELL_WIDE - 10.0, y + 2.0), 4.0, if waits { "void" } else { colour });
        match &ink.live {
            Some(live) => live.borrow_mut().push(Live::Mark { x: at.0, y: at.1, size, colour: colour.into() }),
            None => ink.block(at.0, at.1, size, size, colour, 1.0),
        }
    }
    let (middle, tint) = if waits { (0.0, "void") } else if idle { (0.0, "text_faint") } else { (1.0, colour) };
    centred(ink, x + CELL_WIDE / 2.0 + middle, y + 15.0, &unit.short(), "tab", tint);
}

/// The units written out, in the room there is.
///
/// A unit is a line (its ID, its name, the step in hand, its state and how
/// long) or, where there is room, a row of two as the list of what waits has
/// them. The room is given out in this order:
///
///   1. a line each to whatever is at work, then to the idle sessions here
///      (they are yours, and a click takes you to one);
///   2. rows instead of lines to the sessions here, all of them or none, then
///      likewise to the fleet's workspaces that are at work;
///   3. lines to the fleet's idle workspaces.
///
/// They are written in the roster's order: here first, then the fleet. What
/// does not fit is counted in a last line.
fn doing(ink: &Ink, y: f64, wide: f64, sessions: &[Unit], workspaces: &[Unit], room: f64) {
    let mut wanted = at_work(sessions.iter().chain(workspaces));
    wanted.extend(rested(sessions));
    let rest = rested(workspaces);
    let fit = (room / DOING_HIGH).floor().max(0.0) as usize;
    if fit < 1 || wanted.len() + rest.len() == 0 {
        return;
    }
    let has = |units: &[&Unit], unit: &Unit| units.iter().any(|other| std::ptr::eq(*other, unit));
    let cut = wanted.len() > fit || (wanted.len() == fit && !rest.is_empty());
    let kept = if rest.is_empty() { 0.0 } else { DOING_HIGH }; // for the idle workspaces, were it only to say how many they are
    let mut spare = 0.0;
    if cut {
        wanted.truncate(fit - 1); // the last line says how many more there are
    } else {
        spare = room - wanted.len() as f64 * DOING_HIGH - kept;
    }
    let working = at_work(workspaces);
    let step = NEED_HIGH - DOING_HIGH; // what a row takes more than a line
    let mut in_rows: Vec<&Unit> = Vec::new();
    for group in [sessions.iter().collect::<Vec<_>>(), working.clone()] {
        let group: Vec<&Unit> = group.into_iter().filter(|unit| has(&wanted, unit)).collect();
        if !group.is_empty() && spare >= group.len() as f64 * step {
            spare -= group.len() as f64 * step;
            in_rows.extend(group);
        }
    }
    let mut lines: &[&Unit] = &[];
    if !cut {
        let left = ((spare + kept) / DOING_HIGH).floor().max(0.0) as usize;
        lines = if rest.len() <= left { &rest } else { &rest[..left.saturating_sub(1)] };
    }
    let mut y = y;
    for unit in at_work(sessions).into_iter().chain(rested(sessions)).chain(working).filter(|unit| has(&wanted, unit)) {
        y = if has(&in_rows, unit) { unit_row(ink, y, wide, unit) } else { unit_line(ink, y, wide, unit) };
    }
    for unit in lines {
        y = unit_line(ink, y, wide, unit);
    }
    let more = sessions.len() + workspaces.len() - wanted.len() - lines.len();
    if more > 0 {
        // its line was kept for it above
        ink.mark(Part::Line, 0.0, y, wide, DOING_HIGH);
        ink.text(0.0, y + 10.0, &format!("//{more} MORE"), "micro", "text_faint");
    }
}

/// A unit on one line: its ID, its name, what it is about, and at the right its state and how long.
fn unit_line(ink: &Ink, y: f64, wide: f64, unit: &Unit) -> f64 {
    let idle = unit.idle();
    let colour = if idle { "text_faint" } else { unit.colour() };
    ink.mark(Part::Line, 0.0, y, wide, DOING_HIGH);
    ink.opens(-5.0, y, wide + 10.0, DOING_HIGH, &unit.open, None);
    let tail = right(ink, wide, y + 10.0, &unit.standing(), "micro", colour);
    ink.text(0.0, y + 10.0, &unit.short(), "micro", colour);
    let mut left = UNIT_ID_WIDE;
    left += fitted(ink, left, y + 10.0, &unit.name, "micro", if idle { "text_dim" } else { "text" }, (wide - UNIT_ID_WIDE - tail) * 0.55) + 8.0;
    let about = format!("›  {}", if unit.about.is_empty() { "—" } else { &unit.about });
    fitted(ink, left, y + 10.0, &about, "micro", if idle { "text_faint" } else { "text_dim" }, wide - tail - 10.0 - left);
    y + DOING_HIGH
}

/// A unit in full, laid out as a thing that waits is. Its chip is filled only where something waits on a person about it.
fn unit_row(ink: &Ink, y: f64, wide: f64, unit: &Unit) -> f64 {
    ink.opens(0.0, y, wide, NEED_HIGH, &unit.open, None);
    row(ink, y, wide, &Row {
        chip: UNIT_ID_WIDE,
        id: &unit.short(),
        name: &unit.name,
        tail: &format!("//{}", unit.standing()),
        under: if unit.about.is_empty() { "—" } else { &unit.about },
        colour: unit.colour(),
        solid: unit.waits.is_some(),
        live: unit.waits.is_none() && !unit.idle(),
        idle: unit.idle(),
    })
}

fn runtime_code(runtime: &str) -> String {
    match runtime {
        "comfyui" => "CMF".into(),
        "llama" => "LLM".into(),
        "tunnel" => "TUN".into(),
        other => other.chars().take(3).collect::<String>().to_uppercase(),
    }
}

/// The machinery, in one band: the foreman and each node with its runtimes, then four readings beside them.
fn machinery(ink: &Ink, y: f64, wide: f64, s: &Fleet) {
    let fleet = &s.fleet;
    let tab_wide = ink.tab(0.0, y, "CLUSTER", "slate3", "text");
    ink.block(0.0, y + 14.0, wide, 1.0, "slate3", 1.0);
    ink.mark(Part::Plain, 0.0, y, wide, 16.0);
    let down = fleet.nodes.iter().flat_map(|node| &node.runtimes).filter(|(_, ready, _)| !ready).count();
    let (words, colour) = match fleet.reachable {
        None => ("//THIS MACHINE IS IN NO FLEET".to_string(), "text_faint"),
        Some(false) => ("//UNREACHABLE".to_string(), "fail"),
        Some(true) if down > 0 => (format!("//{down} RUNTIME{} DOWN", if down == 1 { "" } else { "S" }), "fail"),
        Some(true) if fleet.nodes.is_empty() => ("//FOREMAN SILENT".to_string(), "fail"),
        Some(true) => ("//EVERY RUNTIME READY".to_string(), "text_faint"),
    };
    ink.text(tab_wide + 8.0, y + 11.0, &words, "micro", colour);
    let top = y + 20.0;
    let comb_wide = 250.0;
    ink.mark(Part::Comb, 0.0, top, comb_wide, MACHINERY_HIGH - 20.0);
    if fleet.reachable == Some(true) {
        let mut columns = vec![("FOREMAN".to_string(), vec![(if fleet.ok { "OK" } else { "DEG" }.to_string(), fleet.ok)])];
        let mut nodes: Vec<&state::Node> = fleet.nodes.iter().collect();
        nodes.sort_by_key(|node| !node.name.eq_ignore_ascii_case(&s.node)); // this machine first
        for node in nodes.into_iter().take(2) {
            let chips = node.runtimes.iter().take(3).map(|(runtime, ready, _)| (runtime_code(runtime), *ready)).collect();
            columns.push((node.name.to_uppercase(), chips));
        }
        let mut left = 0.0;
        for (name, chips) in &columns {
            ink.text(left, top + 9.0, &name.chars().take(9).collect::<String>(), "micro", "text_dim");
            for (place, (code, ready)) in chips.iter().enumerate() {
                let at = left + 11.0 + 24.0 * place as f64;
                let fill = if *ready { ink.mixed("aqua", 0.2) } else { "fail".into() };
                ink.fill_path(&Ink::hexagon(at, top + 27.0, 12.5), &fill, 1.0);
                let (edge, alpha) = if *ready { ("aqua", 0.6) } else { ("fail", 1.0) };
                ink.stroke_path(&Ink::hexagon(at, top + 27.0, 12.0), edge, alpha, ink.hair(), &[]);
                centred(ink, at, top + 30.5, code, "micro", if *ready { "text" } else { "void" });
            }
            left += (24.0 * chips.len() as f64 + 12.0).max(58.0);
        }
    }
    // the four readings, two by two: (caption, value, tint)
    let mut cells: Vec<(String, String, Option<&str>)> = Vec::new();
    if let Some(models) = &fleet.models {
        let loaded = models.loaded.first().map_or("NONE LOADED".into(), |model| model.to_uppercase().chars().take(12).collect());
        cells.push(("LLM".into(), loaded, (models.leases + models.waiting > 0).then_some("busy")));
    }
    if fleet.reachable == Some(true) {
        let busy = fleet.leases + fleet.waiting > 0;
        let value = if busy { format!("{} OUT {} WAIT", fleet.leases, fleet.waiting) } else { "FREE".into() };
        cells.push(("GPU".into(), value, busy.then_some("busy")));
    }
    for (provider, used, ceiling) in fleet.quota.iter().take(2) {
        // the fullest
        let tint = if *used >= ceiling * 100.0 { Some("fail") } else if *used >= WARN_AT * ceiling * 100.0 { Some("warn") } else { None };
        cells.push((provider.to_uppercase().chars().take(7).collect(), format!("{used:.0}/{:.0}%", ceiling * 100.0), tint));
    }
    let gap = 6.0;
    let cell_wide = (wide - comb_wide - 10.0 - gap) / 2.0;
    for (place, (caption, value, tint)) in cells.iter().take(4).enumerate() {
        let left = round(comb_wide + 10.0 + (place % 2) as f64 * (cell_wide + gap));
        let cell_top = top + (place / 2) as f64 * 21.0;
        ink.mark(Part::Service, left, cell_top, round(cell_wide), 18.0);
        ink.block(left, cell_top, round(cell_wide), 18.0, &tint.map_or("slate1".into(), |tint| ink.mixed(tint, 0.2)), 1.0);
        ink.block(left, cell_top, 2.0, 18.0, tint.unwrap_or("slate3"), 1.0);
        ink.text(left + 7.0, cell_top + 12.0, caption, "micro", "text_faint");
        right(ink, left + round(cell_wide) - 6.0, cell_top + 12.0, value, "micro", tint.filter(|tint| *tint != "busy").unwrap_or("text"));
    }
}
