"""Run the remote setup checks without touching host services or network policy."""

import contextlib
import io
import json
import os
import plistlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from email.message import Message
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "skills/remote-setup"))

import deployment
import remote_setup
import services
import setup_common
from setup_common import Plan, SetupError, json_bytes, shell_release


class Interrupted(BaseException):
    pass


def response(status, body=b"", **headers):
    message = Message()
    for key, value in headers.items():
        message[key.replace("_", "-")] = value
    return status, message, body


class RemoteSetupTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.home = Path(directory.name).resolve()
        self.state = self.home / "private"
        self.shell = self.state / "bin/niles"
        self.legacy_tool = self.home / "prepare-config-tool"
        self.config = self.home / ".niles/config.yaml"
        self.service_dir = self.home / "Library/LaunchAgents"
        self.secret = self.home / "secret"
        self.secret.write_text("private-client-secret\n")
        self.secret.chmod(0o600)
        (self.home / "caddy").write_text("fixture Caddy executable")
        self.deploy = deployment.Deployment(self.state, self.home)
        self.data = {
            "version": "1.16.0", "origin": "https://relay.example.test",
            "issuer": "https://idp.example.test", "exchange": True, "tsidp": True,
            "hosts": [{"id": "relay", "name": "Relay", "client_id": "relay-client", "bind": "100.64.0.2"}],
            "backend": {"id": "relay", "grants": [{"subject": "123", "project": "demo", "access": "read"}],
                        "secret_env": "NILES_PWA_CLIENT_SECRET", "secret_file": str(self.secret)},
            "relay": {"caddy": str(self.home / "caddy")},
        }
        self.path = self.home / "plan.json"
        self.running = {}
        self.transitions = []
        self.start_failure = None
        self.bad_route = None
        self.bad_issuer = False
        self.serve_status = {"Web": {"relay.example.test:443": {"Handlers": {
            "/": {"Proxy": "http://127.0.0.1:8080"}, "/unrelated": {"Path": "/unrelated"}}}}}
        self.patches = [
            patch.dict(os.environ, PATH=f"{self.shell.parent}{os.pathsep}{os.defpath}"),
            patch.object(services.sys, "platform", "darwin"),
            patch.object(services.subprocess, "run", side_effect=self.command),
            patch.object(setup_common, "request", side_effect=self.http),
        ]
        for fixture in self.patches:
            fixture.start()
            self.addCleanup(fixture.stop)

    def plan(self):
        self.path.write_bytes(json_bytes(self.data))
        return Plan(self.path)

    def command(self, argv, **kwargs):
        args = [str(arg) for arg in argv]
        if args[0] == "launchctl":
            if args[1] == "print":
                name = args[2].rsplit("/", 1)[1]
                path = self.running.get(name)
                if path is None:
                    return subprocess.CompletedProcess(args, 113, "", "")
                return subprocess.CompletedProcess(args, 0, f"\tprogram = {path}\n\tpid = 42\n", "")
            if args[1] == "bootout":
                name = args[2].rsplit("/", 1)[1]
                self.transitions.append(("stop", name))
                del self.running[name]
                return subprocess.CompletedProcess(args, 0, b"")
            if args[1] == "bootstrap":
                plist = plistlib.loads(Path(args[3]).read_bytes())
                name = plist["Label"]
                binary = Path(plist["ProgramArguments"][0])
                self.transitions.append(("start", name))
                if self.start_failure is not None and "releases" in binary.parts:
                    error = self.start_failure
                    self.start_failure = None
                    raise error
                self.running[name] = binary
                return subprocess.CompletedProcess(args, 0, b"")
        if args[0] == "tailscale":
            socket = self.data["relay"].get("tailscale_socket")
            self.assertEqual(args[1:], ([f"--socket={socket}"] if socket else []) + ["serve", "status", "--json"])
            return subprocess.CompletedProcess(args, 0, json_bytes(self.serve_status))
        if args[0] == "cargo":
            version = args[args.index("--version") + 1].removeprefix("=")
            binary = Path(args[args.index("--root") + 1]) / "bin/niles"
            binary.parent.mkdir(parents=True)
            binary.write_text(version)
            binary.chmod(0o700)
            return subprocess.CompletedProcess(args, 0, b"")
        if args[0] == "curl":
            archive = Path(args[args.index("--output") + 1])
            source = os.environ.get("NILES_SETUP_TEST_WEB_ARCHIVE")
            if source is not None and "/v1.16.0/" in args[-1]:
                shutil.copyfile(source, archive)
            else:
                with tarfile.open(archive, "w:gz") as output:
                    index = tarfile.TarInfo("./index.html")
                    page = b"<html>fixture release</html>"
                    index.size = len(page)
                    output.addfile(index, io.BytesIO(page))
            return subprocess.CompletedProcess(args, 0, b"")
        if args[1:] == ["--version"]:
            version = Path(args[0]).read_text()
            return subprocess.CompletedProcess(args, 0, f"niles {version} (hash, built now, features: remote)\n".encode())
        if args[1:3] == ["remote", "prepare-config"]:
            binary = Path(args[0])
            selected = self.data["version"]
            if selected == "1.16.0":
                self.assertEqual(binary, self.legacy_tool)
            else:
                self.assertEqual(binary.read_text(), selected)
            before = Path(args[args.index("--config") + 1])
            data = json.loads(before.read_bytes()) if before.exists() else {}
            overlay = json.loads(kwargs["input"])
            if "introspection" in overlay:
                client = overlay["introspection"]["client_id"]
                expected = {"relay-client": "private-client-secret", "desktop-client": "private-desktop-secret"}
                self.assertEqual(kwargs["env"][overlay["introspection"]["client_secret_env"]], expected[client])
            remote = data.setdefault("remote", {})
            if "--legacy" in args:
                remote.pop("relay_node", None)
            remote["web"] = overlay["web"]
            remote["issuers"] = {overlay["issuer"]: overlay["grants"]}
            remote["introspection"] = overlay.get("introspection")
            return subprocess.CompletedProcess(args, 0, json_bytes(data).rstrip())
        if args[0] == "plutil":
            if os.uname().sysname == "Darwin":
                return self.real_run(args, check=True, capture_output=True)
            return subprocess.CompletedProcess(args, 0, b"")
        if args[1] == "validate":
            real_caddy = os.environ.get("NILES_SETUP_TEST_CADDY")
            if real_caddy:
                return self.real_run([real_caddy, *args[1:]], check=True, capture_output=True)
            return subprocess.CompletedProcess(args, 0, b"")
        self.fail(f"unexpected fixture command: {args}")

    real_run = staticmethod(subprocess.run)

    def http(self, url, *, headers=None):
        issuer = self.data["hosts"][0].get("issuer", self.data.get("issuer"))
        origin = self.data["origin"]
        if url == "https://desktop-login.example.test/.well-known/openid-configuration":
            raise setup_common.Unavailable("peer issuer out of reach")
        if url == issuer + "/.well-known/openid-configuration":
            if self.bad_issuer:
                return response(503)
            return response(200, json_bytes({"issuer": issuer, "token_endpoint": issuer + "/token",
                                              "introspection_endpoint": issuer + "/introspect",
                                              "jwks_uri": issuer + "/keys", "authorization_endpoint": issuer + "/authorize",
                                              "code_challenge_methods_supported": ["S256"]}),
                            Access_Control_Allow_Origin=origin)
        if url == issuer + "/keys":
            return response(200, b'{"keys":[{"kty":"RSA"}]}')
        local_relay = "http://127.0.0.1:8080"
        if url.startswith("http://100."):
            self.assertTrue(headers and "Authorization" not in headers)
            if "100.64.0.3" in url and "dev.niles.desktop" not in self.running:
                return response(502)
            if "100.64.0.2" in url and "dev.niles.remote" not in self.running:
                return response(502)
            return response(401, WWW_Authenticate="Bearer")
        if url.startswith((origin + "/", local_relay + "/")):
            if "dev.niles.caddy" not in self.running:
                return response(502)
            config = (self.state / "Caddyfile").read_text()
            assets = Path(config.split('root * "', 1)[1].split('"', 1)[0])
            self.assertIn("dev.niles.caddy", self.running)
            path = url.removeprefix(origin).removeprefix(local_relay)
            if path == "/":
                return response(200, (assets / "index.html").read_bytes(), Content_Type="text/html")
            if path in ("/hosts.json", "/niles-release.json"):
                return response(200, (assets / path[1:]).read_bytes(), Cache_Control="no-store")
            if f"handle_path /h/{path.split('/')[2]}/*" not in config:
                return response(404)
            host = path.split("/")[2]
            if host == "desktop" and "dev.niles.desktop" not in self.running:
                return response(502)
            return response(401, WWW_Authenticate="Bearer", X_Niles_Route=self.bad_route or host)
        raise AssertionError(f"unexpected URL {url}")

    def apply(self, *, enroll=False):
        plan = self.plan()
        with self.deploy.lock():
            self.deploy.apply(plan, self.legacy_tool if plan.version == "1.16.0" else None, enroll=enroll)

    def legacy(self):
        self.data["backend"]["legacy"] = True
        self.service_dir.mkdir(parents=True)
        old_web = self.home / "old-web"
        old_web.mkdir()
        (old_web / "index.html").write_text("previous shell")
        old_caddyfile = self.home / "old-Caddyfile"
        old_caddyfile.write_text("old Caddy config")
        self.data["relay"].update(previous_web=str(old_web), previous_caddyfile=str(old_caddyfile))
        for role, settings in [("remote", "backend"), ("caddy", "relay")]:
            name = f"dev.niles.{role}"
            binary = self.home / f"legacy-{role}"
            binary.write_text("1.15.0")
            self.data[settings]["previous_binary"] = str(binary)
            (self.service_dir / f"{name}.plist").write_bytes(plistlib.dumps({
                "Label": name, "ProgramArguments": [str(binary), "old-args"],
                "EnvironmentVariables": {"KEEP": "existing"},
            }))
            self.running[name] = binary
        self.subscriptions = self.home / ".niles/remote/subscriptions"
        self.subscriptions.mkdir(parents=True)
        (self.subscriptions / "legacy").write_text("private subscription")
        self.key = self.subscriptions.parent / "vapid.json"
        self.key.write_text("private stable key")
        self.config.write_bytes(json_bytes({"theme": "nord", "remote": {"relay_node": "old-relay"}}))

    def test_fresh_rolls_back_bad_route_and_healthy_rerun_creates_no_snapshot(self):
        grant = self.data["backend"]["grants"][0]
        del grant["project"]
        shadow = self.home / "other-bin"
        shadow.mkdir()
        other = shadow / "niles"
        other.touch(mode=0o700)
        with patch.dict(os.environ, PATH=f"{shadow}{os.pathsep}{os.environ['PATH']}"):
            with self.assertRaisesRegex(SetupError, "first on the shell PATH"):
                self.apply()
        with contextlib.redirect_stdout(io.StringIO()) as stdout:
            remote_setup.preview(self.plan(), self.home, self.state)
        self.assertIn("Proposed read grant '123' on all registered projects", stdout.getvalue())
        for invalid in (None, "", "  "):
            grant["project"] = invalid
            with self.assertRaisesRegex(SetupError, "grant project"):
                self.plan()
        del grant["project"]
        self.bad_route = "another"
        with self.assertRaisesRegex(SetupError, "previous deployment was restored"):
            self.apply()
        self.assertFalse(self.config.exists())
        self.assertFalse(self.shell.is_symlink())
        self.assertFalse(self.running)
        self.bad_route = None
        self.apply()
        self.assertEqual(len(self.running), 2)
        self.assertEqual(Path(shutil.which("niles")).resolve(), self.running["dev.niles.remote"])
        manifest = json.loads(self.http(self.data["origin"] + "/hosts.json")[2])
        self.assertEqual(manifest["issuer"], self.data["issuer"])
        self.assertNotIn("issuer", manifest["hosts"][0])
        remote = json.loads(self.config.read_bytes())["remote"]
        self.assertEqual(remote["web"]["resource"], "https://relay.example.test/h/relay/api")
        self.assertEqual(remote["issuers"][self.data["issuer"]], [grant])
        before = (self.transitions.copy(), sorted(self.state.rglob("*")), self.config.stat().st_mtime_ns)
        self.apply()
        self.assertEqual(before, (self.transitions, sorted(self.state.rglob("*")), self.config.stat().st_mtime_ns))
        self.data["version"] = "1.17.0"
        self.apply()
        backup = self.state / "backups" / self.deploy.last.read_text()
        self.assertEqual((backup / "remote-binary").read_text(), "1.16.0")
        service = services.Service("remote", self.data["backend"], self.home, self.state)
        service.stop()
        service.start()
        self.assertEqual(self.shell.resolve(), self.running["dev.niles.remote"])
        self.assertEqual(self.shell.read_text(), "1.17.0")
        self.assertEqual(other.read_bytes(), b"")
        self.start_failure = SetupError("fixture failed upgrade after switching the shared link")
        self.data["version"] = "1.18.1"
        with self.assertRaisesRegex(SetupError, "previous deployment was restored"):
            self.apply()
        self.assertEqual(self.shell.resolve(), self.running["dev.niles.remote"])
        self.assertEqual(self.shell.read_text(), "1.17.0")
        with self.deploy.lock():
            for path in (self.shell, self.state / "Caddyfile"):
                original = path.rename(path.with_suffix(".original"))
                path.symlink_to(other)
                with self.assertRaisesRegex(SetupError, "changed after activation"):
                    self.deploy.rollback(backup)
                original.replace(path)
            self.deploy.rollback(backup)
        self.assertEqual(self.shell.resolve(), self.running["dev.niles.remote"])
        self.assertEqual(self.shell.read_text(), "1.16.0")

    def test_failed_start_and_interruption_restore_legacy_before_retrying(self):
        self.legacy()
        original = self.config.read_bytes()
        running = self.running.copy()
        self.bad_issuer = True
        with self.assertRaisesRegex(SetupError, "issuer discovery returned HTTP 503"):
            self.apply()
        self.assertFalse(self.transitions)
        self.assertFalse(self.deploy.pending.exists())
        self.bad_issuer = False
        self.start_failure = SetupError("fixture failed start after stopping old services")
        with self.assertRaisesRegex(SetupError, "previous deployment was restored"):
            self.apply()
        self.assertEqual(self.config.read_bytes(), original)
        self.assertEqual(self.running, running)
        self.assertTrue((self.subscriptions / "legacy").exists())
        self.start_failure = Interrupted()
        with self.assertRaises(Interrupted):
            self.apply()
        self.assertTrue(self.deploy.pending.exists())
        self.assertEqual(self.running, {})
        self.assertFalse(self.subscriptions.exists())
        self.apply()
        self.assertEqual(self.running, running)
        self.assertEqual(self.config.read_bytes(), original)
        self.assertTrue((self.subscriptions / "legacy").exists())
        self.apply()
        self.assertNotIn("relay_node", json.loads(self.config.read_bytes())["remote"])
        self.assertEqual(json.loads(self.config.read_bytes())["theme"], "nord")
        self.assertEqual(self.key.read_text(), "private stable key")
        backups = list((self.state / "backups").glob("*/caddy-web/index.html"))
        self.assertTrue(backups and all(path.read_text() == "previous shell" for path in backups))
        self.assertEqual(self.serve_status["Web"]["relay.example.test:443"]["Handlers"]["/unrelated"],
                         {"Path": "/unrelated"})
        definition = self.service_dir / "dev.niles.remote.plist"
        plist = plistlib.loads(definition.read_bytes())
        self.assertEqual(plist["EnvironmentVariables"]["KEEP"], "existing")
        self.assertNotIn("private-client-secret", (self.state / "Caddyfile").read_text())
        previous = self.data["backend"]["previous_binary"]
        plist["ProgramArguments"][0] = previous
        definition.write_bytes(plistlib.dumps(plist))
        self.running["dev.niles.remote"] = Path(previous)
        self.apply()
        self.assertEqual(self.shell.resolve(), self.running["dev.niles.remote"])

    def test_enrollment_waits_for_new_backend_and_keeps_original_route(self):
        self.apply()
        self.data.pop("backend")
        self.data["hosts"].append(
            {"id": "desktop", "name": "Desktop", "client_id": "desktop-client", "bind": "100.64.0.3"}
        )
        previous = (self.state / "Caddyfile").read_bytes()
        count = len(self.transitions)
        with self.assertRaisesRegex(SetupError, "backend desktop from relay"):
            self.apply(enroll=True)
        self.assertEqual(len(self.transitions), count)
        self.assertEqual((self.state / "Caddyfile").read_bytes(), previous)
        relay_plan = self.data.copy()
        secret = self.home / "desktop-secret"
        secret.write_text("private-desktop-secret\n")
        secret.chmod(0o600)
        self.data = {key: value for key, value in relay_plan.items() if key != "relay"}
        self.data["backend"] = {"id": "desktop", "grants": [], "service": "dev.niles.desktop",
                                "secret_file": str(secret), "secret_env": "NILES_PWA_CLIENT_SECRET"}
        second_home = self.home / "desktop"
        second = deployment.Deployment(second_home / "private", second_home)
        with patch.dict(os.environ, PATH=f"{second.state / 'bin'}{os.pathsep}{os.environ['PATH']}"), second.lock():
            second.apply(self.plan(), self.legacy_tool)
        self.assertEqual(json.loads((second_home / ".niles/config.yaml").read_bytes())["remote"]["web"]["resource"],
                         "https://relay.example.test/h/desktop/api")
        self.data = relay_plan
        count = len(self.transitions)
        self.apply(enroll=True)
        self.assertIn(b"reverse_proxy 100.64.0.2:8765", (self.state / "Caddyfile").read_bytes())
        self.assertIn(b"reverse_proxy 100.64.0.3:8765", (self.state / "Caddyfile").read_bytes())
        self.assertEqual(self.transitions[count:], [("stop", "dev.niles.caddy"), ("start", "dev.niles.caddy")])
        self.apply(enroll=True)
        self.assertEqual(len(self.transitions), count + 2)
        with contextlib.redirect_stdout(io.StringIO()) as stdout:
            self.assertEqual(remote_setup.diagnose(self.plan(), self.home, self.state), 0)
        self.assertIn("UNTESTED backend release for relay", stdout.getvalue())
        source = response(200, b'{"api_version":1,"projects":[]}', X_Niles_Route="relay")
        denied = response(401, WWW_Authenticate='Bearer error="invalid_token"', X_Niles_Route="desktop")
        plan = self.plan()
        with (
            patch.object(remote_setup, "request", side_effect=[source, denied]) as request,
            patch.object(remote_setup.getpass, "getpass", return_value="scratch-access-token"),
            patch.object(sys.stdin, "isatty", return_value=True),
            patch.object(sys.stderr, "isatty", return_value=True),
            contextlib.redirect_stdout(io.StringIO()) as output,
        ):
            remote_setup.isolation(plan, "relay", "desktop")
        self.assertEqual([call.args[0] for call in request.call_args_list],
                         [plan.resource(host) + "/projects" for host in ("relay", "desktop")])
        self.assertNotIn("scratch-access-token", output.getvalue())
        self.data["hosts"].pop(0)
        with self.assertRaisesRegex(SetupError, "preserve every existing host"):
            self.apply(enroll=True)
        self.assertEqual(len(self.transitions), count + 2)

    def test_service_relay_applies_and_diagnoses_with_a_peer_offline(self):
        self.data["exchange"] = self.data["tsidp"] = False
        del self.data["issuer"]
        del self.data["backend"]["secret_env"], self.data["backend"]["secret_file"]
        self.data["hosts"][0]["issuer"] = "https://relay-login.example.test"
        self.data["hosts"].append({"id": "desktop", "name": "Desktop", "bind": "100.64.0.3",
                                   "client_id": "desktop", "issuer": "https://desktop-login.example.test",
                                   "token_origin": "https://desktop-token.example.test"})
        self.data["relay"].update(tailscale_service="svc:relay", tailscale_socket=str(self.state / "relay.sock"))
        root = {"Handlers": {"/": {"Proxy": "http://127.0.0.1:8080"}}}
        self.serve_status = {"Services": {"svc:relay": {"TCP": {"443": {"HTTPS": True}}, "Web": {"relay.example.test:443": root}}}}
        self.apply()
        manifest = json.loads(self.http("http://127.0.0.1:8080/hosts.json")[2])
        self.assertNotIn("issuer", manifest)
        self.assertEqual({host["id"]: host["issuer"] for host in manifest["hosts"]},
                         {"relay": "https://relay-login.example.test", "desktop": "https://desktop-login.example.test"})
        self.assertIn(self.data["hosts"][0]["issuer"], json.loads(self.config.read_bytes())["remote"]["issuers"])
        config = (self.state / "Caddyfile").read_text()
        self.assertIn("https://desktop-login.example.test https://desktop-token.example.test", config)
        self.assertIn("reverse_proxy 100.64.0.3:8765", config)
        with contextlib.redirect_stdout(io.StringIO()) as stdout, contextlib.redirect_stderr(io.StringIO()):
            result = remote_setup.diagnose(self.plan(), self.home, self.state)
        self.assertEqual(result, 0)
        self.assertIn("UNAVAILABLE issuer https://desktop-login.example.test", stdout.getvalue())
        self.assertIn("UNAVAILABLE local relay route desktop", stdout.getvalue())
        self.bad_route = "another"
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()) as stderr:
            result = remote_setup.diagnose(self.plan(), self.home, self.state)
        self.assertEqual(result, 1)
        self.assertIn("proxy route does not match", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
