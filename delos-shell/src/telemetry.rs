//! Telemetry for the board: what the machine and its agents are doing.
//!
//! Three sources, each read without blocking for long:
//!   HostSampler      CPU, memory, GPU, disk and network of this machine;
//!   claude_sessions  the Claude Code sessions running here and their state;
//!   FleetPoller      the obelisk fleet as this node sees it (foreman, warden, CI).
//!
//! Nothing here needs GTK: these return the plain data of state.rs. Ported
//! from powerplant/telemetry.py.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::state::{Agent, Fleet, FleetInfo, Gpu, Host, Llm, Needs, Node, Session, Shift, Trends, Unit, HISTORY, TREND_SECONDS};

fn read(path: impl AsRef<Path>) -> String {
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default()
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_secs_f64()).unwrap_or(0.0)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

// ---- this machine --------------------------------------------------------------

/// What nvidia-smi is asked: the card, then who holds its memory.
pub const GPU_QUERY: &str = "nvidia-smi --query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw \
     --format=csv,noheader,nounits; echo --; \
     nvidia-smi --query-compute-apps=used_memory,name --format=csv,noheader,nounits";

const PEAK_SECONDS: f64 = 60.0; // how long a core's peak is remembered

/// Samples this machine.
///
/// sample() reads /proc and /sys, which costs nothing. The GPU comes from
/// nvidia-smi, which the caller runs (it takes a moment) and hands to
/// read_gpu(). The trends take a sample every five seconds, however often
/// sample() is called, so that their time axis is even.
pub struct HostSampler {
    cpu_before: HashMap<String, (u64, u64)>, // "cpu" and each "cpuN": (busy, total) at the last sample
    net_before: Option<(String, u64, u64, Instant)>,
    cpu_sensor: Option<PathBuf>,
    gpu: Gpu,
    trends: Trends,
    trend_at: Option<Instant>,
    core_history: Vec<(Instant, Vec<f64>)>, // every core's load over the last minute
    name: String,
    kernel: String,
}

impl HostSampler {
    pub fn new() -> Self {
        let mut names: Vec<PathBuf> = fs::read_dir("/sys/class/hwmon")
            .map(|entries| entries.flatten().map(|entry| entry.path().join("name")).collect())
            .unwrap_or_default();
        names.sort();
        let cpu_sensor = names
            .into_iter()
            .find(|name| matches!(read(name).trim(), "k10temp" | "coretemp" | "zenpower"))
            .map(|name| name.with_file_name("temp1_input"));
        let name = read("/proc/sys/kernel/hostname").trim().to_uppercase();
        HostSampler {
            cpu_before: HashMap::new(),
            net_before: None,
            cpu_sensor,
            gpu: Gpu::default(),
            trends: Trends::default(),
            trend_at: None,
            core_history: Vec::new(),
            name: if name.is_empty() { "HOST".into() } else { name },
            kernel: read("/proc/sys/kernel/osrelease").trim().to_string(),
        }
    }

    fn default_interface() -> Option<String> {
        read("/proc/net/route").lines().skip(1).find_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            (fields.len() > 1 && fields[1] == "00000000").then(|| fields[0].to_string())
        })
    }

    /// Takes the output of GPU_QUERY.
    pub fn read_gpu(&mut self, reply: &str) {
        let (card, apps) = reply.split_once("--").unwrap_or((reply, ""));
        let numbers: Vec<f64> = card.trim().split(", ").filter_map(|part| part.trim().parse().ok()).collect();
        let [load, used, total, heat, power] = numbers[..] else {
            self.gpu = Gpu::default();
            return;
        };
        let mut tenants: Vec<(String, f64)> = apps
            .trim()
            .lines()
            .filter_map(|line| {
                let (megabytes, name) = line.split_once(", ")?;
                let megabytes: u64 = megabytes.trim().parse().ok()?;
                let program = name.split_whitespace().next()?.rsplit('/').next()?.to_string();
                (megabytes >= 500).then(|| (program, megabytes as f64 / 1024.0))
            })
            .collect();
        tenants.sort_by(|one, other| other.1.total_cmp(&one.1));
        self.gpu = Gpu {
            load: load / 100.0,
            vram: used / total,
            vram_used: used / 1024.0,
            vram_total: total / 1024.0,
            heat,
            power,
            tenants,
        };
    }

    /// Reads the machine.
    pub fn sample(&mut self) -> Host {
        let now = Instant::now();
        let mut reading = Host { gpu: self.gpu.clone(), name: self.name.clone(), kernel: self.kernel.clone(), ..Host::default() };

        let mut loads: HashMap<String, f64> = HashMap::new(); // "cpu" for the whole machine, "cpuN" for each core
        for line in read("/proc/stat").lines() {
            if !line.starts_with("cpu") {
                break;
            }
            let mut words = line.split_whitespace();
            let name = words.next().unwrap_or("").to_string();
            let fields: Vec<u64> = words.filter_map(|part| part.parse().ok()).collect();
            if fields.len() < 5 {
                continue;
            }
            let total: u64 = fields.iter().sum();
            let busy = total - fields[3] - fields[4];
            let load = match self.cpu_before.get(&name) {
                Some((busy_before, total_before)) if total > *total_before => {
                    busy.saturating_sub(*busy_before) as f64 / (total - total_before) as f64
                }
                _ => 0.0,
            };
            loads.insert(name.clone(), load);
            self.cpu_before.insert(name, (busy, total));
        }
        reading.cpu = loads.get("cpu").copied().unwrap_or(0.0);
        let mut numbered: Vec<(usize, f64)> =
            loads.iter().filter_map(|(name, load)| Some((name.strip_prefix("cpu")?.parse().ok()?, *load))).collect();
        numbered.sort_by_key(|(number, _)| *number);
        let cores: Vec<f64> = numbered.into_iter().map(|(_, load)| load).collect();
        self.core_history
            .retain(|(when, held)| now.duration_since(*when).as_secs_f64() <= PEAK_SECONDS && held.len() == cores.len());
        self.core_history.push((now, cores.clone()));
        reading.core_peaks = (0..cores.len())
            .map(|core| self.core_history.iter().map(|(_, held)| held[core]).fold(0.0, f64::max))
            .collect();
        reading.core_count =
            if cores.is_empty() { std::thread::available_parallelism().map_or(1, |count| count.get()) } else { cores.len() };
        reading.cores = cores;
        reading.cpu_heat = self.cpu_sensor.as_ref().map(|sensor| read(sensor).trim().parse::<f64>().unwrap_or(0.0) / 1000.0);
        let averages: Vec<String> = read("/proc/loadavg").split_whitespace().map(str::to_string).collect();
        if averages.len() >= 4 {
            let load = |at: usize| averages[at].parse().unwrap_or(0.0);
            reading.loads = Some((load(0), load(1), load(2)));
            reading.tasks = averages[3].split_once('/').and_then(|(_, tasks)| tasks.parse().ok()).unwrap_or(0);
        }
        reading.uptime = read("/proc/uptime").split_whitespace().next().and_then(|up| up.parse().ok()).unwrap_or(0.0);

        let mut memory: HashMap<&str, f64> = HashMap::new();
        let meminfo = read("/proc/meminfo");
        for line in meminfo.lines() {
            if let Some((key, rest)) = line.split_once(':') {
                if matches!(key, "MemTotal" | "MemAvailable" | "SwapTotal" | "SwapFree") {
                    let kilobytes: f64 = rest.split_whitespace().next().and_then(|size| size.parse().ok()).unwrap_or(0.0);
                    memory.insert(key, kilobytes / 1048576.0);
                }
            }
        }
        if let (Some(total), Some(available)) = (memory.get("MemTotal"), memory.get("MemAvailable")) {
            reading.mem_total = *total;
            reading.mem_used = total - available;
            reading.mem = Some(reading.mem_used / total);
        }
        reading.swap_used = memory.get("SwapTotal").unwrap_or(&0.0) - memory.get("SwapFree").unwrap_or(&0.0);

        let mut disk: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c"/".as_ptr(), &mut disk) } == 0 && disk.f_blocks > 0 {
            reading.disk = Some(1.0 - disk.f_bavail as f64 / disk.f_blocks as f64);
            reading.disk_free = disk.f_bavail as f64 * disk.f_frsize as f64 / 1024f64.powi(3);
        }

        let interface = Self::default_interface();
        for line in read("/proc/net/dev").lines() {
            let Some((name, counters)) = line.split_once(':') else { continue };
            if interface.as_deref() != Some(name.trim()) {
                continue;
            }
            let parts: Vec<u64> = counters.split_whitespace().filter_map(|part| part.parse().ok()).collect();
            if parts.len() < 9 {
                continue;
            }
            let (received, sent) = (parts[0], parts[8]);
            if let Some((before, received_before, sent_before, when)) = &self.net_before {
                let elapsed = now.duration_since(*when).as_secs_f64();
                if Some(before) == interface.as_ref() && elapsed > 0.0 {
                    reading.net_down = received.saturating_sub(*received_before) as f64 / elapsed;
                    reading.net_up = sent.saturating_sub(*sent_before) as f64 / elapsed;
                }
            }
            self.net_before = Some((name.trim().to_string(), received, sent, now));
        }
        reading.net = interface;

        if self.trend_at.is_none_or(|at| now.duration_since(at).as_secs_f64() >= TREND_SECONDS - 0.5) {
            self.trend_at = Some(now);
            let gpu = self.gpu.present();
            for (trend, value) in [
                (&mut self.trends.cpu, Some(reading.cpu)),
                (&mut self.trends.mem, reading.mem),
                (&mut self.trends.gpu, gpu.then_some(self.gpu.load)),
                (&mut self.trends.vram, gpu.then_some(self.gpu.vram)),
                (&mut self.trends.down, Some(reading.net_down)),
                (&mut self.trends.up, Some(reading.net_up)),
            ] {
                if let Some(value) = value {
                    trend.push(value);
                    if trend.len() > HISTORY {
                        trend.remove(0);
                    }
                }
            }
        }
        reading.trends = self.trends.clone();
        reading
    }
}

// ---- the Claude Code sessions here ------------------------------------------------

/// Reads the sessions, keeping what it learned from each transcript until the transcript changes.
#[derive(Default)]
pub struct Sessions {
    transcripts: HashMap<PathBuf, (SystemTime, String, String)>, // transcript -> (mtime, title, doing)
}

impl Sessions {
    /// The title of a session and the step it last started, from the end of its transcript.
    fn transcript_tail(&mut self, session_id: &str, claude: &Path) -> (String, String) {
        let Ok(projects) = fs::read_dir(claude.join("projects")) else { return Default::default() };
        let Some(path) =
            projects.flatten().map(|project| project.path().join(format!("{session_id}.jsonl"))).find(|path| path.exists())
        else {
            return Default::default();
        };
        let Ok(stamp) = fs::metadata(&path).and_then(|data| data.modified()) else { return Default::default() };
        if let Some((kept, title, doing)) = self.transcripts.get(&path) {
            if *kept == stamp {
                return (title.clone(), doing.clone());
            }
        }
        let Ok(mut file) = fs::File::open(&path) else { return Default::default() };
        let size = file.metadata().map(|data| data.len()).unwrap_or(0);
        let mut tail = Vec::new();
        if file.seek(SeekFrom::Start(size.saturating_sub(200_000))).is_err() || file.read_to_end(&mut tail).is_err() {
            return Default::default();
        }
        let text = String::from_utf8_lossy(&tail);
        let (mut title, mut doing) = (String::new(), String::new());
        for line in text.split('\n').skip(1).collect::<Vec<_>>().into_iter().rev() {
            if !title.is_empty() && !doing.is_empty() {
                break;
            }
            if !(doing.is_empty() && line.contains("\"tool_use\"") || title.is_empty() && line.contains("\"ai-title\"")) {
                continue;
            }
            let Ok(entry) = serde_json::from_str::<Value>(line) else { continue };
            if entry["type"] == "ai-title" {
                if title.is_empty() {
                    title = entry["aiTitle"].as_str().unwrap_or("").to_string();
                }
            } else if doing.is_empty() && !entry["isSidechain"].as_bool().unwrap_or(false) {
                for part in entry["message"]["content"].as_array().into_iter().flatten() {
                    if part["type"] == "tool_use" {
                        let step = &part["input"];
                        let target = step["file_path"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("");
                        doing = match step["description"].as_str().filter(|said| !said.is_empty()) {
                            Some(said) => said.to_string(),
                            None => [part["name"].as_str().unwrap_or(""), target]
                                .into_iter()
                                .filter(|word| !word.is_empty())
                                .collect::<Vec<_>>()
                                .join(" "),
                        };
                    }
                }
            }
        }
        self.transcripts.insert(path, (stamp, title.clone(), doing.clone()));
        (title, doing)
    }

    /// The Claude Code sessions running on this machine, the busiest first.
    ///
    /// Claude Code keeps a file per session with its name and its status: busy
    /// (working), shell (waiting on a command it started) or idle (waiting for
    /// you). One that went idle less than `fresh` seconds ago is waiting on you.
    pub fn read(&mut self, fresh: f64) -> Vec<Session> {
        let claude = home().join(".claude");
        let now = unix_now();
        let mut sessions = Vec::new();
        for entry in fs::read_dir(claude.join("sessions")).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|kind| kind != "json") {
                continue;
            }
            let Ok(state) = serde_json::from_str::<Value>(&read(&path)) else { continue };
            let Some(pid) = state["pid"].as_i64() else { continue };
            if !Path::new(&format!("/proc/{pid}")).exists() {
                continue;
            }
            let (title, doing) = self.transcript_tail(state["sessionId"].as_str().unwrap_or(""), &claude);
            let mut status = state["status"].as_str().unwrap_or("idle").to_string();
            let held = (now - state["statusUpdatedAt"].as_f64().unwrap_or(now * 1000.0) / 1000.0).max(0.0);
            let name = state["name"].as_str().filter(|name| !name.is_empty()).map(str::to_string).unwrap_or_else(|| {
                let folder = state["cwd"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("");
                if folder.is_empty() { "session".to_string() } else { folder.to_string() }
            });
            let doing = if status == "idle" { String::new() } else { doing };
            if status == "idle" && held < fresh {
                status = "waiting".into();
            }
            sessions.push(Session { name, status, held, title, doing });
        }
        let order = |session: &Session| match session.status.as_str() {
            "busy" => 0,
            "shell" => 1,
            _ => 2,
        };
        sessions.sort_by(|one, other| order(one).cmp(&order(other)).then(one.held.total_cmp(&other.held)));
        sessions
    }
}

// ---- the fleet -------------------------------------------------------------------

const QUICK_SECONDS: f64 = 6.0;
const SHIFT_SECONDS: f64 = 60.0;
const NEEDS_SECONDS: f64 = 300.0;
const LLM_WINDOW_MINUTES: u64 = 15;

#[derive(Default)]
struct Gathered {
    units: Vec<Unit>,  // the fleet's open workspaces
    found: FleetInfo,  // what the quick sources said last
    quick_running: bool,
    quick_at: Option<Instant>,
    slow_running: bool,
    shift_at: Option<Instant>,
    needs_at: Option<Instant>,
    shift: Option<(Shift, Instant)>, // dispatch's last answers, and when each was got
    needs: Option<(Needs, Instant)>,
    quota: Vec<(String, f64, f64)>,
}

/// The obelisk fleet as this node sees it.
///
/// Its sources are requests and commands that can take a while, so poll()
/// gathers on threads and state() hands out the last result.
///
/// The fleet's own state comes from the fleet's host, over the address this
/// node enrolled with. Two kinds of source there:
///   - warden answers from what it already holds, in a tenth of a second:
///     the workspaces and their masons, foreman's nodes and GPU queue.
///     These are asked every few seconds while the board is up.
///   - dispatch works its answer out on request. The live shift takes it one
///     to five seconds and the list of what waits on a human six to twelve,
///     so these are asked rarely and their last answer is kept.
///
/// The rest is read on this machine. On a machine outside the fleet
/// "reachable" stays None and only what is local is filled in.
#[derive(Clone)]
pub struct FleetPoller {
    gathered: Arc<Mutex<Gathered>>,
    base: Option<String>,
    host: Option<String>,
    node_id: String,
}

fn due(at: Option<Instant>, seconds: f64) -> bool {
    at.is_none_or(|at| at.elapsed().as_secs_f64() >= seconds)
}

impl FleetPoller {
    pub fn new() -> Self {
        let mut poller = FleetPoller {
            gathered: Arc::default(),
            base: None,
            host: None,
            node_id: read("/proc/sys/kernel/hostname").trim().to_string(),
        };
        // {"id": ..., "warden": "https://host:port"}
        let node: Value = serde_json::from_str(&read(home().join(".config/warden-agent/node.json"))).unwrap_or(Value::Null);
        if let Some((scheme, rest)) = node["warden"].as_str().and_then(|url| url.split_once("://")) {
            let hostname = rest.split(['/', ':']).next().unwrap_or("");
            if !scheme.is_empty() && !hostname.is_empty() {
                // the web API is on the default port of the same host
                poller.base = Some(format!("{scheme}://{hostname}/warden/api"));
                poller.host = Some(hostname.split('.').next().unwrap_or(hostname).to_string());
                if let Some(id) = node["id"].as_str().filter(|id| !id.is_empty()) {
                    poller.node_id = id.to_string();
                }
                poller.gathered.lock().unwrap().found =
                    FleetInfo { reachable: Some(false), host: poller.host.clone(), error: Some("asking".into()), ..FleetInfo::default() };
            }
        }
        poller
    }

    /// What the fleet panel draws, but for the sessions: this node's name, the open workspaces, and the fleet's services.
    pub fn state(&self) -> Fleet {
        let gathered = self.gathered.lock().unwrap();
        let mut fleet = gathered.found.clone();
        // dispatch's last answers, marked with their age once they are old
        fleet.shift = gathered.shift.as_ref().map(|(shift, got)| {
            let age = got.elapsed().as_secs_f64();
            Shift { age: (age > 3.0 * SHIFT_SECONDS).then_some(age), ..shift.clone() }
        });
        fleet.needs = gathered.needs.as_ref().map(|(needs, got)| {
            let age = got.elapsed().as_secs_f64();
            Needs { age: (age > 3.0 * NEEDS_SECONDS).then_some(age), ..needs.clone() }
        });
        fleet.quota = gathered.quota.clone();
        Fleet {
            node: self.node_id.clone(),
            sessions: Vec::new(),
            workspaces: if fleet.reachable == Some(true) { gathered.units.clone() } else { Vec::new() },
            fleet,
        }
    }

    /// Gathers again whatever is due. Returns at once.
    pub fn poll(&self) {
        let mut gathered = self.gathered.lock().unwrap();
        if !gathered.quick_running && due(gathered.quick_at, QUICK_SECONDS) {
            gathered.quick_running = true;
            gathered.quick_at = Some(Instant::now());
            let poller = self.clone();
            std::thread::spawn(move || poller.gather_quick());
        }
        if self.base.is_some()
            && !gathered.slow_running
            && (due(gathered.shift_at, SHIFT_SECONDS) || due(gathered.needs_at, NEEDS_SECONDS))
        {
            gathered.slow_running = true;
            let poller = self.clone();
            std::thread::spawn(move || poller.gather_slow());
        }
    }

    fn gather_quick(&self) {
        let mut found = FleetInfo { reachable: None, host: self.host.clone(), ..FleetInfo::default() };
        let mut units = None;
        if self.base.is_some() {
            let asked = (|| -> Result<(Value, Value, Value), String> {
                Ok((self.fetch("/workspaces", 5)?, self.fetch("/fleet/healthz", 5)?, self.fetch("/fleet/sched", 5)?))
            })();
            match asked {
                Ok((workspaces, health, schedule)) => {
                    units = Some(open_units(&workspaces));
                    found.reachable = Some(true);
                    found.ok = health["ok"].as_bool().unwrap_or(false);
                    found.vram_free = match &health["vram_free_total"] {
                        Value::String(free) => Some(free.clone()),
                        Value::Null => None,
                        other => Some(other.to_string()),
                    };
                    found.version = health["update_channel"]["version"].as_str().map(str::to_string);
                    found.nodes = nodes(&health, &schedule);
                    (found.leases, found.waiting) = queue(&schedule);
                }
                Err(error) => {
                    // off the tailnet, or the fleet's host is down
                    found.reachable = Some(false);
                    found.error = Some(error.chars().take(44).collect());
                }
            }
        }
        found.agent = agent();
        found.ci = ci_jobs();
        found.llm = llm();
        let mut gathered = self.gathered.lock().unwrap();
        if let Some(units) = units {
            gathered.units = units;
        }
        gathered.found = found;
        gathered.quick_running = false;
    }

    fn gather_slow(&self) {
        let (shift_due, needs_due) = {
            let mut gathered = self.gathered.lock().unwrap();
            let asked = (due(gathered.shift_at, SHIFT_SECONDS), due(gathered.needs_at, NEEDS_SECONDS));
            let now = Some(Instant::now());
            if asked.0 {
                gathered.shift_at = now;
            }
            if asked.1 {
                gathered.needs_at = now;
            }
            asked
        };
        if shift_due {
            // on a failure the last answer stays, and shows its age
            if let Ok(live) = self.fetch("/shift/live", 20) {
                let mut gathered = self.gathered.lock().unwrap();
                gathered.shift = Some((shift(&live), Instant::now()));
                gathered.quota = quota(&live);
            }
        }
        if needs_due {
            if let Ok(reply) = self.fetch("/shift/needs", 30) {
                self.gathered.lock().unwrap().needs = Some((needs(&reply), Instant::now()));
            }
        }
        self.gathered.lock().unwrap().slow_running = false;
    }

    fn fetch(&self, path: &str, timeout: u64) -> Result<Value, String> {
        let base = self.base.as_deref().ok_or("no fleet")?;
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(timeout)).build();
        let reply = agent.get(&format!("{base}{path}")).call().map_err(|error| match error {
            ureq::Error::Status(code, _) => format!("HTTP {code}"),
            ureq::Error::Transport(transport) => transport.message().unwrap_or("unreachable").to_string(),
        })?;
        reply.into_json().map_err(|error| error.to_string())
    }
}

/// The open workspaces, in the order of their tickets, each with what its mason is doing.
fn open_units(workspaces: &Value) -> Vec<Unit> {
    let now = unix_now();
    let text = |value: &Value| value.as_str().unwrap_or("").to_string();
    let mut units: Vec<Unit> = workspaces
        .as_array()
        .into_iter()
        .flatten()
        .filter(|workspace| workspace["state"] == "active")
        .map(|workspace| {
            let (activity, pulse) = (&workspace["activity"], &workspace["pulse"]);
            // what it is for: a ticket, else a pull request, else its kind ("session")
            let ticket = workspace["ticket_number"].as_i64().filter(|ticket| *ticket != 0);
            let pull = text(&workspace["pr"]).rsplit('/').next().unwrap_or("").to_string();
            let ident = match ticket {
                Some(ticket) => ticket.to_string(),
                None if !pull.is_empty() && pull.chars().all(|c| c.is_ascii_digit()) => format!("P{pull}"),
                None => {
                    let kind = [text(&workspace["kind"]), text(&workspace["repo"]), "?".to_string()]
                        .into_iter()
                        .find(|word| !word.is_empty())
                        .unwrap_or_default();
                    kind.chars().take(3).collect::<String>().to_uppercase()
                }
            };
            let tool = [text(&pulse["tool"]), text(&workspace["turn"])].into_iter().find(|word| !word.is_empty()).unwrap_or_default();
            let arg = match &pulse["arg"] {
                Value::String(arg) => arg.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            Unit {
                key: Some(text(&workspace["slug"])).filter(|slug| !slug.is_empty()).unwrap_or_else(|| ident.clone()),
                mason: Some(text(&workspace["mason"])).filter(|mason| !mason.is_empty()).unwrap_or_else(|| "?".into()),
                ticket,
                ident: Some(ident),
                repo: text(&workspace["repo"]),
                state: Some(text(&activity["state"])).filter(|state| !state.is_empty()).unwrap_or_else(|| "idle".into()),
                held: (now - activity["since"].as_f64().filter(|since| *since != 0.0).unwrap_or(now)).max(0.0),
                step: pulse["step"].as_i64(),
                tool,
                arg: arg.split_whitespace().collect::<Vec<_>>().join(" "),
            }
        })
        .collect();
    units.sort_by(|one, other| {
        (one.ticket.is_none(), one.ticket.unwrap_or(0), &one.key).cmp(&(other.ticket.is_none(), other.ticket.unwrap_or(0), &other.key))
    });
    units
}

fn shift(live: &Value) -> Shift {
    if !live["loaded"].as_bool().unwrap_or(false) {
        return Shift::default();
    }
    Shift {
        loaded: true,
        name: Some(live["name"].as_str().filter(|name| !name.is_empty()).unwrap_or("shift").to_string()),
        paused: live["paused"].as_bool().unwrap_or(false),
        masons: live["masons"].as_array().map_or(0, |masons| masons.len() as u64),
        queued: live["plan"]["queue"].as_array().map_or(0, |queue| queue.len() as u64),
        closed: live["closed"].as_u64().unwrap_or(0),
        age: None,
    }
}

/// What waits on a human: how many things, and of which kinds, the commonest first.
fn needs(reply: &Value) -> Needs {
    let mut kinds: Vec<(String, u64)> = Vec::new();
    for item in reply["items"].as_array().into_iter().flatten() {
        let kind = item["kind"].as_str().unwrap_or("other").replace('_', " ");
        match kinds.iter_mut().find(|(known, _)| *known == kind) {
            Some((_, count)) => *count += 1,
            None => kinds.push((kind, 1)),
        }
    }
    let total = kinds.iter().map(|(_, count)| count).sum();
    kinds.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    kinds.truncate(4);
    Needs { total, kinds, age: None }
}

/// The short reason at the end of a runtime's "NOT READY: ...: connection refused [...]" line.
fn why(state: &str) -> String {
    let state = state.find('[').map_or(state, |at| &state[..at]).trim_end();
    state.rsplit(": ").next().unwrap_or(state).chars().take(40).collect()
}

/// The fleet's nodes: each one's runtimes with whether they are ready, and who holds its GPU.
fn nodes(health: &Value, schedule: &Value) -> Vec<Node> {
    let mut found: Vec<Node> = Vec::new();
    fn node<'a>(found: &'a mut Vec<Node>, name: &str) -> &'a mut Node {
        if let Some(at) = found.iter().position(|node| node.name == name) {
            return &mut found[at];
        }
        found.push(Node { name: name.to_string(), ..Node::default() });
        found.last_mut().unwrap()
    }
    // "ready" maps "<node>/<runtime>" to "ok 12ms" or to what is wrong
    let mut ready: Vec<(&String, &Value)> = health["ready"].as_object().into_iter().flatten().collect();
    ready.sort_by_key(|(name, _)| name.as_str());
    for (name, state) in ready {
        let (machine, runtime) = name.split_once('/').unwrap_or((name, ""));
        let state = state.as_str().map(str::to_string).unwrap_or_else(|| state.to_string());
        let ok = state.starts_with("ok");
        let said = if ok { state.get(3..).unwrap_or("").to_string() } else { why(&state) };
        node(&mut found, machine).runtimes.push((runtime.to_string(), ok, said));
    }
    for entry in schedule.as_array().into_iter().flatten() {
        let at = node(&mut found, entry["node"].as_str().unwrap_or(""));
        at.holder = [&entry["hold_by"], &entry["current"]].into_iter().find_map(|who| who.as_str().filter(|who| !who.is_empty())).map(str::to_string);
        at.waiting = entry["queued"].as_array().into_iter().flatten().map(|queue| queue["waiting"].as_u64().filter(|n| *n != 0).unwrap_or(1)).sum();
    }
    found.sort_by(|one, other| one.name.cmp(&other.name));
    found
}

/// How many GPU leases are out across the fleet, and how many requests wait for one.
fn queue(schedule: &Value) -> (u64, u64) {
    let entries: Vec<&Value> = schedule.as_array().into_iter().flatten().collect();
    (
        entries.iter().map(|entry| entry["active_leases"].as_u64().unwrap_or(0)).sum(),
        entries
            .iter()
            .flat_map(|entry| entry["queued"].as_array().into_iter().flatten())
            .map(|queue| queue["waiting"].as_u64().filter(|n| *n != 0).unwrap_or(1))
            .sum(),
    )
}

/// The providers' quotas as (provider, percent used, ceiling as a share), the fullest first.
fn quota(live: &Value) -> Vec<(String, f64, f64)> {
    let mut found: Vec<(String, f64, f64)> = live["quota"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(provider, quota)| {
            (provider.clone(), quota["percent"].as_f64().unwrap_or(0.0), quota["ceiling"].as_f64().filter(|c| *c != 0.0).unwrap_or(1.0))
        })
        .collect();
    found.sort_by(|one, other| other.1.total_cmp(&one.1));
    found
}

/// Runs a command and returns what it printed, or None when it cannot be run or takes over four seconds.
fn run(argv: &[&str]) -> Option<String> {
    let mut child = Command::new(argv[0]).args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut output = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut said = Vec::new();
        let _ = output.read_to_end(&mut said);
        String::from_utf8_lossy(&said).into_owned()
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < Duration::from_secs(4) => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    reader.join().ok()
}

/// Seconds on the clock systemd stamps its units with.
fn monotonic() -> f64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    time.tv_sec as f64 + time.tv_nsec as f64 / 1e9
}

/// Whether this machine's fleet agent is running, and for how long. None where there is none.
fn agent() -> Option<Agent> {
    let state = run(&[
        "systemctl", "--user", "show", "warden-agent.service", "--property=ActiveState,ActiveEnterTimestampMonotonic,LoadState",
    ])?;
    let fields: HashMap<&str, &str> = state.lines().filter_map(|line| line.split_once('=')).collect();
    if fields.get("LoadState") != Some(&"loaded") {
        return None;
    }
    let active = fields.get("ActiveState") == Some(&"active");
    let entered: f64 = fields.get("ActiveEnterTimestampMonotonic").and_then(|stamp| stamp.parse().ok()).unwrap_or(0.0);
    Some(Agent {
        active,
        state: fields.get("ActiveState").unwrap_or(&"unknown").to_string(),
        up: if active { monotonic() - entered / 1e6 } else { 0.0 },
    })
}

/// The CI jobs running on this machine, one container each, as "workflow/job 3m".
fn ci_jobs() -> Option<Vec<String>> {
    let reply = run(&["podman", "ps", "--format", "{{.Names}}\t{{.RunningFor}}"])?;
    Some(
        reply
            .lines()
            .filter_map(|line| {
                // GITEA-ACTIONS-TASK-<n>-WORKFLOW-<workflow>-JOB-<job>-<16 or more hex digits>\t<running for>
                let (name, running) = line.split_once('\t')?;
                let rest = name.strip_prefix("GITEA-ACTIONS-TASK-")?;
                let (task, rest) = rest.split_once("-WORKFLOW-")?;
                let (workflow, rest) = rest.split_once("-JOB-")?;
                let (job, tail) = rest.rsplit_once('-')?;
                let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
                if task.is_empty() || !task.chars().all(|c| c.is_ascii_digit()) || tail.len() < 16 || !tail.chars().all(hex) {
                    return None;
                }
                let running = running.strip_suffix(" ago").unwrap_or(running).replace("About ", "").replace("Less than ", "<");
                Some(format!("{workflow}/{job} {running}"))
            })
            .collect(),
    )
}

/// The local language model: how fast it answers and how busy it is. None if it has not answered lately.
///
/// Read from the journal of the companion-lab container, where the strata
/// engine reports every answer it finishes:
///     [strata] done: 105 tokens in 10 s (85.2 tok/s) ...
fn llm() -> Option<Llm> {
    let since = format!("-{LLM_WINDOW_MINUTES} min");
    let reply = run(&[
        "journalctl", "-b", "-t", "companion-lab", "--no-pager", "-o", "short-unix", "--since", &since, "-g", r"\[strata\] done: ",
    ])?;
    let answers: Vec<(f64, f64)> = reply
        .lines()
        .filter_map(|line| {
            let stamp: f64 = line.split_whitespace().next()?.parse().ok()?;
            let done = &line[line.find("[strata] done: ")?..];
            let speed = done[done.find('(')? + 1..].split(" tok/s)").next()?.parse().ok()?;
            Some((stamp, speed))
        })
        .collect();
    let last = answers.last()?;
    let recent: Vec<f64> = answers.iter().rev().take(10).map(|(_, speed)| *speed).collect();
    Some(Llm {
        speed: recent.iter().sum::<f64>() / recent.len() as f64,
        answers: answers.len() as u64,
        last: unix_now() - last.0,
        window: LLM_WINDOW_MINUTES,
    })
}
