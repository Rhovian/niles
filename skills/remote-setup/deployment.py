"""Stage releases and apply one machine's deployment with a durable rollback journal."""

import fcntl
import hashlib
import json
import os
import shutil
import stat
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

from release import caddyfile, stage_release
from services import Service
from setup_common import (
    SetupError, Unavailable, absolute, denied, https, issuer_checks, json_bytes, proxy_checks,
    require, run, shell_release,
)


def fsync_dir(path):
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def publish(path, body, mode=0o600):
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(body, Path):
        with tempfile.TemporaryDirectory(dir=path.parent) as work:
            temporary = Path(work) / path.name
            temporary.symlink_to(body)
            os.replace(temporary, path)
            fsync_dir(path.parent)
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        try:
            os.fchmod(stream.fileno(), mode)
            stream.write(body)
            stream.flush()
            os.fsync(stream.fileno())
            os.replace(temporary, path)
            fsync_dir(path.parent)
        finally:
            temporary.unlink(missing_ok=True)


def optional(path):
    try:
        return path.read_bytes()
    except FileNotFoundError:
        return None


def installed(path):
    return path.readlink() if path.is_symlink() else optional(path)


def fingerprint(body):
    if isinstance(body, Path):
        return "symlink:" + hashlib.sha256(os.fsencode(body)).hexdigest()
    return hashlib.sha256(body).hexdigest()


def check_serve(plan):
    target = plan.origin.removeprefix("https://")
    if ":" not in target:
        target += ":443"
    expected = plan.local_relay()
    socket = plan.relay.get("tailscale_socket")
    cli = ("tailscale", f"--socket={socket}") if socket else ("tailscale",)
    serve = json.loads(run(*cli, "serve", "status", "--json", timeout=10))
    # Tailscale v1.96.2 stores Service handlers under Services[svc:name].
    # https://github.com/tailscale/tailscale/blob/v1.96.2/ipn/serve.go
    config = serve
    if plan.service:
        config = serve.get("Services", {}).get(plan.service, {})
        require(config.get("TCP", {}).get("443", {}).get("HTTPS") is True,
                f"configure {plan.service} to serve HTTPS on port 443")
    handlers = config.get("Web", {}).get(target, {}).get("Handlers", {})
    require(handlers.get("/", {}).get("Proxy") == expected,
            f"Serve HTTPS root must forward to {expected}; inspect existing mounts before adding it")
    require(not plan.service or set(handlers) == {"/"}, "use only the root mount for the Remote Service")
    require(not serve.get("AllowFunnel", {}).get(target), "disable Funnel on the PWA HTTPS listener")


class Deployment:
    def __init__(self, state, home):
        self.state = state
        self.home = home
        self.pending = state / "pending"
        self.managed = state / "active.json"
        self.last = state / "last-activation"
        self.shell = state / "bin/niles"

    def check_shell_path(self):
        parent = self.shell.parent
        require(not parent.is_symlink() and (not parent.exists() or parent.is_dir())
                and (not self.shell.exists() or self.shell.is_symlink()),
                f"expected a setup-managed link at {self.shell}")
        # shutil.which (Python 3.12 library/shutil.html) checks executable candidates;
        # the planned link may not exist yet, so inspect only earlier directories.
        target = parent.resolve()
        for directory in map(Path, os.get_exec_path()):
            if directory.resolve() == target:
                return
            if shutil.which("niles", path=str(directory.absolute())):
                break
        raise SetupError(f"put {parent} first on the shell PATH before setting up Niles")

    @contextmanager
    def lock(self):
        self.state.mkdir(parents=True, exist_ok=True, mode=0o700)
        info = self.state.lstat()
        require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and info.st_mode & 0o077 == 0,
                "deployment state must be a private directory owned by the service user")
        with (self.state / "lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise SetupError("another operation holds the deployment lock") from None
            yield

    def prepare(self, plan, tool, scratch):
        require(plan.backend is not None or plan.relay is not None, "plan has no local role")
        if plan.backend is not None:
            self.check_shell_path()
        origins = {https(host["issuer"]) for host in plan.hosts.values()}
        origins.update(host["token_origin"] for host in plan.hosts.values() if "token_origin" in host)
        for label, check, peer in issuer_checks(plan):
            discovered = check_named(label, check, peer=peer)
            if discovered is not None:
                origins.update(discovered)
        binary, web = stage_release(self.state, plan)
        prepared = {}
        for role, settings in (("remote", plan.backend), ("caddy", plan.relay)):
            if settings is None:
                continue
            service = Service(role, settings, self.home, self.state,
                              settings.get("service_path", os.environ["PATH"]))
            active, running = service.status()
            if role == "remote":
                config = self.home / ".niles/config.yaml"
                service_env = service.launch_environment()
                require("HOME" not in service_env or Path(service_env["HOME"]).resolve() == self.home.resolve(),
                        f"{service.name}: run setup with the service's HOME")
                host = plan.hosts[settings["id"]]
                overlay = {"web": {"bind": host["bind"], "resource": plan.resource(settings["id"])},
                           "issuer": host["issuer"], "grants": settings["grants"]}
                env = {}
                if plan.exchange:
                    secret_file = absolute(settings["secret_file"])
                    info = secret_file.lstat()
                    require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid()
                            and info.st_mode & 0o077 == 0, "secret_file must be a private regular file owned by the service user")
                    secret = secret_file.read_text().removesuffix("\n")
                    require(secret and not any(ord(char) < 32 for char in secret),
                            "secret_file must contain a single nonempty secret")
                    env[settings["secret_env"]] = secret
                    overlay["introspection"] = {"issuer": host["issuer"], "client_id": host["client_id"],
                                                "client_secret_env": settings["secret_env"]}
                args = [tool or binary, "remote", "prepare-config", "--config", config]
                if settings.get("legacy"):
                    args.append("--legacy")
                merged = check_named("Niles config and backend issuers", lambda: run(
                    *args, input=json_bytes(overlay), env={**os.environ, **service_env, **env},
                ))
                files = {config: merged + b"\n"}
                argv = [binary, "remote", "--port", host["port"]]
                payload = {"binary": str(binary)}
                address = plan.upstream(settings["id"])
                probes = [(f"backend {host['id'] or 'direct'}", lambda: denied(
                    f"http://{address}/api/projects"), False)]
            else:
                env = {}
                metadata = {"hosts.json": json_bytes(plan.manifest()), "niles-release.json":
                            json_bytes(shell_release((web / "index.html").read_bytes(), plan.version))}
                bundle = self.state / "bundles" / hashlib.sha256(b"".join(metadata.values())).hexdigest()
                if not bundle.exists():
                    bundle.parent.mkdir(parents=True, exist_ok=True)
                    with tempfile.TemporaryDirectory(dir=bundle.parent) as work:
                        assets = Path(work) / "web"
                        shutil.copytree(web, assets)
                        for name, body in metadata.items():
                            (assets / name).write_bytes(body)
                        assets.rename(bundle)
                config = self.state / "Caddyfile"
                candidate = scratch / "Caddyfile"
                candidate.write_bytes(caddyfile(plan, bundle, sorted(origins)))
                run(settings["caddy"], "validate", "--config", candidate, "--adapter", "caddyfile", timeout=20)
                files = {config: candidate.read_bytes()}
                argv = [settings["caddy"], "run", "--config", config, "--adapter", "caddyfile"]
                payload = {"binary": settings["caddy"], "web": str(bundle), "caddyfile": str(config),
                           "publication": publication(plan)}
                probes = list(proxy_checks(plan))
            draft = scratch / role
            draft.mkdir()
            files.update(service.prepare(argv, env, draft))
            for path in files:
                require(not path.is_symlink(), f"replace the symlink at {path} with the owned configuration file first")
            prepared[role] = {"service": service, "active": active, "running": running, "payload": payload,
                              "files": files, "settings": settings, "probes": probes}
        require(len({item["service"].name for item in prepared.values()}) == len(prepared),
                "Niles and Caddy need separate service names")
        return prepared

    def apply(self, plan, tool, *, enroll=False):
        if self.pending.exists():
            self.restore()
            return
        previous = json.loads(optional(self.managed) or b"{}")
        if enroll:
            check_enrollment(plan, previous)
        if plan.relay is not None:
            check_named("Serve HTTPS root", lambda: check_serve(plan))
        with tempfile.TemporaryDirectory(dir=self.state) as work:
            prepared = self.prepare(plan, tool, Path(work))
        changes = {}
        jobs = {}
        for role, item in prepared.items():
            changed = {path: new for path, new in item["files"].items() if optional(path) != new}
            if role == "remote":
                binary = Path(item["payload"]["binary"])
                if installed(self.shell) != binary:
                    changed[self.shell] = binary
            running = item["running"]
            if changed or running is None or running.resolve() != Path(item["payload"]["binary"]).resolve():
                changes.update(changed)
                jobs[role] = item
        if not jobs:
            for item in prepared.values():
                for label, check, peer in item["probes"]:
                    check_named(label, check, peer=peer)
            print("Local deployment already matches the plan")
            return
        # Check every other host from the relay before changing its route table.
        if plan.relay is not None and not plan.service:
            local = plan.backend["id"] if plan.backend is not None else None
            for host_id in plan.hosts:
                if host_id != local:
                    check_named(f"backend {host_id or 'direct'} from relay",
                                lambda: denied(f"http://{plan.upstream(host_id)}/api/projects"))

        backup = self.snapshot(jobs, changes, previous)
        try:
            for item in reversed(jobs.values()):
                item["service"].stop()
            retire_subscriptions(backup, restoring=False)
            for path, body in changes.items():
                publish(path, body)
            for role, item in prepared.items():
                if role in jobs:
                    service = item["service"]
                    service.refresh()
                    service.start()
                    await_ready(service, item["payload"]["binary"])
                for label, check, peer in item["probes"]:
                    check_named(label, check if peer else lambda: await_probe(check), peer=peer)
        except Exception as failure:
            print(f"Activation failed: {explain(failure)}. Restoring {backup}", flush=True)
            self.restore()
            raise SetupError("activation failed and the previous deployment was restored") from None
        self.pending.unlink()
        fsync_dir(self.state)
        print(f"Deployment activated. Previous deployment backed up in {backup}")

    def snapshot(self, jobs, changes, previous):
        prior_payload = {}
        for role, item in jobs.items():
            name = item["service"].name
            managed = previous.get(role, {})
            require(not managed or managed["name"] == name, f"managed {role} service is {managed.get('name')}; use the same service")
            settings = item["settings"]
            prior = dict(managed)
            if item["active"] and not managed:
                fields = ("binary", "web", "caddyfile") if role == "caddy" else ("binary",)
                for field in fields:
                    value = settings.get(f"previous_{field}")
                    require(value is not None, f"inventory the live {name} and supply previous_{field}")
                    prior[field] = value
            if role == "remote" and settings.get("previous_binary") and item["running"] is not None:
                if absolute(prior["binary"]).resolve() != item["running"].resolve():
                    prior["binary"] = settings["previous_binary"]
            if item["running"] is not None and prior:
                require(absolute(prior["binary"]).resolve() == item["running"].resolve(),
                        f"inventory mismatch for running {name}; check its configured executable")
            prior_payload[role] = prior

        all_payload = {**previous, **{role: {"name": item["service"].name, **item["payload"]}
                                    for role, item in jobs.items()}}
        changes[self.managed] = json_bytes(all_payload)
        backups = self.state / "backups"
        backups.mkdir(exist_ok=True)
        backup = Path(tempfile.mkdtemp(dir=backups))
        changes[self.last] = backup.name.encode()
        files = {}
        payloads = {}
        for index, path in enumerate(changes):
            if path.exists() or path.is_symlink():
                snapshot = backup / f"file-{index}"
                shutil.copy2(path, snapshot, follow_symlinks=False)
                files[str(path)] = snapshot.name
            else:
                files[str(path)] = None
        for role, prior in prior_payload.items():
            for field in ("binary", "web", "caddyfile"):
                if field in prior:
                    path = absolute(prior[field])
                    snapshot = backup / f"{role}-{field}"
                    if field == "web":
                        shutil.copytree(path, snapshot, symlinks=True)
                    else:
                        shutil.copy2(path, snapshot)
                    payloads[str(path)] = snapshot.name
        subscriptions = self.home / ".niles/remote/subscriptions"
        remote = jobs.get("remote")
        legacy = remote and remote["settings"].get("legacy") and not previous.get("remote")
        manifest = {
            "files": files, "payloads": payloads,
            "installed": {str(path): fingerprint(body) for path, body in changes.items()},
            "services": [(item["service"].spec(), item["active"], str(item["running"]) if item["running"] else None)
                         for item in jobs.values()],
            "subscriptions": str(subscriptions) if legacy and subscriptions.exists() else None,
        }
        publish(backup / "journal.json", json_bytes(manifest))
        publish(self.pending, backup.name.encode())
        return backup

    def rollback(self, backup):
        require(not self.pending.exists(), "recover the interrupted operation before rolling back")
        require(backup.parent == self.state / "backups" and optional(self.last) == backup.name.encode(),
                "select the backup path printed by the latest successful activation")
        journal = json.loads((backup / "journal.json").read_bytes())
        for dest, digest in journal["installed"].items():
            body = installed(absolute(dest))
            require(body is not None and fingerprint(body) == digest,
                    f"{dest} changed after activation; save and reconcile those changes first")
        publish(self.pending, backup.name.encode())
        self.restore()

    def restore(self):
        marker = optional(self.pending)
        if marker is None:
            print("No interrupted deployment to recover")
            return
        backup = self.state / "backups" / marker.decode()
        journal = json.loads((backup / "journal.json").read_bytes())
        services = [(Service.from_spec(spec), active, running) for spec, active, running in journal["services"]]
        for service, _, _ in reversed(services):
            service.stop()
        retire_subscriptions(backup, restoring=True)
        for dest, snapshot in journal["payloads"].items():
            path = absolute(dest)
            source = backup / snapshot
            # Releases use new locations. Restore an original if it has since been removed.
            if not path.exists():
                if source.is_dir():
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with tempfile.TemporaryDirectory(dir=path.parent) as work:
                        staging = Path(work) / "web"
                        shutil.copytree(source, staging, symlinks=True)
                        staging.rename(path)
                else:
                    publish(path, source.read_bytes(), stat.S_IMODE(source.stat().st_mode))
        for dest, snapshot in journal["files"].items():
            path = absolute(dest)
            if snapshot is None:
                path.unlink(missing_ok=True)
            else:
                source = backup / snapshot
                publish(path, installed(source), stat.S_IMODE(source.lstat().st_mode))
        for service, active, running in services:
            service.refresh()
            if active:
                service.start()
                if running:
                    await_ready(service, running)
        self.pending.unlink()
        fsync_dir(self.state)
        print(f"Restored the previous files and service state from {backup}")


def retire_subscriptions(backup, *, restoring):
    raw = json.loads((backup / "journal.json").read_bytes())["subscriptions"]
    if raw is None:
        return
    directory = absolute(raw)
    retired = directory.with_name(f"subscriptions.before-{backup.name}")
    if restoring:
        if retired.exists():
            if directory.exists():
                directory.rename(directory.with_name(f"subscriptions.failed-{backup.name}"))
            retired.rename(directory)
    elif directory.exists():
        directory.rename(retired)


def publication(plan):
    return {"origin": plan.origin, "exchange": plan.exchange,
            "version": plan.version, "hosts": plan.hosts}


def check_enrollment(plan, previous):
    require(plan.relay is not None and plan.backend is None, "enroll takes a relay-only plan")
    old = previous.get("caddy", {}).get("publication")
    require(old is not None, "apply the existing relay deployment before using enroll")
    new = publication(plan)
    require(all(new[key] == old[key] for key in ("version", "origin", "exchange")),
            "enrollment must reuse the deployed release, origin and exchange mode")
    require(all(new["hosts"].get(host_id) == {"issuer": old.get("issuer"), **host}
                for host_id, host in old["hosts"].items()),
            "enrollment must preserve every existing host and route")


def await_probe(check):
    # The service manager may report a PID before the HTTP listener is open.
    deadline = time.monotonic() + 15
    while True:
        try:
            return check()
        except Unavailable:
            if time.monotonic() >= deadline:
                raise
        time.sleep(0.25)


def check_named(label, check, *, peer=False):
    try:
        result = check()
    except (SetupError, OSError, ValueError, TypeError, AttributeError, KeyError, subprocess.SubprocessError) as error:
        if peer and isinstance(error, Unavailable):
            print(f"UNAVAILABLE {label}: {error}")
            return
        raise SetupError(f"{label}: {explain(error)}") from None
    print(f"OK {label}")
    return result


def explain(error):
    if isinstance(error, subprocess.CalledProcessError):
        return f"{Path(error.cmd[0]).name} exited {error.returncode}; check the command or service log on this machine"
    if isinstance(error, subprocess.TimeoutExpired):
        return f"{Path(error.cmd[0]).name} timed out"
    if isinstance(error, (ValueError, TypeError, AttributeError, KeyError)):
        return "invalid input or response format; check the plan, metadata or service"
    return str(error)


def await_ready(service, binary):
    # launchctl bootstrap is asynchronous (launchctl(1)). Check its reported program
    # rather than using a fixed delay. systemctl start may also return before the bind.
    deadline = time.monotonic() + 15
    while True:
        _, program = service.status()
        if program is not None and program.resolve() == Path(binary).resolve():
            return
        require(time.monotonic() < deadline, f"{service.name} is not running {binary}; read its log")
        time.sleep(0.25)
