"""Drive the CLI against a private protocol-22 socket without launching any agents."""
import base64
import fcntl
from hashlib import sha256
import json
import os
from pathlib import Path
from socketserver import StreamRequestHandler, ThreadingUnixStreamServer, UnixStreamServer
import subprocess
import sys
import threading
import time

panes = {}
delayed = []
inputs = []
checked = threading.Event()
observed = threading.Event()
delivered = threading.Event()
watch = None
phase = "starting"
lead, worker = "installed:niles", "installed:niles-a"
pending = "installed:niles-c"
socket = str(Path.cwd() / "h.sock")
scroll = dict(offset_from_bottom=0, max_offset_from_bottom=1200, viewport_rows=24)


def launcher(directory):
    return Path(json.loads((directory / "meta.json").read_text())["launch"])


def pane(key, command=None):
    return dict(pane_id=key, terminal_id="term-" + key, tab_id="tab-" + key,
                workspace_id="w", focused=False, scroll=scroll, command=command)


def reply(method, p):
    global phase
    key = p.get("pane_id")
    if phase == "loading" and method in ("pane.list", "layout.export"):
        # The explorer must be unable to move panes throughout session discovery.
        with pane_lock.open("r+b") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                if method == "layout.export":
                    phase = "loaded"
            else:
                phase = f"explorer could move panes during {method}"
    if method == "ping":
        return dict(protocol=22)
    if method == "workspace.create":
        return dict(root_pane=pane("root"))
    if method == "layout.apply":
        key = p["tab_label"]
        assert key not in panes
        if key == pending:
            if phase == "rejected":
                panes[key] = pane(key, delayed[-1])
                raise LookupError("replacement rejected")
            delayed.append(p["root"]["command"])
            return None  # request pending, no reply or pane yet
        panes[key] = pane(key, p["root"]["command"])
        if key == "installed:niles-b":
            phase = "offline"
            directory = workers / "b"
            generation = json.loads((directory / "meta.json").read_text())["generation"]
            (directory / generation / "report.md").write_text("ready")
            run("agent", "status", "done", "fast", NILES_AGENT_DIR=str(directory), NILES_AGENT_GENERATION=generation)
            raise LookupError("new layout unavailable")
        if key == worker:
            return None  # applied, then disconnected before the reply
        return dict(layout=dict(focused_pane_id=key))
    if method == "pane.list":
        if phase == "offline":
            raise LookupError("server unavailable")
        if phase == "disconnect" and (workers / "c/status.log").exists():
            os.rename(socket, socket + ".paused")
        if watch:
            notes = watch.read_text()
            if "lead pane is scrolled up" in notes:
                scroll["offset_from_bottom"] = 0
            if "invalid Herdr terminal frame" in notes or inputs:
                observed.set()
        listed = list(panes.values())
        if phase == "claim":
            phase = "claimed"
            subprocess.run(delayed[-1], env=inside, check=True, timeout=5)
            panes[pending] = pane(pending, delayed[-1])
        if phase == "moving":
            # The explorer parks the old tab after listing and before export.
            panes[worker] = dict(panes[worker], tab_id=panes[lead]["tab_id"])
        return dict(panes=listed)
    if method == "layout.export":
        if key is None:
            key = next(k for k in panes if panes[k]["tab_id"] == p["tab_id"])
        return dict(layout=dict(root=dict(type="pane", **panes[key])))
    if method == "pane.move":
        dest = p["destination"]
        assert dest["split"] == "right" and dest["target_pane_id"] == "niles+home:explorer"
        panes[key]["tab_id"] = dest["tab_id"]
        return dict(move_result=dict(changed=True, pane=panes[key]))
    if method in ("pane.get", "pane.scroll", "pane.focus"):
        if method == "pane.scroll":
            scroll["offset_from_bottom"] = p["offset_from_bottom"]
        return dict(pane=panes[key])
    if method == "pane.process_info":
        # Linux supplies comm and no argv0. Only the shell PID identifies the holder.
        name = "tail" if key == pending or (inputs and key == worker) else "sh"
        return dict(process_info=dict(shell_pid=1, foreground_processes=[
            dict(pid=1, name=name), dict(pid=2, name="tail")]))
    if key == lead and (method == "pane.selection.read" or p.get("source") == "visible"):
        # Only the viewport follows a transient scroll away from the draft.
        text = "history"
        if phase == "resize":
            scroll["viewport_rows"] = 36
            phase = "redraw"
        elif phase == "redraw":
            phase = "redrawn"
        elif phase in ("scroll-back", "draft") and method == "pane.selection.read":
            assert p["anchor"]["row"] == 1200 and p["cursor"]["row"] == 1235
            text = "\n" * 35 + "❯\u00a0draft"
            phase = "draft" if phase == "scroll-back" else "hidden"
        elif phase == "hidden":
            phase = "ready"
        if phase in ("redraw", "hidden", "ready"):
            cursor = b"\x1b[1;1H\x1b[?25l" if phase == "hidden" else b"\x1b[36;6H\x1b[?25h"
            frame = dict(full=True, width=80, height=36, bytes=base64.b64encode(cursor).decode())
            Path("bin/herdr").write_text(f"#!/bin/sh\necho '{json.dumps(frame)}'\n")
        return dict(read=dict(text=text)) if method == "pane.read" else dict(text=text)
    if method == "pane.read":
        return dict(read=dict(text=str(inputs)))
    if method in ("pane.send_text", "pane.send_keys"):
        inputs.append((key, p.get("text", p.get("keys"))))
        if key == lead and p.get("keys") == ["Enter"]:
            delivered.set()
    elif method == "pane.copy_motion":
        row = 1200 + scroll["viewport_rows"] - 1
        assert p["motion"] == "line_end" and p["cursor"]["row"] == row
        if phase == "output":
            scroll["max_offset_from_bottom"] = 1224
        revision = 6 if phase in ("output", "redrawn", "scroll-back", "draft", "hidden", "ready") else 4
        if p.get("content_revision") not in (None, revision):
            phase = "scroll-back"
            raise LookupError("stale content")
        return dict(cursor=dict(row=row, col=3), content_revision=revision)
    elif method == "pane.selection.read":
        assert p["cursor"] == dict(row=1223, col=3) and p["content_revision"] == (6 if phase == "output" else 4)
        if p["anchor"]["row"] == 1198:
            return dict(text="stale history" if phase == "output" else "two extra rows")
        if p["anchor"]["row"] == 1200:
            checked.set()
            return dict(text="current screen")
        assert p["anchor"]["row"] == 0
        if phase == "quota" and log.stat().st_size == 1014:
            run("agent", "status", "failed", "x", NILES_AGENT_DIR=str(log.parent),
                NILES_AGENT_GENERATION=json.loads((log.parent / "meta.json").read_text())["generation"])
        return dict(text="last" if phase == "moving" else "stale")
    elif method == "pane.close":
        if phase == "report":
            # Even a writer bypassing the lock must survive a refused close intact.
            with log.open("ab") as status:
                assert status.tell() == 0
                try:
                    fcntl.flock(status, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    status.write(b"blocked: question\n")
                else:
                    raise AssertionError("log unlocked during teardown")
            raise LookupError("close refused")
        del panes[key]
        if key == pending:
            assert "busy" in run("close", "c", fails=True)
            assert "c gone:" not in run("wait", "--timeout", "0")
    else:
        raise AssertionError(method)
    return dict(type="ok")


class Handler(StreamRequestHandler):
    def handle(self):
        request = json.loads(self.rfile.readline())
        try:
            result = reply(request["method"], request["params"])
            if result is None:
                return
            response = dict(result=result)
        except (LookupError, StopIteration) as err:
            code = "layout_apply_failed" if request["method"] == "layout.apply" else "layout_not_found"
            response = dict(error=dict(code=code, message=str(err)))
        self.wfile.write((json.dumps(dict(id=request["id"], **response)) + "\n").encode())


inside = dict(os.environ, NILES_BACKEND="herdr", HERDR_SOCKET_PATH=socket, HERDR_PANE_ID=lead)


def run(*args, fails=False, prefix=(), **extra):
    env = dict(inside, **extra)
    proc = subprocess.run([*prefix, sys.argv[1], *args], env=env, capture_output=True, text=True, timeout=20)
    assert (proc.returncode != 0) == fails, (args, proc.stdout, proc.stderr)
    return proc.stderr if fails else proc.stdout


# Both servers advertise the same names. Only the recorded socket may receive input or close.
with ThreadingUnixStreamServer(socket, Handler) as first, UnixStreamServer(socket + "2", Handler) as second:
    for server in (first, second):
        threading.Thread(target=server.serve_forever, daemon=True).start()
    run(*sys.argv[2:])
    other_home = run("status", "home", HERDR_SOCKET_PATH=socket + "2")
    workspace = Path.cwd()
    session = Path.home() / ".niles/state" / sha256(os.fsencode(workspace)).hexdigest() / "@state/sessions/lead/session.json"
    session.parent.mkdir(parents=True)
    terminal = panes[lead]["terminal_id"]
    namespace = f"herdr://{sha256(os.fsencode(socket)).hexdigest()}/"
    pane_key = json.dumps({"Pane": namespace}, separators=(",", ":")).encode()
    pane_lock = Path.home() / ".niles/locks" / sha256(pane_key).hexdigest()
    session.write_text(json.dumps(dict(id="lead", entry_skill="solo", agent="claude",
        created_at="2026-01-01T00:00:00Z", workspace=str(workspace), brief=str(session.with_name("lead.md")),
        lead_pane=namespace + terminal)))
    assert "1 agents" in run("status", "home")
    assert run("status", "home", HERDR_SOCKET_PATH=socket + "2") == other_home
    panes[lead]["terminal_id"] = "replacement"
    assert run("status", "home") == other_home
    panes[lead]["terminal_id"] = terminal
    session.unlink()
    run("spawn", "--skill", "worker", "--agent", "claude:sonnet:high", "a", "task")
    log = next(Path.home().glob(".niles/state/**/worker/a/status.log"))
    workers = log.parents[1]
    spawn = run("spawn", "--skill", "worker", "b", "task", fails=True)
    assert "kept worker b" in spawn, spawn
    assert "done: fast" in (workers / "b/status.log").read_text()
    assert "server unavailable" in run("close", "a", fails=True)
    assert not log.read_bytes()
    retry = ("spawn", "--skill", "worker", "c", "task")
    phase = "disconnect"
    error = run(*retry, fails=True)
    assert "layout.apply failed to connect" in error and not (workers / "c").exists(), error
    os.rename(socket + ".paused", socket)
    phase = "connected"
    assert "kept worker c" in run(*retry, fails=True) and (workers / "c/meta.json").exists()
    assert "c gone:" not in run("wait", "--timeout", "0")
    directory = workers / "c"
    launcher(directory).write_text(":")
    Path("bin/sh").symlink_to("/bin/sh")
    Path("bin/tail").write_text("#!/bin/sh\n: > stranded-holder\n")
    Path("bin/tail").chmod(0o755)
    phase = "claim"
    assert "retry close" in run("close", "c", fails=True)
    Path("stranded-holder").unlink()
    meta = directory / "meta.json"
    execution = dict(mode="headless", billing="subscription",
                     capabilities=dict(resume="negotiated", cancel=True, attention=True))
    meta.write_text(json.dumps(dict(json.loads(meta.read_text()), execution=execution)))
    (directory / "acp-state.json").write_text(json.dumps(dict(assignment_submitted=True,
        capabilities=dict(resume=True, cancel=True, attention=True), turn=dict(state="Running"))))
    ticket, = (directory / "launching").iterdir()
    ticket.parent.chmod(0o500)
    if not os.access(ticket.parent, os.W_OK):
        assert "Permission denied" in run("resume", "c", fails=True)
    next(directory.glob(f"*/{ticket.name}")).parent.chmod(0o700)
    resumed = run("resume", "c", fails=True)
    assert "could not be confirmed" in resumed, resumed
    run("resume", "c", fails=True)
    assert len(delayed) == 2
    run("close", "c")
    phase = "rejected"
    assert "replacement rejected" in run(*retry, fails=True) and not directory.exists()
    del panes[pending]
    phase = "connected"
    assert "kept worker c" in run(*retry, fails=True)
    launcher(directory).write_text('printf "%s" "$HERDR_SOCKET_PATH" > reused-script')
    for argv, current in [(delayed[-2], False), (delayed[-1], True)]:
        subprocess.run(argv, env=dict(inside, HERDR_SOCKET_PATH=socket + "2"), check=True, timeout=5)
        assert Path("reused-script").exists() == Path("stranded-holder").exists() == current
    assert Path("reused-script").read_text() == socket
    run("close", "c")
    peek = ("peek", "a", "--lines", "2")
    assert run(*peek).strip() == "two extra rows"
    phase = "output"
    assert "viewport changed" in run(*peek, fails=True)
    phase = "connected"
    scroll["max_offset_from_bottom"] = 1200
    run()
    assert panes["niles+panels:help"]["tab_id"] == panes["niles+home:explorer"]["tab_id"]
    status = ("status", "sessions", "installed")
    before = run(*status)
    parked = panes.pop(worker)
    assert "window-dead" in run("workers"), "confirmed pane disappeared before the shell ran"
    home = run("status", "home")
    assert "1 lost" in home, home
    actual = run("status", "home", HERDR_SOCKET_PATH=socket + "2")
    assert actual == other_home, actual
    panes[worker] = parked
    command = parked.get("command")
    ticket = command[5]
    command[5] = panes.get("installed:niles-b").get("command")[5]
    assert "worker tag mismatch" in run("peek", "a", fails=True)
    command[5] = ticket
    foreign = Path(ticket).with_name(Path(ticket).suffix[1:])
    Path(ticket).rename(foreign)
    assert "foreign launch" in run(*peek, fails=True)
    foreign.rename(ticket)
    parked["terminal_id"], original = terminal, parked["terminal_id"]
    assert "duplicate Herdr terminal identity" in run(*peek, fails=True)
    parked["terminal_id"] = original
    assert run(*status) == before and "1:a" in before and "2:b" in before
    panes["foreign"] = pane("foreign")
    del panes["foreign"]["scroll"]
    for verb, args in [("send", ["wrong"]), ("close", [])]:
        assert "different multiplexer or socket" in run(verb, "a", *args, HERDR_SOCKET_PATH=socket + "2", fails=True)
        assert not log.read_bytes()
    phase = "quota"
    limit = (sys.executable, "-c", """import os, resource, signal, sys
signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
resource.setrlimit(resource.RLIMIT_FSIZE, (1024, 1024))
os.execv(sys.argv[1], sys.argv[1:])""")
    for length in (1024, 1023, 1014):
        initial = b"x" * (length - 1) + b"\n"
        log.write_bytes(initial)
        assert "failed to append" in run("close", "a", prefix=limit, fails=True)
        assert worker in panes and log.read_bytes() == initial + (b"failed: x\n" if length == 1014 else b"")
    log.write_bytes(b"working: old\ndone: partial")
    Path("bin/claude").write_text('#!/bin/sh\ncd "$NILES_AGENT_DIR" && mv status.log old && : > status.log\nexit 7\n')
    with log.open("ab") as original:
        fcntl.flock(original, fcntl.LOCK_EX)
        process = subprocess.Popen(["sh", launcher(log.parent)], env=inside)
        time.sleep(1)
        assert process.poll() is None, "exit bypassed the original log lock"
    assert process.wait(timeout=5) == 0 and not log.read_bytes(), log.read_bytes()
    assert log.with_name("old").read_bytes() == b"working: old\ndone: partial\0\nclosed: agent exited (status 7)\n"
    # Give a real watcher a scrolled viewport, then a failing cursor observer.
    Path("bin/claude").write_text("#!/bin/sh\nexec cat\n")
    scroll["offset_from_bottom"] = 20
    phase = "loading"
    with subprocess.Popen([sys.argv[1], "start", "--keep-skills"], env=inside,
                          stdin=subprocess.PIPE) as manager:
        assert checked.wait(12), "worker screen never read"
        assert phase == "loaded", phase
        watch = next(Path.home().glob(".niles/state/**/watch.log"))
        checkin = log.parent / "checkin"
        assert checkin.exists()
        phase = "report"
        assert "close refused" in run("close", "a", fails=True)
        assert log.read_bytes() == b"blocked: question\n", log.read_bytes()
        assert observed.wait(12), watch.read_text()
        assert not inputs and "lead pane is scrolled up" in watch.read_text(), inputs
        assert not checkin.exists(), "answered check-in still armed"
        phase = "resize"
        assert delivered.wait(12), watch.read_text()
        notes = watch.read_text()
        assert "viewport changed" in notes and "stale content" in notes, notes
        assert phase == "ready", (phase, inputs)
        assert inputs == [(lead, "\x1b[200~niles: a reported (blocked) — check workers\x1b[201~"), (lead, ["Enter"])]
    assert manager.returncode == 0
    watch = None
    inputs.clear()
    scroll["viewport_rows"] = 24
    scroll["offset_from_bottom"] = 20
    run("send", "a", "one\ntwo")
    assert scroll["offset_from_bottom"] == 0
    assert inputs == [(worker, "\x1b[200~one\ntwo\x1b[201~"), (worker, ["Enter"])]
    assert "pane-exited" in run("workers")
    scroll["offset_from_bottom"] = 20
    phase = "moving"
    run("close", "a")
    assert worker not in panes and "foreign" in panes
    assert next(Path.home().glob(".niles/state/**/final-pane.txt")).read_text() == "last\n"
