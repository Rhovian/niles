"""Real Herdr 0.9.5 layout check using TestEnv's private HOME and fake Claude CLI."""
import fcntl
import json
import os
from pathlib import Path
import pty
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import termios
import threading
import time
import tomllib

niles, *setup = sys.argv[1:]
home = Path.home()
endpoint = home / ".niles/herdr.sock"
settings = home / ".niles/config.yaml"
generated = home / ".niles/herdr.generated.toml"
herdr = shutil.which("herdr")
assert herdr, "Herdr must be on PATH"
env = dict(os.environ, XDG_CONFIG_HOME=str(home), XDG_STATE_HOME=str(home),
           TERM="xterm-256color", SHELL="/bin/sh")


def executable(path, text):
    path.write_text(text)
    path.chmod(0o700)


# Start the real client separately so Niles's bare attach returns to the fixture.
executable(Path("bin/herdr"), f'#!/bin/sh\n[ "$#" = 0 ] && exit 0\nexec {shlex.quote(herdr)} "$@"\n')
Path("bin/catalogue").mkdir()
Path("bin/claude").rename("bin/catalogue/claude")
executable(Path("bin/claude"), r'''#!/bin/sh
[ "$1" != -p ] || exec "${0%/*}/catalogue/claude" "$@"
[ "${NILES_AGENT_DIR##*/}" != c ] || exec python3 activity-agent.py "$@"
if [ -z "$NILES_AGENT_DIR" ]; then
    env | grep '^HERDR_.*_\(ID\|PATH\)=' > lead.env
fi
awk 'BEGIN { for (i = 1; i <= 100; i++) print "history row", i }'
while IFS= read -r line; do
    case "$line" in
        emit\ *)
            args=${line#emit }
            marker=${args%% *}
            stty size > "$marker.size"
            awk -v marker="$marker" -v width="${args#* }" 'BEGIN {
                printf "%s", marker
                for (i = 2 * length(marker) + 5; i < width; i++) printf "x"
                print marker "-tail"
            }' ;;
        *) printf 'received: %s\n' "$line" ;;
    esac
done
''')
Path("activity-agent.py").write_text(r'''
from datetime import datetime, timezone
import json
from pathlib import Path
import subprocess
import sys

now = lambda: datetime.now(timezone.utc).isoformat()
started = now()
with subprocess.Popen(["cat"], stdin=subprocess.PIPE):
    directory = Path.home() / ".claude/projects/fixture"
    directory.mkdir(parents=True)
    session = sys.argv[sys.argv.index("--session-id") + 1]
    records = [
        dict(type="user", timestamp=started, message=dict(content="fixture turn")),
        dict(type="assistant", timestamp=now(), message=dict(
            id="turn", stop_reason="end_turn", usage=dict(input_tokens=1, output_tokens=1,
                cache_read_input_tokens=0, cache_creation_input_tokens=0))),
    ]
    (directory / f"{session}.jsonl").write_text("".join(json.dumps(line) + "\n" for line in records))
    Path("idle-with-helper").touch()
    sys.stdin.readline()
    with subprocess.Popen(["sh", "-c", "printf 'ready\\n'; cat >/dev/null; :"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as command:
        assert command.stdout.readline() == b"ready\n"
        Path("background-command").touch()
        sys.stdin.read()
''')


def run(*args, **overrides):
    result = subprocess.run([niles, *args], env={**env, **overrides}, text=True,
                            capture_output=True, timeout=30)
    assert result.returncode == 0, (args, result.stdout, result.stderr)
    return result.stdout


def api(method, **params):
    with socket.socket(socket.AF_UNIX) as client:
        client.settimeout(5)
        client.connect(str(endpoint))
        request = dict(id="herdr-layout-test", method=method, params=params)
        client.sendall((json.dumps(request) + "\n").encode())
        with client.makefile("rb") as stream:
            reply = json.loads(stream.readline())
    assert "error" not in reply, (method, reply)
    return reply["result"]


def wait_for(probe):
    # pane.send_keys acknowledges queuing, before the explorer handles the key.
    # https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/api/panes.rs#L2035-L2057
    deadline = time.monotonic() + 12
    while not (result := probe()):
        assert time.monotonic() < deadline, f"{probe}: {panes()}"
        time.sleep(0.05)
    return result


def panes():
    return {p["label"]: p for p in api("pane.list")["panes"] if p.get("label")}


def tab_count(pane):
    return len(api("tab.list", workspace_id=pane["workspace_id"])["tabs"])


def pid(pane):
    return api("pane.process_info", pane_id=pane["pane_id"])["process_info"]["shell_pid"]


def attach_client():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 170, 0, 0))

    def claim_tty():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    try:
        client = subprocess.Popen([herdr], env={**env, "HERDR_SOCKET_PATH": str(endpoint),
                                               "HERDR_CONFIG_PATH": str(generated)},
                                  stdin=slave, stdout=slave, stderr=slave,
                                  pass_fds=(slave,), preexec_fn=claim_tty)
    finally:
        os.close(slave)

    def drain():
        with os.fdopen(master, "rb", buffering=0) as stream:
            try:
                while stream.read(65536):
                    pass
            except OSError:
                if client.poll() is None:
                    raise

    threading.Thread(target=drain, daemon=True).start()
    return client


def output(label, marker, length, columns):
    pane = panes()[label]
    file = Path(marker + ".size")
    tail = marker + "-tail"
    line = marker.ljust(length - len(tail), "x") + tail
    api("pane.send_text", pane_id=pane["pane_id"], text=f"emit {marker} {length}")
    api("pane.send_keys", pane_id=pane["pane_id"], keys=["Enter"])
    wait_for(lambda: file.exists() and file.stat().st_size)
    assert file.read_text().split() == ["40", str(columns)], (marker, file.read_text())
    return line


def attach_view(label, key, *, one_tab=True):
    # The explorer handles the real input, including when it inherits the original pane ID.
    api("pane.send_keys", pane_id=panes()[explorer]["pane_id"], keys=[key])
    result = wait_for(lambda: panes()[label] if panes()[label]["focused"] else None)
    assert result["tab_id"] == panes()[explorer]["tab_id"]
    if one_tab:
        assert tab_count(panes()[explorer]) == 1
    return result


explorer, lead = "niles+home:explorer", "installed:niles"
worker_a, worker_b, worker_c = ("installed:niles-" + name for name in "abc")
settings.write_text("backend: herdr\n")
client = None
try:
    run(*setup)
    wait_for(lambda: Path("lead.env").is_file() and Path("lead.env").stat().st_size > 0)
    inherited = dict(line.split("=", 1) for line in Path("lead.env").read_text().splitlines())
    assert inherited["HERDR_SOCKET_PATH"] == str(endpoint)
    assert inherited["HERDR_CONFIG_PATH"] == str(generated)

    def spawn(worker):
        run("spawn", "--skill", "worker", "--agent", "claude:sonnet:high", worker, "task", **inherited)

    for worker in "ab":
        spawn(worker)
    run()
    fresh = panes()
    assert tab_count(fresh[explorer]) == 1 and fresh[explorer]["focused"]
    assert fresh[worker_a]["workspace_id"] == fresh[worker_b]["workspace_id"] == fresh[lead]["workspace_id"] != fresh[explorer]["workspace_id"]
    print("PASS default startup keeps one explorer tab with live background workers")

    settings.write_text("backend: herdr\nherdr: {tab_bar: true}\n")
    run()
    attach_view(lead, "]", one_tab=False)
    before = {label: (panes()[label], pid(panes()[label])) for label in (explorer, lead, worker_a, worker_b)}
    old_workspace = before[explorer][0]["workspace_id"]
    user = api("tab.create", workspace_id=old_workspace, label="user", focus=False)["root_pane"]

    settings.write_text("backend: herdr\n")
    run(HERDR_SOCKET_PATH=str(endpoint))
    assert tab_count(panes()[explorer]) > 1
    assert not tomllib.loads(generated.read_text())["ui"]["hide_tab_bar_when_single_tab"]

    run()
    now = panes()
    assert now[explorer]["focused"] and tab_count(now[explorer]) == 1
    assert now[explorer]["tab_id"] == now[lead]["tab_id"]
    assert now[worker_a]["workspace_id"] == now[worker_b]["workspace_id"] != now[explorer]["workspace_id"]
    assert api("pane.get", pane_id=user["pane_id"])["pane"]["tab_id"] == user["tab_id"]
    ui = tomllib.loads(generated.read_text())["ui"]
    assert ui["hide_tab_bar_when_single_tab"] and ui["tab_bar_right"] == []
    for label, (pane, process) in before.items():
        assert now[label]["pane_id"] != pane["pane_id"]
        assert api("pane.get", pane_id=pane["pane_id"])["pane"]["terminal_id"] == now[label]["terminal_id"]
        assert now[label]["terminal_id"] == pane["terminal_id"] and pid(now[label]) == process
    print("PASS single-tab migration, user tab, original aliases and live processes")

    spawn("c")
    assert panes()[worker_c]["workspace_id"] == now[worker_a]["workspace_id"]
    def state():
        worker = next(row for row in json.loads(run("workers"))["workers"] if row["id"] == "c")
        assert worker["error"] is None, worker["error"]
        return worker["state"]

    wait_for(lambda: Path("idle-with-helper").exists())
    activity = state()
    assert activity == "waiting", f"idle worker with a persistent helper showed {activity}"
    api("pane.send_keys", pane_id=panes()[worker_c]["pane_id"], keys=["Enter"])
    wait_for(lambda: Path("background-command").exists())
    assert state() == "working", "a real background shell command must count as work"
    print("PASS idle worker with a persistent helper and live worker background command")
    client = attach_client()
    # The real client resizes all tabs when it attaches. Wait for the new geometry.
    wait_for(lambda: panes()[worker_a]["scroll"]["viewport_rows"] == 40
             and api("pane.layout", pane_id=panes()[explorer]["pane_id"])["layout"]["area"]["width"] == 170)
    wide_lines = [output(worker_a, f"before{n}", n, 169) for n in (131, 168)]
    first = attach_view(worker_a, "'")
    output(worker_a, "selected", 100, 126)
    run("send", "--checkin", "off", "a", "reply-after-move", **inherited)
    history = run("peek", "a", "--lines", "0", **inherited)
    assert "history row 1\n" in history
    assert any(line.startswith("received:") and "reply-after-move" in line for line in history.splitlines()), history
    attach_view(worker_b, "'")
    parked = panes()[worker_a]
    assert parked["pane_id"] != first["pane_id"]
    assert parked["terminal_id"] == first["terminal_id"] and pid(parked) == before[worker_a][1]
    wide_lines.append(output(worker_a, "while-parked", 168, 169))
    attach_view(worker_a, ";")
    output(worker_a, "reselected", 100, 126)
    history = run("peek", "a", "--lines", "0", **inherited)
    assert all(line in history.replace("\n", "") for line in wide_lines), history
    attach_view(worker_b, "'")
    print("PASS 169-column parked PTY, 126-column split PTY and complete long lines after switching")
    run("close", "a", **inherited)
    assert worker_a not in panes() and panes()[worker_b]["focused"]
    run("close", "b", **inherited)
    assert worker_b not in panes() and tab_count(panes()[explorer]) == 1
    print("PASS inherited launch, switching, focus, scrollback, send and close")

    settings.write_text("backend: herdr\nherdr: {tab_bar: true}\n")
    run()
    assert tab_count(panes()[explorer]) > 1
    assert not tomllib.loads(generated.read_text())["ui"]["hide_tab_bar_when_single_tab"]
    assert api("pane.get", pane_id=user["pane_id"])["pane"]["terminal_id"] == user["terminal_id"]
    print("PASS tab-bar opt-in restores the shared tab layout")
finally:
    if client:
        client.terminate()
        client.wait(timeout=5)
    if endpoint.exists():
        subprocess.run([herdr, "server", "stop"], check=True, capture_output=True,
                       env={**env, "HERDR_SOCKET_PATH": str(endpoint)}, timeout=10)
