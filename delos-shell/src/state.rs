//! What the wings show, as plain data: this machine, and who is at work on it
//! and in the fleet. telemetry.rs fills these; draw.rs draws them. They can
//! also be read from JSON, which is how the canned scenes for the off-screen
//! renders come in.
//!
//! Sizes are in GiB, levels are 0 to 1, rates are bytes a second, durations
//! are seconds.

use serde::Deserialize;

pub const HISTORY: usize = 120; // samples kept per trend: ten minutes at one every five seconds
pub const TREND_SECONDS: f64 = 5.0;
pub const WARN_AT: f64 = 0.85; // a level from here on is amber
pub const FAIL_AT: f64 = 0.95; // and from here on red

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Gpu {
    #[serde(rename = "use")]
    pub load: f64,
    pub vram: f64,
    pub vram_used: f64,
    pub vram_total: f64,
    pub heat: f64,
    pub power: f64,
    /// Who holds the video memory: (name, GiB), the largest first.
    pub tenants: Vec<(String, f64)>,
}

impl Gpu {
    pub fn present(&self) -> bool {
        self.vram_total > 0.0
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Trends {
    pub cpu: Vec<f64>,
    pub gpu: Vec<f64>,
    pub vram: Vec<f64>,
    pub mem: Vec<f64>,
    pub down: Vec<f64>,
    pub up: Vec<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Host {
    pub gpu: Gpu,
    pub name: String,
    pub kernel: String,
    pub trends: Trends,
    pub cpu: f64,
    pub cores: Vec<f64>,
    /// The most each core did in the last minute.
    pub core_peaks: Vec<f64>,
    pub core_count: usize,
    pub cpu_heat: Option<f64>,
    pub loads: Option<(f64, f64, f64)>,
    pub tasks: u64,
    pub uptime: f64,
    pub mem_total: f64,
    pub mem_used: f64,
    pub mem: Option<f64>,
    pub swap_used: f64,
    pub disk: Option<f64>,
    pub disk_free: f64,
    pub net_down: f64,
    pub net_up: f64,
    pub net: Option<String>,
}

/// A Claude Code session running here.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Session {
    pub name: String,
    /// busy (working), shell (waiting on a command it started), waiting (on you) or idle.
    pub status: String,
    #[serde(rename = "for")]
    pub held: f64,
    pub title: String,
    pub doing: String,
}

/// One of the fleet's open workspaces, with what its mason is doing.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Unit {
    pub key: String,
    pub mason: String,
    pub ticket: Option<i64>,
    pub ident: Option<String>,
    pub repo: String,
    /// working, idle, no_turn, waiting_slot, blocked, error
    pub state: String,
    #[serde(rename = "for")]
    pub held: f64,
    pub step: Option<i64>,
    pub tool: String,
    pub arg: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Node {
    pub name: String,
    pub holder: Option<String>,
    /// (runtime, ready, how fast it answered or what is wrong)
    pub runtimes: Vec<(String, bool, String)>,
    pub waiting: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Agent {
    pub active: bool,
    pub state: String,
    pub up: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Llm {
    pub speed: f64,
    pub answers: u64,
    pub last: f64,
    pub window: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Shift {
    pub loaded: bool,
    pub name: Option<String>,
    pub paused: bool,
    pub masons: u64,
    pub queued: u64,
    pub closed: u64,
    /// Set once the answer is old.
    pub age: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Needs {
    pub total: u64,
    /// (kind, how many), the commonest first.
    pub kinds: Vec<(String, u64)>,
    pub age: Option<f64>,
}

/// The fleet's services as this node sees them. `reachable` is None on a
/// machine that is in no fleet.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct FleetInfo {
    pub reachable: Option<bool>,
    pub host: Option<String>,
    pub ok: bool,
    pub vram_free: Option<String>,
    pub version: Option<String>,
    pub nodes: Vec<Node>,
    pub leases: u64,
    pub waiting: u64,
    pub error: Option<String>,
    pub agent: Option<Agent>,
    pub ci: Option<Vec<String>>,
    pub llm: Option<Llm>,
    pub shift: Option<Shift>,
    pub needs: Option<Needs>,
    /// (provider, percent used, ceiling as a share), the fullest first.
    pub quota: Vec<(String, f64, f64)>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Fleet {
    pub node: String,
    pub sessions: Vec<Session>,
    pub workspaces: Vec<Unit>,
    pub fleet: FleetInfo,
}

/// A canned scene for the off-screen renders: {"host": ..., "fleet": ...}.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Scene {
    pub host: Host,
    pub fleet: Fleet,
}

/// A duration in the largest fitting unit: 45s, 12m, 3h, 2d.
pub fn span(seconds: f64) -> String {
    for (size, unit) in [(86400.0, "d"), (3600.0, "h"), (60.0, "m")] {
        if seconds >= size {
            return format!("{}{unit}", (seconds / size).floor() as i64);
        }
    }
    format!("{}s", seconds.max(0.0) as i64)
}

/// A transfer rate: 0 K, 340 K, 12.4 M (bytes a second).
pub fn rate(bytes_per_second: f64) -> String {
    if bytes_per_second >= 1024.0 * 1024.0 {
        format!("{:.1} M", bytes_per_second / (1024.0 * 1024.0))
    } else {
        format!("{:.0} K", bytes_per_second / 1024.0)
    }
}

/// A size in the largest fitting unit: 870M, 8.7G, 1.2T.
pub fn amount(gigabytes: f64) -> String {
    if gigabytes >= 1000.0 {
        format!("{:.1}T", gigabytes / 1024.0)
    } else if gigabytes >= 10.0 {
        format!("{gigabytes:.0}G")
    } else if gigabytes >= 1.0 {
        format!("{gigabytes:.1}G")
    } else {
        format!("{:.0}M", gigabytes * 1024.0)
    }
}

/// The colour of a level that fills up: amber near the top, red at it.
pub fn level_colour(level: f64) -> &'static str {
    if level >= FAIL_AT {
        "fail"
    } else if level >= WARN_AT {
        "warn"
    } else {
        "aqua_hi"
    }
}
