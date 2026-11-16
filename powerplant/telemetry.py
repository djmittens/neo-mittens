"""Telemetry for the launcher board: what the machine and its agents are doing.

Three sources, each read without blocking for long:
  Host            CPU, memory, GPU, disk and network of this machine;
  claude_sessions the Claude Code sessions running here and their state;
  Fleet           the obelisk fleet as this node sees it (foreman, warden, CI).

Nothing here needs GTK: these return plain dictionaries. telemetry_draw.py
draws them as two panels, and panels() at the end of this file puts those on
the board and keeps them fresh.
"""
import glob
import json
import math
import os
import re
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter

HISTORY = 120  # samples kept per trend: ten minutes at one every five seconds
TREND_SECONDS = 5
WARN_AT = 0.85  # a level from here on is amber
FAIL_AT = 0.95  # and from here on red


def _read(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as file:
            return file.read()
    except OSError:
        return ""


class Host:
    """Samples this machine.

    sample() reads /proc and /sys, which costs nothing. The GPU comes from
    nvidia-smi, which the caller runs (it takes a moment) and hands to
    read_gpu(). The trends take a sample every five seconds, however often
    sample() is called, so that their time axis is even.
    """

    GPU_QUERY = (
        "nvidia-smi --query-gpu=utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw"
        " --format=csv,noheader,nounits; echo --;"
        " nvidia-smi --query-compute-apps=used_memory,name --format=csv,noheader,nounits")
    PEAK_SECONDS = 60  # how long a core's peak is remembered

    def __init__(self):
        self.cpu_before = {}  # "cpu" and each "cpuN": (busy, total) at the last sample
        self.net_before = None
        self.cpu_sensor = self.find_cpu_sensor()
        self.gpu = {}
        self.trends = {"cpu": [], "gpu": [], "vram": [], "mem": [], "down": [], "up": []}
        self.trend_at = 0.0
        self.core_history = []  # (when, every core's load) over the last minute
        self.name = (os.uname().nodename or "host").upper()
        self.kernel = os.uname().release

    @staticmethod
    def find_cpu_sensor():
        for name_file in sorted(glob.glob("/sys/class/hwmon/hwmon*/name")):
            if _read(name_file).strip() in ("k10temp", "coretemp", "zenpower"):
                return os.path.join(os.path.dirname(name_file), "temp1_input")
        return None

    @staticmethod
    def default_interface():
        for line in _read("/proc/net/route").splitlines()[1:]:
            fields = line.split()
            if len(fields) > 1 and fields[1] == "00000000":
                return fields[0]
        return None

    def read_gpu(self, reply):
        """Takes the output of GPU_QUERY."""
        card, _, apps = reply.partition("--")
        try:
            use, used, total, heat, power = (float(part) for part in card.strip().split(", "))
        except ValueError:
            self.gpu = {}
            return
        tenants = []
        for line in apps.strip().splitlines():
            megabytes, _, name = line.partition(", ")
            if megabytes.strip().isdigit() and int(megabytes) >= 500:
                tenants.append((os.path.basename(name.split()[0]), int(megabytes) / 1024))
        self.gpu = {
            "use": use / 100, "vram": used / total, "vram_used": used / 1024,
            "vram_total": total / 1024, "heat": heat, "power": power,
            "tenants": sorted(tenants, key=lambda tenant: -tenant[1]),
        }

    def sample(self):
        """Reads the machine. Sizes are in GiB, levels are 0 to 1, rates are bytes a second."""
        now = time.monotonic()
        reading = {"gpu": self.gpu, "name": self.name, "kernel": self.kernel, "trends": self.trends}

        loads = {}  # "cpu" for the whole machine, "cpuN" for each core
        for line in _read("/proc/stat").splitlines():
            if not line.startswith("cpu"):
                break
            name, *fields = line.split()
            fields = [int(part) for part in fields]
            busy, total = sum(fields) - fields[3] - fields[4], sum(fields)
            before = self.cpu_before.get(name)
            loads[name] = (busy - before[0]) / (total - before[1]) if before and total > before[1] else 0.0
            self.cpu_before[name] = (busy, total)
        reading["cpu"] = loads.get("cpu", 0.0)
        cores = [loads[name] for name in sorted((name for name in loads if name != "cpu"), key=lambda n: int(n[3:]))]
        self.core_history = [(when, held) for when, held in self.core_history
                             if now - when <= self.PEAK_SECONDS and len(held) == len(cores)] + [(now, cores)]
        reading["cores"] = cores
        reading["core_peaks"] = [max(held[core] for _, held in self.core_history) for core in range(len(cores))]
        reading["core_count"] = len(cores) or os.cpu_count() or 1
        reading["cpu_heat"] = int(_read(self.cpu_sensor) or 0) / 1000 if self.cpu_sensor else None
        averages = _read("/proc/loadavg").split()
        if len(averages) >= 4:
            reading["loads"] = tuple(float(average) for average in averages[:3])
            reading["tasks"] = int(averages[3].partition("/")[2] or 0)
        reading["uptime"] = float((_read("/proc/uptime").split() or ["0"])[0])

        memory = {}
        for line in _read("/proc/meminfo").splitlines():
            key, _, rest = line.partition(":")
            if key in ("MemTotal", "MemAvailable", "SwapTotal", "SwapFree"):
                memory[key] = int(rest.split()[0]) / 1048576
        if "MemTotal" in memory and "MemAvailable" in memory:
            reading["mem_total"] = memory["MemTotal"]
            reading["mem_used"] = memory["MemTotal"] - memory["MemAvailable"]
            reading["mem"] = reading["mem_used"] / memory["MemTotal"]
        reading["swap_used"] = memory.get("SwapTotal", 0) - memory.get("SwapFree", 0)

        try:
            disk = os.statvfs("/")
            reading["disk"] = 1 - disk.f_bavail / disk.f_blocks
            reading["disk_free"] = disk.f_bavail * disk.f_frsize / 1024 ** 3
        except OSError:
            pass

        interface = self.default_interface()
        for line in _read("/proc/net/dev").splitlines():
            name, _, counters = line.partition(":")
            if interface and name.strip() == interface:
                parts = counters.split()
                received, sent = int(parts[0]), int(parts[8])
                if self.net_before and self.net_before[0] == interface and now > self.net_before[3]:
                    elapsed = now - self.net_before[3]
                    reading["net_down"] = (received - self.net_before[1]) / elapsed
                    reading["net_up"] = (sent - self.net_before[2]) / elapsed
                self.net_before = (interface, received, sent, now)
        reading["net"] = interface

        if now - self.trend_at >= TREND_SECONDS - 0.5:
            self.trend_at = now
            for trend, value in (("cpu", reading["cpu"]), ("mem", reading.get("mem")),
                                 ("gpu", self.gpu.get("use")), ("vram", self.gpu.get("vram")),
                                 ("down", reading.get("net_down", 0.0)), ("up", reading.get("net_up", 0.0))):
                if value is not None:
                    self.trends[trend] = (self.trends[trend] + [value])[-HISTORY:]
        return reading


_transcript_cache = {}  # transcript path -> (mtime, title, doing)


def _transcript_tail(session_id, home):
    """The title of a session and the step it last started, from the end of its transcript."""
    paths = glob.glob(os.path.join(home, "projects", "*", f"{session_id}.jsonl"))
    if not paths:
        return "", ""
    path = paths[0]
    try:
        stamp = os.stat(path).st_mtime
        if _transcript_cache.get(path, (None,))[0] == stamp:
            return _transcript_cache[path][1:]
        with open(path, "rb") as file:
            file.seek(max(0, os.path.getsize(path) - 200_000))
            lines = file.read().decode("utf-8", "replace").split("\n")[1:]
    except OSError:
        return "", ""
    title = doing = ""
    for line in reversed(lines):
        if title and doing:
            break
        if not doing and '"tool_use"' in line or not title and '"ai-title"' in line:
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            if entry.get("type") == "ai-title":
                title = title or entry.get("aiTitle", "")
            elif not doing and not entry.get("isSidechain"):
                for part in (entry.get("message") or {}).get("content") or []:
                    if isinstance(part, dict) and part.get("type") == "tool_use":
                        step = part.get("input") or {}
                        target = os.path.basename(step.get("file_path") or "")
                        doing = (step.get("description")
                                 or " ".join(filter(None, [part.get("name", ""), target])))
    _transcript_cache[path] = (stamp, title, doing)
    return title, doing


def claude_sessions(home=None):
    """The Claude Code sessions running on this machine, the busiest first.

    Claude Code keeps a file per session with its name and its status: busy
    (working), shell (waiting on a command it started) or idle (waiting for
    you).
    """
    home = home or os.path.expanduser("~/.claude")
    now = time.time()
    sessions = []
    for path in glob.glob(os.path.join(home, "sessions", "*.json")):
        try:
            with open(path, encoding="utf-8") as file:
                state = json.load(file)
        except (OSError, ValueError):
            continue
        if not os.path.exists(f"/proc/{state.get('pid')}"):
            continue
        title, doing = _transcript_tail(state.get("sessionId", ""), home)
        status = state.get("status", "idle")
        sessions.append({
            "name": state.get("name") or os.path.basename(state.get("cwd", "")) or "session",
            "pid": state.get("pid"),
            "status": status,
            "for": max(0, now - state.get("statusUpdatedAt", now * 1000) / 1000),
            "title": title,
            "doing": doing if status != "idle" else "",
        })
    order = {"busy": 0, "shell": 1}
    return sorted(sessions, key=lambda session: (order.get(session["status"], 2), session["for"]))


class Fleet:
    """The obelisk fleet as this node sees it.

    Its sources are requests and commands that can take a while, so poll()
    gathers on threads and state() hands out the last result.

    The fleet's own state comes from the fleet's host, over the address this
    node enrolled with. Two kinds of source there:
      - warden answers from what it already holds, in a tenth of a second:
        the workspaces and their masons, foreman's nodes and GPU queue.
        These are asked every few seconds while the board is up.
      - dispatch works its answer out on request. The live shift takes it
        one to five seconds and the list of what waits on a human six to
        forty, so these are asked rarely and their last answer is kept.
        Until the first answer the panel says it is asking, not that
        nothing waits.
    The rest is read on this machine. On a machine outside the fleet
    "reachable" stays None and only what is local is filled in.
    """

    NODE_FILE = "~/.config/warden-agent/node.json"  # {"id": ..., "warden": "https://host:port"}
    QUICK_SECONDS = 6
    SHIFT_SECONDS = 60
    NEEDS_SECONDS = 300

    def __init__(self):
        self.units = []  # the fleet's open workspaces
        self.found = {"reachable": None}  # what the quick sources said last
        self.quick_running = False
        self.quick_at = 0.0
        self.slow_running = False
        self.shift_at = self.needs_at = 0.0
        self.kept = {"shift": None, "needs": None, "quota": None}  # dispatch's last answers
        self.got = {}  # and when each was got
        self.base = self.host = None
        self.node_id = os.uname().nodename
        try:
            with open(os.path.expanduser(self.NODE_FILE), encoding="utf-8") as file:
                node = json.load(file)
            url = urllib.parse.urlsplit(node.get("warden", ""))
            if url.scheme and url.hostname:
                # the web API is on the default port of the same host
                self.base = f"{url.scheme}://{url.hostname}/warden/api"
                self.host = url.hostname.partition(".")[0]
                self.node_id = node.get("id") or self.node_id
                self.found = {"reachable": False, "host": self.host, "error": "asking"}
        except (OSError, ValueError):
            pass

    def state(self):
        """What the fleet panel draws: this node's name, the open workspaces, and the fleet's services."""
        fleet = dict(self.found)
        now = time.monotonic()
        for name, limit in (("shift", 3 * self.SHIFT_SECONDS), ("needs", 3 * self.NEEDS_SECONDS)):
            answer = self.kept[name]
            if answer is not None:
                age = now - self.got[name]
                # dispatch's last answer, marked with its age once it is old
                answer = dict(answer, age=age if age > limit else None)
            fleet[name] = answer
        fleet["quota"] = self.kept["quota"] or []
        fleet["web"] = self.base.removesuffix("/api") if self.base else None  # the warden's page
        return {"node": self.node_id, "workspaces": self.units if fleet.get("reachable") else [], "fleet": fleet}

    def poll(self):
        """Gathers again whatever is due. Returns at once."""
        now = time.monotonic()
        if not self.quick_running and now - self.quick_at >= self.QUICK_SECONDS:
            self.quick_running, self.quick_at = True, now
            threading.Thread(target=self.gather_quick, daemon=True).start()
        if self.base and not self.slow_running and (
                now - self.shift_at >= self.SHIFT_SECONDS or now - self.needs_at >= self.NEEDS_SECONDS):
            self.slow_running = True
            threading.Thread(target=self.gather_slow, daemon=True).start()

    def gather_quick(self):
        try:
            found = {"reachable": None, "host": self.host}
            if self.base:
                try:
                    self.units = self.open_units(self.fetch("/workspaces"))
                    health = self.fetch("/fleet/healthz")
                    schedule = self.fetch("/fleet/sched")
                    found.update(
                        reachable=True, ok=bool(health.get("ok")), vram_free=health.get("vram_free_total"),
                        version=(health.get("update_channel") or {}).get("version"),
                        nodes=self.nodes(health, schedule), **self.queue(schedule))
                except (OSError, ValueError) as error:
                    # off the tailnet, or the fleet's host is down
                    reason = getattr(error, "reason", None) or error
                    found.update(reachable=False, error=str(reason)[:44])
            for name, source in (("agent", self.agent), ("ci", self.ci_jobs), ("llm", self.llm)):
                try:
                    found[name] = source()
                except (OSError, subprocess.SubprocessError, ValueError):
                    found[name] = None
            self.found = found
        finally:
            self.quick_running = False

    def gather_slow(self):
        try:
            now = time.monotonic()
            if now - self.shift_at >= self.SHIFT_SECONDS:
                self.shift_at = now
                try:
                    live = self.fetch("/shift/live", timeout=20)
                    self.keep("shift", self.shift(live))
                    self.keep("quota", self.quota(live))
                except (OSError, ValueError):
                    pass  # the last answer stays, and shows its age
            if now - self.needs_at >= self.NEEDS_SECONDS:
                self.needs_at = now
                try:
                    # it has been seen to take 40 s
                    self.keep("needs", self.needs(self.fetch("/shift/needs", timeout=90)))
                except (OSError, ValueError):
                    pass
        finally:
            self.slow_running = False

    def keep(self, name, answer):
        self.kept[name] = answer
        self.got[name] = time.monotonic()

    def fetch(self, path, timeout=5):
        with urllib.request.urlopen(self.base + path, timeout=timeout) as reply:
            return json.load(reply)

    @staticmethod
    def open_units(workspaces):
        """The open workspaces, in the order of their tickets, each with what its mason is doing."""
        now = time.time()
        units = []
        for workspace in workspaces:
            if workspace.get("state") != "active":
                continue
            activity = workspace.get("activity") or {}
            pulse = workspace.get("pulse") or {}
            # what it is for: a ticket, else a pull request, else its kind ("session")
            ticket = workspace.get("ticket_number")
            pull = str(workspace.get("pr") or "").rpartition("/")[2]
            ident = str(ticket) if ticket else f"P{pull}" if pull.isdigit() else (
                workspace.get("kind") or workspace.get("repo") or "?")[:3].upper()
            units.append({
                "key": workspace.get("slug") or ident,
                "mason": workspace.get("mason") or "?",
                "ticket": ticket,
                "ident": ident,
                "pull": int(pull) if pull.isdigit() else None,
                "repo": workspace.get("repo") or "",
                "state": activity.get("state") or "idle",  # working, idle, no_turn, waiting_slot, blocked, error
                "for": max(0, now - (activity.get("since") or now)),
                "step": pulse.get("step"),
                "tool": pulse.get("tool") or workspace.get("turn") or "",
                "arg": " ".join(str(pulse.get("arg") or "").split()),
            })
        return sorted(units, key=lambda unit: (unit["ticket"] is None, unit["ticket"] or 0, unit["key"]))

    @staticmethod
    def shift(live):
        if not live.get("loaded"):
            return {"loaded": False}
        return {
            "loaded": True, "name": live.get("name") or "shift", "paused": bool(live.get("paused")),
            "masons": len(live.get("masons") or []), "queued": len((live.get("plan") or {}).get("queue") or []),
            "closed": live.get("closed", 0),
        }

    @staticmethod
    def needs(reply):
        """What waits on a human: how many things, of which kinds (the commonest first), and each of them.

        An item keeps what the panel shows of it: its kind (andon, stall,
        triage, problem), what it is about, what is wrong, since when
        (seconds since the epoch) and where to open it. The fleet's own order
        of urgency is kept: its `severity` runs from 0, the most pressing.
        """
        listed = sorted(reply.get("items") or [], key=lambda item: (item.get("severity", 99), item.get("since") or 0))
        kinds = Counter(str(item.get("kind", "other")).replace("_", " ") for item in listed)
        items = [{"kind": str(item.get("kind", "other")), "ref": str(item.get("ref") or ""),
                  "title": " ".join(str(item.get("title") or "").split()), "since": item.get("since"),
                  "href": str((item.get("action") or {}).get("href") or "")} for item in listed]
        return {"total": sum(kinds.values()), "kinds": kinds.most_common(4), "items": items}

    @staticmethod
    def why(state):
        """The short reason at the end of a runtime's "NOT READY: ...: connection refused [...]" line."""
        return re.sub(r"\s*\[.*$", "", str(state)).rsplit(": ", 1)[-1][:40]

    @classmethod
    def nodes(cls, health, schedule):
        """The fleet's nodes: each one's runtimes with whether they are ready, and who holds its GPU."""
        nodes = {}
        # "ready" maps "<node>/<runtime>" to "ok 12ms" or to what is wrong
        for name, state in sorted((health.get("ready") or {}).items()):
            node, _, runtime = name.partition("/")
            ready = str(state).startswith("ok")
            nodes.setdefault(node, {"name": node, "runtimes": [], "holder": None, "waiting": 0})
            nodes[node]["runtimes"].append((runtime, ready, str(state)[3:] if ready else cls.why(state)))
        for entry in schedule if isinstance(schedule, list) else []:
            node = nodes.setdefault(entry.get("node"), {
                "name": entry.get("node"), "runtimes": [], "holder": None, "waiting": 0})
            node["holder"] = entry.get("hold_by") or entry.get("current")
            node["waiting"] = sum(queue.get("waiting") or 1 for queue in entry.get("queued") or [])
        return sorted(nodes.values(), key=lambda node: str(node["name"]))

    @staticmethod
    def queue(schedule):
        """How many GPU leases are out across the fleet, and how many requests wait for one."""
        entries = schedule if isinstance(schedule, list) else []
        return {
            "leases": sum(entry.get("active_leases") or 0 for entry in entries),
            "waiting": sum(queue.get("waiting") or 1 for entry in entries for queue in entry.get("queued") or []),
        }

    @staticmethod
    def quota(live):
        """The providers' quotas as (provider, percent used, ceiling as a share), the fullest first."""
        return sorted(
            ((provider, quota.get("percent") or 0, quota.get("ceiling") or 1.0)
             for provider, quota in (live.get("quota") or {}).items()),
            key=lambda entry: -entry[1])

    @staticmethod
    def run(*argv, timeout=4):
        return subprocess.run(argv, capture_output=True, text=True, timeout=timeout).stdout

    def agent(self):
        """Whether this machine's fleet agent is running, and for how long. None where there is none."""
        state = self.run("systemctl", "--user", "show", "warden-agent.service",
                         "--property=ActiveState,ActiveEnterTimestampMonotonic,LoadState")
        fields = dict(line.split("=", 1) for line in state.splitlines() if "=" in line)
        if fields.get("LoadState") != "loaded":
            return None
        active = fields.get("ActiveState") == "active"
        since = time.monotonic() - int(fields.get("ActiveEnterTimestampMonotonic") or 0) / 1e6
        return {"active": active, "state": fields.get("ActiveState", "unknown"), "up": since if active else 0}

    def ci_jobs(self):
        """The CI jobs running on this machine, one container each, as "workflow/job 3m"."""
        reply = self.run("podman", "ps", "--format", "{{.Names}}\t{{.RunningFor}}")
        jobs = []
        for line in reply.splitlines():
            found = re.match(r"GITEA-ACTIONS-TASK-(\d+)-WORKFLOW-(.+?)-JOB-(.+?)-[0-9a-f]{16,}\t(.*)", line)
            if found:
                _task, workflow, job, running = found.groups()
                running = re.sub(r" ago$", "", running).replace("About ", "").replace("Less than ", "<")
                jobs.append(f"{workflow}/{job} {running}")
        return jobs

    LLM_WINDOW_MINUTES = 15

    def llm(self):
        """The local language model: how fast it answers and how busy it is. None if it has not answered lately.

        Read from the journal of the companion-lab container, where the
        strata engine reports every answer it finishes:
            [strata] done: 105 tokens in 10 s (85.2 tok/s) ...
        """
        reply = self.run(
            "journalctl", "-b", "-t", "companion-lab", "--no-pager", "-o", "short-unix",
            "--since", f"-{self.LLM_WINDOW_MINUTES} min", "-g", r"\[strata\] done: ")
        answers = re.findall(r"^(\d+\.\d+) .*\[strata\] done: (\d+) tokens in \d+ s \(([\d.]+) tok/s\)",
                             reply, re.MULTILINE)
        if not answers:
            return None
        recent = [float(speed) for _, _, speed in answers[-10:]]
        return {"speed": sum(recent) / len(recent), "answers": len(answers),
                "last": time.time() - float(answers[-1][0]), "window": self.LLM_WINDOW_MINUTES}


def span(seconds):
    """A duration in the largest fitting unit: 45s, 12m, 3h, 2d."""
    for size, unit in ((86400, "d"), (3600, "h"), (60, "m")):
        if seconds >= size:
            return f"{int(seconds // size)}{unit}"
    return f"{int(seconds)}s"


def rate(bytes_per_second):
    """A transfer rate: 0 K, 340 K, 12.4 M (bytes a second)."""
    if bytes_per_second >= 1024 ** 2:
        return f"{bytes_per_second / 1024 ** 2:.1f} M"
    return f"{bytes_per_second / 1024:.0f} K"


# ---- the panels ------------------------------------------------------------
#
# Built on demand: only the board's process draws, and it has GTK loaded by
# the time it calls panels().

SESSION_FRESH_SECONDS = 600  # a session idle for less than this is waiting on you


def panels(palette, fleet=None, on_open=None):
    """Builds the board's two telemetry panels: this machine, and who is at work on it and in the fleet.

    Returns (host panel, fleet panel, shown, hidden): call shown() when the
    board opens and hidden() when it closes. In between the panels refresh
    themselves; hidden, only the host's trends are kept going.

    Whatever in a panel leads somewhere (a thing that waits on you, a
    session, a workspace) answers the pointer: it is outlined under it, a
    small unit says what it is, and a click shows bright for a moment and
    then calls on_open(target), the target being ("url", an address) or
    ("session", the process of a Claude session on this machine).

    Each panel is one drawing (telemetry_draw.py). A readout shows what it
    reads, at once: nothing runs up to its level or counts to its value,
    which would look like the thing measured moving.

    On opening, shown(delay, tempo) lets a panel arrive as the show's
    screens do: `delay` ms from now its instruments assemble one after
    another, each as its line work before it is itself (telemetry_draw's
    schedule()), always at their true values. A later refresh simply replaces
    the drawing. The dial's knob is a part of its own and chases the busiest
    core: it swings to it and settles, instead of being redrawn there.

    A panel is drawn when what it shows changes, into a picture that is
    handed to the GPU once. Putting it on the screen, whole or part by part
    while it arrives, is then done there: no frame draws anything again.
    """
    import cairo
    import gi

    gi.require_version("Gdk", "4.0")
    gi.require_version("Graphene", "1.0")
    gi.require_version("Gsk", "4.0")
    gi.require_version("Gtk", "4.0")
    gi.require_version("Pango", "1.0")
    from gi.repository import Gdk, Gio, GLib, Graphene, Gsk, Gtk, Pango

    import delos
    import telemetry_draw as draw

    host = Host()
    state = {"host": {}, "fleet": {"node": host.name, "sessions": [], "workspaces": [], "fleet": {"reachable": None}}}
    visible = False
    blink_on = True
    last_sample = 0.0
    arriving = {"since": None, "tempo": 1.0}  # this opening's arrival; "since" is on the monotonic clock

    letters = cairo.FontOptions()  # as GTK sets text: grey edges, shapes not bent to the pixel grid
    letters.set_antialias(cairo.ANTIALIAS_GRAY)
    letters.set_hint_style(cairo.HINT_STYLE_SLIGHT)
    letters.set_hint_metrics(cairo.HINT_METRICS_OFF)

    class Sheet(Gtk.Widget):
        """A panel's drawing: pictures kept on the GPU, put together there by `compose`."""

        def __init__(self):
            super().__init__(hexpand=True, vexpand=True)
            self.least = 0
            self.compose = None

        def do_measure(self, orientation, _for_size):
            if orientation == Gtk.Orientation.VERTICAL:
                return self.least, self.least, -1, -1
            return 0, 0, -1, -1

        def do_snapshot(self, snapshot):
            self.compose(snapshot, self.get_width(), self.get_height())

    def texture(picture):
        picture.flush()
        return Gdk.MemoryTexture.new(
            picture.get_width(), picture.get_height(), Gdk.MemoryFormat.B8G8R8A8_PREMULTIPLIED,
            GLib.Bytes.new(bytes(picture.get_data())), picture.get_stride())

    def mask_stop(offset, alpha):
        stop, colour = Gsk.ColorStop(), Gdk.RGBA()
        colour.red = colour.green = colour.blue = 1.0
        colour.alpha = alpha
        stop.offset, stop.color = offset, colour
        return stop

    def tint(colour, alpha=1.0):
        rgba = Gdk.RGBA()
        rgba.red, rgba.green, rgba.blue = delos.rgb(palette[colour])
        rgba.alpha = alpha
        return rgba

    # A panel is drawn in units of its own. `view["zoom"]` is how many of the screen's (logical) pixels a
    # unit is: 1 as drawn, more on a monitor whose pixels are small (shown() is told; see the launcher).
    # Its pictures are made at that size, so nothing is stretched, and the pointer is read back in units.
    view = {"zoom": 1.0}
    small_print = Pango.FontDescription.from_string("Share Tech Mono")
    CHOSEN_MS = 110  # how long a thing that was clicked shows bright before it is acted on

    def since():
        """Milliseconds into this opening's arrival (negative before it starts), or None outside one."""
        return None if arriving["since"] is None else (time.monotonic() - arriving["since"]) * 1000

    KNOB_HALF = draw.KNOB_REACH + 4  # half the side of the knob's own picture

    def panel(name, paint, least, with_knob=False):
        """A panel, the function that draws it again, and the one that starts its arrival.

        `least` gives the height it needs. `with_knob`: its dial's knob is
        left out of the drawing and kept as a part that turns.
        """
        sheet = Sheet()
        # the panel as last drawn: "size", "full" and "lines" (its line work
        # alone, while it arrives) as textures, "steps" and "done" (its
        # arrival), "knob" (centre x, centre y, the angle to point at)
        kept = {}
        # the knob: where it points now, how fast it is turning, its own picture, when it joins an arrival
        needle = {"at": None, "speed": 0.0, "picture": None, "due": 0.0}
        ticking = 0
        last_frame = None
        # the pointer: where it is over this panel, what it was pressed on, what was just chosen
        pointer = {"at": None, "down": None, "chosen": None}

        def draw_into(wide, high, scale, context):
            picture = cairo.ImageSurface(cairo.FORMAT_ARGB32, round(wide * scale), round(high * scale))
            picture.set_device_scale(scale, scale)
            cr = context(picture)
            cr.set_font_options(letters)
            ink = draw.Ink(cr, palette, knob=not with_knob)
            paint(ink, wide, high)
            return texture(picture), ink

        def render(wide, high, scale):
            full, ink = draw_into(wide, high, scale, cairo.Context)
            steps, done = draw.schedule(ink.marks, arriving["tempo"])
            kept.update(size=(wide, high, scale), full=full, lines=None, steps=steps, done=done, knob=ink.knob,
                        marks=ink.marks)
            if with_knob and ink.knob:
                if needle["picture"] is None or needle.get("scale") != scale:
                    needle["scale"] = scale
                    side = math.ceil(2 * KNOB_HALF * scale)
                    picture = cairo.ImageSurface(cairo.FORMAT_ARGB32, side, side)
                    picture.set_device_scale(scale, scale)
                    cr = cairo.Context(picture)
                    cr.translate(KNOB_HALF, KNOB_HALF)
                    draw.knob(draw.Ink(cr, palette))
                    needle["picture"] = texture(picture)
                if needle["at"] is None:
                    needle["at"] = ink.knob[2]
                # the knob comes with the end of the dial's sweep
                needle["due"] = max((step["full"][1] for step in steps if step["way"] == "round"), default=0.0)
                chase()

        def pie(snapshot, source, bounds, cx, cy, begin, end, x, y, wide, high):
            """The picture, let through a sector of the dial: `begin` to `end` of a turn, clockwise from the top."""
            box = Graphene.Rect().init(x, y, wide, high)
            snapshot.push_mask(Gsk.MaskMode.ALPHA)
            snapshot.append_conic_gradient(box, Graphene.Point().init(cx, cy), 0, [
                mask_stop(0, 0), mask_stop(begin, 0), mask_stop(begin, 1), mask_stop(end, 1), mask_stop(end, 0),
                mask_stop(1, 0)])
            snapshot.pop()
            snapshot.push_clip(box)
            snapshot.append_texture(source, bounds)
            snapshot.pop()
            snapshot.pop()

        def compose(snapshot, wide, high):
            zoom = view["zoom"]
            # the drawing is that many units wide and high, and its picture has a pixel for each of the screen's
            size = (wide / zoom, high / zoom, sheet.get_scale_factor() * zoom)
            if kept.get("size") != size:
                render(*size)
            bounds = Graphene.Rect().init(0, 0, wide, high)
            now = since()
            if now is None or now >= kept["done"]:
                snapshot.append_texture(kept["full"], bounds)
            else:
                for which, (form, *numbers) in draw.showing(kept["steps"], now):
                    source = kept["full"] if which == "full" else kept["lines"]
                    if source is None:
                        continue
                    if form == "pie":
                        cx, cy, begin, end, *box = numbers
                        pie(snapshot, source, bounds, cx * zoom, cy * zoom, begin, end, *(n * zoom for n in box))
                    elif numbers[2] > 0 and numbers[3] > 0:
                        snapshot.push_clip(Graphene.Rect().init(*(n * zoom for n in numbers)))
                        snapshot.append_texture(source, bounds)
                        snapshot.pop()
            if with_knob and kept.get("knob") and (now is None or now >= needle["due"]):
                cx, cy, _goal = kept["knob"]
                half = KNOB_HALF * zoom
                snapshot.save()
                snapshot.translate(Graphene.Point().init(cx * zoom, cy * zoom))
                snapshot.rotate(math.degrees(needle["at"]))
                snapshot.append_texture(needle["picture"], Graphene.Rect().init(-half, -half, 2 * half, 2 * half))
                snapshot.restore()
            under = target_at(*pointer["at"]) if pointer["at"] else None
            if under:
                answer(snapshot, under, wide)

        def target_at(x, y):
            """The thing at this place that a click would open, or None."""
            for mark in kept.get("marks", ()):
                if (mark["kind"] == "open" and mark["x"] <= x < mark["x"] + mark["w"]
                        and mark["y"] <= y < mark["y"] + mark["h"]):
                    return mark
            return None

        def key(mark):
            return mark and (round(mark["x"]), round(mark["y"]), mark["target"])

        def answer(snapshot, mark, wide):
            """Shows that the thing under the pointer leads somewhere: outlined, brighter while pressed or chosen."""
            zoom = view["zoom"]
            x, y = round(mark["x"] * zoom), round(mark["y"] * zoom)  # on the screen, on whole pixels
            w, h = round((mark["x"] + mark["w"]) * zoom) - x, round((mark["y"] + mark["h"]) * zoom) - y
            strong = key(mark) in (pointer["down"], pointer["chosen"])
            snapshot.append_color(tint("dl_aqua_hi", 0.34 if strong else 0.10), Graphene.Rect().init(x, y, w, h))
            edge = tint("dl_aqua_hi", 1.0 if strong else 0.75)
            for box in ((x, y, w, 1), (x, y + h - 1, w, 1), (x, y, 2, h), (x + w - 1, y, 1, h)):
                snapshot.append_color(edge, Graphene.Rect().init(*box))
            if mark.get("label"):  # a small unit says what it is, just above itself
                layout = sheet.create_pango_layout(mark["label"])
                small_print.set_absolute_size(10 * zoom * Pango.SCALE)
                layout.set_font_description(small_print)
                text_wide, text_high = layout.get_pixel_size()
                left = min(max(0, x + w / 2 - text_wide / 2 - 6), wide - text_wide - 12)
                top = y - text_high - 11
                snapshot.append_color(
                    tint("dl_void", 0.96), Graphene.Rect().init(left, top, text_wide + 12, text_high + 6))
                for box in ((left, top, text_wide + 12, 1), (left, top + text_high + 5, text_wide + 12, 1)):
                    snapshot.append_color(tint("dl_aqua", 0.8), Graphene.Rect().init(*box))
                snapshot.save()
                snapshot.translate(Graphene.Point().init(left + 6, top + 3))
                snapshot.append_layout(layout, tint("dl_text"))
                snapshot.restore()

        def turn(seconds):
            """Moves the knob towards the core it should point at, as a damped spring would.

            Returns whether it is still moving.
            """
            if not (with_knob and kept.get("knob")) or needle["at"] is None:
                return False
            away = (kept["knob"][2] - needle["at"] + math.pi) % (2 * math.pi) - math.pi  # the short way round
            if abs(away) < 0.003 and abs(needle["speed"]) < 0.02:
                needle["at"], needle["speed"] = kept["knob"][2], 0.0
                return False
            # a little less damping than would stop it dead: it runs just past and comes back
            needle["speed"] += (240.0 * away - 24.0 * needle["speed"]) * seconds
            needle["at"] += needle["speed"] * seconds
            return True

        def tick(_sheet, clock):
            nonlocal ticking, last_frame
            frame = clock.get_frame_time() / 1e6
            seconds = min(0.05, frame - last_frame) if last_frame is not None else 0.0
            last_frame = frame
            now = since()
            arriving_now = now is not None and now < kept.get("done", 0.0)
            moving = (now is None or now >= needle["due"]) and turn(seconds)
            sheet.queue_draw()
            if arriving_now or moving or (now is not None and now < needle["due"]):
                return GLib.SOURCE_CONTINUE
            ticking, last_frame = 0, None
            return GLib.SOURCE_REMOVE

        def chase():
            """Keeps frames coming for as long as something of this panel moves."""
            nonlocal ticking
            if not ticking and sheet.get_mapped():
                ticking = sheet.add_tick_callback(tick)

        def redraw():
            if sheet.least != math.ceil(least() * view["zoom"]):
                sheet.least = math.ceil(least() * view["zoom"])
                sheet.queue_resize()
            if "size" in kept:  # at the size it had; a new size is drawn when it is known
                render(*kept["size"])
            sheet.queue_draw()

        def draw_lines():
            """Draws the panel's line work, for its arrival. Off the path that puts the board on screen."""
            if "size" in kept and since() is not None:
                kept["lines"] = draw_into(*kept["size"], draw.Lines)[0]
            return GLib.SOURCE_REMOVE

        def begin():
            """Starts this opening's arrival: the knob waits at the top of the dial for its turn."""
            if with_knob:
                needle["at"], needle["speed"] = -math.pi / 2, 0.0
            GLib.timeout_add(30 if with_knob else 66, draw_lines)
            chase()

        def moved(_controller, x, y):
            x, y = x / view["zoom"], y / view["zoom"]
            before = key(target_at(*pointer["at"])) if pointer["at"] else None
            pointer["at"] = (x, y)
            now = target_at(x, y)
            if key(now) != before:
                sheet.set_cursor(Gdk.Cursor.new_from_name("pointer") if now else None)
                sheet.queue_draw()

        def left(_controller):
            pointer["at"] = pointer["down"] = None
            sheet.set_cursor(None)
            sheet.queue_draw()

        def pressed(gesture, _presses, x, y):
            mark = target_at(x / view["zoom"], y / view["zoom"])
            if mark:
                gesture.set_state(Gtk.EventSequenceState.CLAIMED)
                pointer["down"] = key(mark)
                sheet.queue_draw()

        def released(_gesture, _presses, x, y):
            mark = target_at(x / view["zoom"], y / view["zoom"])
            down, pointer["down"] = pointer["down"], None
            if mark and key(mark) == down:
                # it shows bright for a moment, so the click is seen to have landed, and then it is acted on
                pointer["chosen"] = down
                target = mark["target"]

                def act():
                    pointer["chosen"] = None
                    if on_open:
                        on_open(target)
                    return GLib.SOURCE_REMOVE

                GLib.timeout_add(CHOSEN_MS, act)
            sheet.queue_draw()

        motion = Gtk.EventControllerMotion()
        motion.connect("motion", moved)
        motion.connect("leave", left)
        sheet.add_controller(motion)
        click = Gtk.GestureClick()
        click.connect("pressed", pressed)
        click.connect("released", released)
        sheet.add_controller(click)
        sheet.compose = compose
        sheet.least = math.ceil(least() * view["zoom"])
        sheet.connect("map", lambda _sheet: chase())
        box = Gtk.Box(css_classes=[name])
        box.append(sheet)
        return box, redraw, begin

    host_panel, redraw_host, host_begin = panel(
        "telemetry", lambda ink, wide, high: draw.draw_host(ink, wide, high, state["host"]),
        lambda: draw.host_height(state["host"]), with_knob=True)
    fleet_panel, redraw_fleet, fleet_begin = panel(
        "telemetry-far", lambda ink, wide, high: draw.draw_fleet(ink, wide, high, state["fleet"], blink_on),
        lambda: draw.fleet_height(state["fleet"]))

    def sessions():
        """The Claude sessions here; one that went idle a moment ago is waiting on you."""
        found = claude_sessions()
        for session in found:
            if session["status"] == "idle" and session["for"] < SESSION_FRESH_SECONDS:
                session["status"] = "waiting"
        return found

    def refresh():
        state["host"] = host.sample()
        if not visible:
            return
        found = fleet.state() if fleet else {"node": host.name, "workspaces": [], "fleet": {"reachable": None}}
        found["sessions"] = sessions()
        found["now"] = time.time()
        state["fleet"] = found
        redraw_host()
        redraw_fleet()

    gpu_running = False

    def read_gpu():
        """Asks nvidia-smi, without waiting for it."""
        nonlocal gpu_running
        if gpu_running:
            return
        try:
            process = Gio.Subprocess.new(
                ["sh", "-c", Host.GPU_QUERY],
                Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE)
        except GLib.Error:
            return
        gpu_running = True

        def done(process, result):
            nonlocal gpu_running
            gpu_running = False
            try:
                _, reply, _ = process.communicate_utf8_finish(result)
            except GLib.Error:
                reply = ""
            host.read_gpu(reply or "")

        process.communicate_utf8_async(None, None, done)

    def blink():
        """The live mark of whoever is at work: on, off, about once a second, only while the board is up.

        A timer, not a CSS animation: GTK redraws the whole window on every
        frame for as long as any animation runs.
        """
        nonlocal blink_on
        if not visible:
            blink_on = True
            return GLib.SOURCE_REMOVE
        blink_on = not blink_on
        units = state["fleet"].get("sessions", []) + state["fleet"].get("workspaces", [])
        if any(unit.get("status") == "busy" or unit.get("state") == "working" for unit in units):
            redraw_fleet()
        return GLib.SOURCE_CONTINUE

    def tick():
        """Every second: redraw every other one while the board is up; hidden, only keep the trends going."""
        nonlocal last_sample
        now = time.monotonic()
        if now - last_sample >= (2 if visible else TREND_SECONDS):
            last_sample = now
            read_gpu()
            if fleet and visible:
                fleet.poll()
            refresh()
        return GLib.SOURCE_CONTINUE

    def shown(delay=0.0, tempo=0.0, zoom=1.0):
        """The board is up. zoom: how many of the screen's pixels a unit of the panels' drawing is to be."""
        nonlocal visible, last_sample
        visible = True
        view["zoom"] = zoom
        last_sample = time.monotonic()
        read_gpu()
        if fleet:
            fleet.poll()
        arriving.update(since=time.monotonic() + delay / 1000 if tempo else None, tempo=tempo or 1.0)
        refresh()
        if tempo:
            host_begin()
            fleet_begin()
        # Nothing is drawn again while the panels arrive: a new drawing in the middle would cost
        # frames and lose the line work. The live mark starts blinking, and the fleet's answer
        # is taken up, once they stand.
        standing = int(delay + 700 * tempo) if tempo else 0
        GLib.timeout_add(max(550, standing), lambda: GLib.timeout_add(550, blink) and False)
        GLib.timeout_add(max(700, standing + 60), lambda: refresh() and False)

    def hidden():
        nonlocal visible
        visible = False
        arriving["since"] = None

    read_gpu()
    host.sample()
    if fleet:
        fleet.poll()  # so that the first opening has something to show
    GLib.timeout_add_seconds(1, tick)
    return host_panel, fleet_panel, shown, hidden


def panel_css(palette, names=("telemetry", "telemetry-far"), zoom=1.0):
    """The stylesheet of the panels' frames; the caller registers it. What they hold is drawn, not styled.

    zoom: the size the panels are shown at (see panels()): their margins grow with it.

    No frosted glass here: a backdrop blur on a panel is made again every
    time the panel's drawing changes. The caller puts the glass behind it.
    """
    import delos

    both = ", ".join(f".{name}" for name in names)
    return f"""
        {both} {{
            padding: {round(20 * zoom)}px {round(22 * zoom)}px {round(22 * zoom)}px {round(22 * zoom)}px;
            {delos.frame_css(palette, 0.92)}
        }}
    """
