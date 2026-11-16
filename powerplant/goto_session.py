#!/usr/bin/env python3
"""goto_session - brings a Claude Code session on this machine to the front.

Usage:
  goto_session PID          # go to the session whose process is PID
  goto_session --look PID   # only say where it is; nothing is changed

A session is a process on a terminal. More often than not that terminal is a
tmux pane, and then going to it takes three steps:

  1. the pane, found by the session's terminal device;
  2. a tmux client to show it on: one that already shows the pane's tmux
     session if there is one, else the one that was used last. That client is
     switched to the pane. If no terminal shows tmux at all, one is started
     on the pane;
  3. the window that client's terminal is in, which is given the focus.

A session that runs in a terminal directly is at step 3 from the start.

A terminal that keeps all its windows in one process (ghostty does) cannot be
told apart by process. Then the terminal is asked: its window is given a title
of ours for a moment, and the window that takes that title is the one.

The board (powerplant/launcher) uses go() and gives the focus itself, once it
has let go of the keyboard.
"""
import json
import os
import subprocess
import sys
import time

TMUX = ["tmux"]  # a test names a tmux server of its own here
ASK_TRIES, ASK_GAP = 20, 0.01  # how long a terminal is given to retitle its window: 20 looks, 10 ms apart


def run(*argv):
    """A short command's output, or "" if it could not be run."""
    try:
        return subprocess.run(argv, capture_output=True, text=True, timeout=2, check=True).stdout
    except (OSError, subprocess.SubprocessError):
        return ""


def tmux(*arguments):
    return run(*TMUX, *arguments)


def device_of(pid):
    """The terminal device a process reads from, or None if it has none."""
    try:
        device = os.readlink(f"/proc/{pid}/fd/0")
    except OSError:
        return None
    return device if device.startswith("/dev/") and device != "/dev/null" else None


def pane_of(device):
    """The tmux pane on this terminal device, as (its ID, its place as session:window.pane, its session), or None."""
    listed = tmux("list-panes", "-a", "-F",
                  "#{pane_tty}\t#{pane_id}\t#{session_name}:#{window_index}.#{pane_index}\t#{session_name}")
    for line in listed.splitlines():
        parts = line.split("\t")
        if len(parts) == 4 and parts[0] == device:
            return tuple(parts[1:])
    return None


def client_for(session):
    """The tmux client to show a pane of this session on, as (its terminal device, its process).

    One that already shows that session is taken before one that would have
    to leave another; among equals, the one that was used last. None if no
    terminal shows tmux.
    """
    clients = []
    listed = tmux("list-clients", "-F", "#{client_activity}\t#{client_pid}\t#{client_tty}\t#{client_session}")
    for line in listed.splitlines():
        parts = line.split("\t")
        if len(parts) == 4 and parts[0].isdigit() and parts[1].isdigit() and parts[2]:
            clients.append((parts[3] == session, int(parts[0]), parts[2], int(parts[1])))
    if not clients:
        return None
    _same, _used, device, pid = max(clients)
    return device, pid


def windows():
    """The compositor's windows, as it lists them."""
    try:
        listed = json.loads(run("hyprctl", "clients", "-j") or "[]")
    except ValueError:
        return []
    return [window for window in listed if isinstance(window, dict) and "address" in window]


def parent_of(pid):
    try:
        with open(f"/proc/{pid}/stat", encoding="utf-8") as stat:
            return int(stat.read().rpartition(")")[2].split()[1])
    except (OSError, ValueError, IndexError):
        return None


def command_of(pid):
    """A process's command line, as its shell would have named the terminal for it."""
    try:
        with open(f"/proc/{pid}/cmdline", encoding="utf-8", errors="replace") as line:
            return " ".join(part for part in line.read().split("\0") if part)
    except OSError:
        return ""


def windows_of(pid):
    """The windows of this process, or of its nearest ancestor that has any."""
    listed = windows()
    for _ in range(12):
        if not pid or pid <= 1:
            return []
        own = [window for window in listed if window.get("pid") == pid]
        if own:
            return own
        pid = parent_of(pid)
    return []


def ask(device, candidates, otherwise):
    """Which of one program's windows shows this terminal device: its address, or None if none answers.

    The terminal is made to title its window with a word of ours, by writing
    to the device what any program in it could write, and the window that
    takes the title is the one. Its own title is put back at once; where no
    window answered (a tab that is not showing), `otherwise` is.
    """
    mark = f"goto-session-{os.getpid()}-{time.monotonic_ns()}"
    titles = {window["address"]: window.get("title") or "" for window in candidates}
    try:
        terminal = os.open(device, os.O_WRONLY | os.O_NOCTTY | os.O_NONBLOCK)
    except OSError:
        return None
    found = None
    try:
        os.write(terminal, f"\033]2;{mark}\a".encode())
        for _ in range(ASK_TRIES):
            time.sleep(ASK_GAP)
            found = next((window["address"] for window in windows()
                          if window.get("title") == mark and window["address"] in titles), None)
            if found:
                break
        title = titles[found] if found else otherwise
        os.write(terminal, ("\033]2;" + "".join(c for c in title if c.isprintable()) + "\a").encode())
    except OSError:
        pass
    finally:
        os.close(terminal)
    return found


def window_of(pid, device, look=False):
    """The window that shows this process on this terminal device, as (its address or None, how it was told).

    look: do not ask a terminal with several windows, only say that it would be asked.
    """
    own = windows_of(pid)
    if not own:
        return None, "no window"
    if len(own) == 1:
        return own[0]["address"], "its only window"
    if look:
        return None, f"one of {len(own)} windows of {own[0].get('class')}: the terminal would be asked"
    asked = ask(device, own, command_of(pid))
    if asked:
        return asked, f"of {len(own)} windows, the one that answered"
    own.sort(key=lambda window: window.get("focusHistoryID", 1 << 30))
    return own[0]["address"], f"of {len(own)} windows none answered: the one used last"


def go(pid, look=False):
    """Brings the session with this process to the front, as far as that is done here.

    Returns (window, start, said): the address of the window to give the
    focus (or None), a command that starts a terminal on the session (or
    None), and a line that says what was found and done. look: change
    nothing, only say.
    """
    device = device_of(pid)
    if not device:
        return None, None, f"session {pid}: no terminal device"
    pane = pane_of(device)
    if not pane:
        window, how = window_of(pid, device, look)
        return window, None, f"session {pid} on {device}, not in tmux: window {window} ({how})"
    pane_id, place, session = pane
    client = client_for(session)
    if not client:
        # nothing shows tmux: a terminal is started on the pane (a place with ":" and "." selects window and pane)
        return None, ["uwsm-app", "-T", "--", *TMUX, "attach-session", "-t", place], (
            f"session {pid} in tmux pane {place}, no terminal shows tmux: one is started on it")
    client_device, client_pid = client
    if not look:
        # -Z: a window that was zoomed stays zoomed, now on this pane
        tmux("switch-client", "-Z", "-c", client_device, "-t", pane_id)
    window, how = window_of(client_pid, client_device, look)
    return window, None, (f"session {pid} in tmux pane {place} ({pane_id}), "
                          f"{'would be ' if look else ''}shown on the client at {client_device}: window {window} ({how})")


def main(argv):
    look = "--look" in argv[1:]
    rest = [word for word in argv[1:] if word != "--look"]
    if len(rest) != 1 or not rest[0].isdigit():
        print(__doc__.strip(), file=sys.stderr)
        return 2
    window, start, said = go(int(rest[0]), look)
    print(said)
    if look:
        return 0
    if start:
        subprocess.Popen(start, stdin=subprocess.DEVNULL, start_new_session=True)
    elif window:
        run("hyprctl", "dispatch", f'hl.dsp.focus({{ window = "address:{window}" }})')
    return 0 if start or window else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
