"""User service operations. Only the planned Niles and dedicated Caddy jobs are touched."""

import os
import plistlib
import re
import subprocess
import sys
from pathlib import Path

from setup_common import SetupError, absolute, require, run


class Service:
    def __init__(self, role, settings, home, state, service_path=None):
        self.platform = sys.platform
        self.role = role
        self.service_path = service_path
        if self.platform == "darwin":
            self.name = settings.get("service", f"dev.niles.{role}")
            self.file = home / "Library/LaunchAgents" / f"{self.name}.plist"
            self.domain = f"gui/{os.getuid()}"
        elif self.platform == "linux":
            self.name = settings.get("service", f"niles-{role}.service")
            user_config = absolute(os.environ.get("XDG_CONFIG_HOME") or str(home / ".config"))
            self.file = user_config / "systemd/user" / self.name
            self.drop_in = self.file.with_name(self.file.name + ".d") / "90-niles-remote-setup.conf"
        else:
            raise SetupError("use a macOS launchd or Linux systemd user session")
        require(re.fullmatch(r"[A-Za-z0-9_-][A-Za-z0-9_.@-]*", self.name), "invalid service name")
        require(self.platform != "linux" or self.name.endswith(".service"), "use a systemd .service name")
        self.log = state / f"{role}.log"

    def spec(self):
        return {"name": self.name, "platform": self.platform, "file": str(self.file)}

    @classmethod
    def from_spec(cls, spec):
        self = cls.__new__(cls)
        self.name = spec["name"]
        self.platform = spec["platform"]
        self.file = absolute(spec["file"])
        if self.platform == "darwin":
            self.domain = f"gui/{os.getuid()}"
        return self

    def status(self):
        if self.platform == "darwin":
            # Same missing-service status handled by src/doctor/service.rs. A missing GUI
            # domain is a preflight failure because bootstrap needs an active login.
            result = subprocess.run(("launchctl", "print", f"{self.domain}/{self.name}"),
                                    capture_output=True, text=True, timeout=10)
            if result.returncode == 113:
                return False, None
            require(result.returncode == 0, f"{self.name}: launchctl print failed ({result.returncode}); check the GUI login")
            pid = re.search(r"^\s*pid = (\d+)$", result.stdout, re.MULTILINE)
            program = re.search(r"^\s*program = (.+)$", result.stdout, re.MULTILINE)
            return True, Path(program[1]) if pid and program else None
        # systemctl show exports MainPID and LoadState for scripts (systemd 254, systemctl(1)).
        result = subprocess.run(("systemctl", "--user", "show", "-p", "MainPID,LoadState,FragmentPath", self.name),
                                capture_output=True, text=True, timeout=10)
        props = dict(line.split("=", 1) for line in result.stdout.splitlines())
        if props.get("LoadState") == "not-found" and result.returncode in (0, 1):
            return False, None
        require(result.returncode == 0, f"{self.name}: systemctl show failed; check the user manager")
        require(props["LoadState"] == "loaded", f"{self.name}: {props['LoadState']}")
        require(Path(props["FragmentPath"]).resolve() == self.file.resolve(),
                f"{self.name}: expected the owned unit at {self.file}")
        pid = int(props["MainPID"])
        return pid > 0, Path(os.readlink(f"/proc/{pid}/exe")) if pid else None

    def launch_environment(self):
        if self.platform == "darwin" and self.file.exists():
            return plistlib.loads(self.file.read_bytes()).get("EnvironmentVariables", {})
        return {}

    def prepare(self, argv, environment, scratch):
        if self.platform == "darwin":
            data = plistlib.loads(self.file.read_bytes()) if self.file.exists() else {
                "Label": self.name, "RunAtLoad": True, "KeepAlive": True,
                "StandardOutPath": str(self.log), "StandardErrorPath": str(self.log),
            }
            require(data.get("Label") == self.name, f"launch agent label differs from {self.name}")
            data.pop("Program", None)
            data["ProgramArguments"] = [str(arg) for arg in argv]
            env = data.setdefault("EnvironmentVariables", {})
            env.setdefault("PATH", self.service_path)
            env.update(environment)
            body = plistlib.dumps(data)
            prepared = scratch / self.file.name
            prepared.write_bytes(body)
            run("plutil", "-lint", "--", prepared, timeout=10)
            return {self.file: body}

        # systemd 254 systemd.service(5) documents empty ExecStart resetting the list.
        # systemd.syntax(7) supplies C-style quoting. ExecStart interprets both % and $.
        def quote(value, *, command=False, specifiers=True):
            value = str(value)
            if specifiers:
                value = value.replace("%", "%%")
            if command:
                value = value.replace("$", "$$")
            value = value.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\r", "\\r")
            return f'"{value}"'

        base = self.file.read_bytes() if self.file.exists() else (
            "[Unit]\nAfter=network-online.target\n\n"
            "[Service]\nRestart=on-failure\nRestartSec=5\n"
            f"Environment={quote(f'PATH={self.service_path}')}\n\n"
            "[Install]\nWantedBy=default.target\n"
        ).encode()
        drop_in = ["[Service]", "ExecStart=", "ExecStart=" + " ".join(quote(arg, command=True) for arg in argv)]
        result = {}
        if environment:
            # systemd 254 systemd.exec(5) warns that Environment= is exposed via D-Bus.
            # Keep the assignments in a private EnvironmentFile instead of the unit.
            env_file = self.log.with_suffix(".env")
            drop_in.append("EnvironmentFile=" + quote(env_file))
            result[env_file] = "".join(
                f"{key}={quote(value, specifiers=False)}\n" for key, value in environment.items()
            ).encode()
        body = ("\n".join(drop_in) + "\n").encode()
        prepared = scratch / self.file.name
        prepared.write_bytes(base)
        drop_path = scratch / self.drop_in.relative_to(self.file.parent)
        drop_path.parent.mkdir()
        drop_path.write_bytes(body)
        run("systemd-analyze", "--user", "verify", prepared,
            env={**os.environ, "SYSTEMD_UNIT_PATH": f"{scratch}:"}, timeout=20)
        result[self.drop_in] = body
        if not self.file.exists():
            result[self.file] = base
        return result

    def stop(self):
        loaded, _ = self.status()
        if loaded:
            if self.platform == "darwin":
                run("launchctl", "bootout", f"{self.domain}/{self.name}", timeout=30)
            else:
                run("systemctl", "--user", "stop", self.name, timeout=60)

    def refresh(self):
        if self.platform == "linux":
            run("systemctl", "--user", "daemon-reload", timeout=30)

    def start(self):
        if self.platform == "darwin":
            run("launchctl", "bootstrap", self.domain, self.file, timeout=30)
        else:
            run("systemctl", "--user", "start", self.name, timeout=60)
