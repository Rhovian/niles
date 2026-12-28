"""Synthetic tmux pane inventory for the worker, watcher and remote fixtures."""
import json
import os
from pathlib import Path

if "TMUX_PANES" in os.environ:
    if os.environ["TMUX_PANES"] == "no server":
        raise SystemExit("no server running")
    if os.environ["TMUX_PANES"]:
        print(os.environ["TMUX_PANES"])
else:
    os.write(1, b"other\tshell\t%0\t0\t\t\t\xff\t@0\t1\n")
    windows = dict(row.split("\t") for row in os.getenv("TMUX_WINDOWS", "").splitlines())
    for index, path in enumerate(sorted(Path(os.environ["TEST_WORKERS"]).glob("*/meta.json")), 1):
        meta = json.loads(path.read_text())
        if meta.get("phase") != "active" or ":" not in meta.get("window", ""):
            continue
        session, name = meta.get("window").split(":", 1)
        if windows and name not in windows:
            continue
        dead = windows.get(name, "0")
        print(session, name, f"%{index}", dead,
              meta["project"].replace("%", "%25").replace("\n", "%0A"), meta.get("id"),
              f"env NILES_WORKER_LAUNCH={meta.get('generation')} sh", f"@{index}", "" if dead == "1" else index, sep="\t")
