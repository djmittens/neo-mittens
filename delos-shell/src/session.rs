//! Brings a Claude Code session on this machine to the front.
//!
//! A session is a process on a terminal. More often than not that terminal is
//! a tmux pane, and then going to it takes three steps:
//!
//!   1. the pane, found by the session's terminal device;
//!   2. a tmux client to show it on: one that already shows the pane's tmux
//!      session if there is one, else the one that was used last. That client
//!      is switched to the pane. If no terminal shows tmux at all, one is
//!      started on the pane;
//!   3. the window that client's terminal is in, which is given the focus.
//!
//! A session that runs in a terminal directly is at step 3 from the start.
//!
//! A terminal that keeps all its windows in one process (ghostty does) cannot
//! be told apart by process. Then the terminal is asked: its window is given a
//! title of ours for a moment, and the window that takes that title is the one.
//!
//! The board gives the focus itself, once it has let go of the keyboard.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::telemetry::run;

const ASK_TRIES: u32 = 20; // how long a terminal is given to retitle its window: 20 looks,
const ASK_GAP: Duration = Duration::from_millis(10); // 10 ms apart

/// What is left to do to have the session in front.
#[derive(Debug, PartialEq)]
pub enum Then {
    /// Give the window with this address the focus.
    Focus(String),
    /// Start this command: a terminal on the session.
    Start(Vec<String>),
    /// It cannot be reached.
    Nothing,
}

fn said(argv: &[&str]) -> String {
    run(argv).unwrap_or_default()
}

/// The terminal device a process reads from, or None if it has none.
fn device_of(pid: i64) -> Option<String> {
    let device = fs::read_link(format!("/proc/{pid}/fd/0")).ok()?.to_string_lossy().into_owned();
    (device.starts_with("/dev/") && device != "/dev/null").then_some(device)
}

struct Pane {
    id: String,
    place: String, // session:window.pane
    session: String,
}

/// The tmux pane on this terminal device, out of what `tmux list-panes` said.
fn pane_of(listed: &str, device: &str) -> Option<Pane> {
    listed.lines().find_map(|line| match line.split('\t').collect::<Vec<_>>()[..] {
        [tty, id, place, session] if tty == device => Some(Pane { id: id.into(), place: place.into(), session: session.into() }),
        _ => None,
    })
}

/// The tmux client to show a pane of this session on, as (its terminal device, its process), out of what
/// `tmux list-clients` said.
///
/// One that already shows that session is taken before one that would have to
/// leave another; among equals, the one that was used last. None if no
/// terminal shows tmux.
fn client_for(listed: &str, session: &str) -> Option<(String, i64)> {
    listed
        .lines()
        .filter_map(|line| match line.split('\t').collect::<Vec<_>>()[..] {
            [used, pid, tty, shows] if !tty.is_empty() => Some((shows == session, used.parse::<i64>().ok()?, tty.to_string(), pid.parse().ok()?)),
            _ => None,
        })
        .max()
        .map(|(_, _, tty, pid)| (tty, pid))
}

/// The compositor's windows, as it lists them.
fn windows() -> Vec<Value> {
    let listed: Value = serde_json::from_str(&said(&["hyprctl", "clients", "-j"])).unwrap_or(Value::Null);
    listed.as_array().cloned().unwrap_or_default().into_iter().filter(|window| window["address"].is_string()).collect()
}

fn address(window: &Value) -> String {
    window["address"].as_str().unwrap_or("").to_string()
}

fn parent_of(pid: i64) -> Option<i64> {
    let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
    String::from_utf8_lossy(&stat).rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// A process's command line, as its shell would have named the terminal for it.
fn command_of(pid: i64) -> String {
    let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    String::from_utf8_lossy(&line).split('\0').filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The windows of this process, or of its nearest ancestor that has any.
fn windows_of(pid: i64) -> Vec<Value> {
    let listed = windows();
    let mut pid = Some(pid);
    for _ in 0..12 {
        let Some(at) = pid.filter(|pid| *pid > 1) else { break };
        let own: Vec<Value> = listed.iter().filter(|window| window["pid"].as_i64() == Some(at)).cloned().collect();
        if !own.is_empty() {
            return own;
        }
        pid = parent_of(at);
    }
    Vec::new()
}

/// Which of one program's windows shows this terminal device: its address, or None if none answers.
///
/// The terminal is made to title its window with a word of ours, by writing to
/// the device what any program in it could write, and the window that takes the
/// title is the one. Its own title is put back at once; where no window
/// answered (a tab that is not showing), `otherwise` is.
fn ask(device: &str, candidates: &[Value], otherwise: &str) -> Option<String> {
    let since = Instant::now();
    let mark = format!("goto-session-{}-{:p}", std::process::id(), &since);
    let mut terminal = fs::OpenOptions::new().write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(device).ok()?;
    let mut title = |title: &str| {
        let title: String = title.chars().filter(|letter| !letter.is_control()).collect();
        terminal.write_all(format!("\x1b]2;{title}\x07").as_bytes()).is_ok()
    };
    if !title(&mark) {
        return None;
    }
    let found = (0..ASK_TRIES).find_map(|_| {
        std::thread::sleep(ASK_GAP);
        let marked = windows().into_iter().find(|window| window["title"].as_str() == Some(&mark))?;
        candidates.iter().find(|window| window["address"] == marked["address"])
    });
    title(found.map_or(otherwise, |window| window["title"].as_str().unwrap_or("")));
    found.map(address)
}

/// The window that shows this process on this terminal device, as (its address or None, how it was told).
///
/// `look`: do not ask a terminal with several windows, only say that it would be asked.
fn window_of(pid: i64, device: &str, look: bool) -> (Option<String>, String) {
    let mut own = windows_of(pid);
    match own.len() {
        0 => return (None, "no window".into()),
        1 => return (Some(address(&own[0])), "its only window".into()),
        _ => {}
    }
    let count = own.len();
    if look {
        return (None, format!("one of {count} windows of {}: the terminal would be asked", own[0]["class"].as_str().unwrap_or("?")));
    }
    if let Some(asked) = ask(device, &own, &command_of(pid)) {
        return (Some(asked), format!("of {count} windows, the one that answered"));
    }
    own.sort_by_key(|window| window["focusHistoryID"].as_i64().unwrap_or(i64::MAX));
    (Some(address(&own[0])), format!("of {count} windows none answered: the one used last"))
}

/// Brings the session with this process to the front, as far as that is done here.
///
/// Returns what is left to do, and a line that says what was found and done.
/// `look`: change nothing, only say.
pub fn go(pid: i64, look: bool) -> (Then, String) {
    let Some(device) = device_of(pid) else { return (Then::Nothing, format!("session {pid}: no terminal device")) };
    let focus = |window: Option<String>| window.map_or(Then::Nothing, Then::Focus);
    let told = |window: &Option<String>| window.clone().unwrap_or_else(|| "none".into());
    let panes = said(&["tmux", "list-panes", "-a", "-F", "#{pane_tty}\t#{pane_id}\t#{session_name}:#{window_index}.#{pane_index}\t#{session_name}"]);
    let Some(pane) = pane_of(&panes, &device) else {
        let (window, how) = window_of(pid, &device, look);
        let line = format!("session {pid} on {device}, not in tmux: window {} ({how})", told(&window));
        return (focus(window), line);
    };
    let clients = said(&["tmux", "list-clients", "-F", "#{client_activity}\t#{client_pid}\t#{client_tty}\t#{client_session}"]);
    let Some((client, client_pid)) = client_for(&clients, &pane.session) else {
        // nothing shows tmux: a terminal is started on the pane (a place with ":" and "." selects window and pane)
        let start = ["uwsm-app", "-T", "--", "tmux", "attach-session", "-t", &pane.place].map(str::to_string).to_vec();
        return (Then::Start(start), format!("session {pid} in tmux pane {}, no terminal shows tmux: one is started on it", pane.place));
    };
    if !look {
        // -Z: a window that was zoomed stays zoomed, now on this pane
        said(&["tmux", "switch-client", "-Z", "-c", &client, "-t", &pane.id]);
    }
    let (window, how) = window_of(client_pid, &client, look);
    let line = format!(
        "session {pid} in tmux pane {} ({}), {}shown on the client at {client}: window {} ({how})",
        pane.place, pane.id, if look { "would be " } else { "" }, told(&window)
    );
    (focus(window), line)
}

/// The command that gives a window the focus.
pub fn focus(address: &str) -> Vec<String> {
    vec!["hyprctl".into(), "dispatch".into(), format!("hl.dsp.focus({{ window = \"address:{address}\" }})")]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_pane_and_the_client() {
        let panes = "/dev/pts/3\t%1\tmain:0.0\tmain\n/dev/pts/7\t%9\twork:2.1\twork\n";
        let pane = pane_of(panes, "/dev/pts/7").unwrap();
        assert_eq!((pane.id.as_str(), pane.place.as_str(), pane.session.as_str()), ("%9", "work:2.1", "work"));
        assert!(pane_of(panes, "/dev/pts/8").is_none());
        // the one that shows the session already, before the one used last
        let clients = "200\t11\t/dev/pts/1\tmain\n100\t12\t/dev/pts/2\twork\n150\t13\t/dev/pts/4\tmain\n";
        assert_eq!(client_for(clients, "work"), Some(("/dev/pts/2".into(), 12)));
        assert_eq!(client_for(clients, "main"), Some(("/dev/pts/1".into(), 11)));
        assert_eq!(client_for(clients, "other"), Some(("/dev/pts/1".into(), 11)));
        assert_eq!(client_for("", "main"), None);
    }
}
