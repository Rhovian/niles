"""Offline native service and private client handoff fixtures."""

from contextlib import redirect_stdout
import io
import os
from pathlib import Path
import plistlib
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import native
import readiness

save_secret = runpy.run_path(str(Path(__file__).with_name("save-secret.py")))["save_secret"]


class SetupTest(unittest.TestCase):
    def test_native_rerun_keeps_service_and_state(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp) / "Relay & Work"
            home.mkdir()
            state = home / ".niles/tsidp/state"
            log = state.parent / "service.log"
            origin = "https://idp.fixture.ts.net"
            issuer_log = f"INFO tsidp server started server_url={origin}\n"
            login_prefix = "To start this tsnet server, restart with TS_AUTHKEY set, or go to: "
            current_url = "https://login.tailscale.com/a/fixture-current"
            terminal = io.StringIO()
            output = io.StringIO()
            def progress(_seconds):
                with log.open("a") as file:
                    file.write(next(events))

            events = iter([
                f"new {login_prefix}{current_url}\n",
                issuer_log,
                "",
            ])
            discovery = 200, f'{{"issuer":"{origin}"}}'.encode()
            denied = 403, b'{"error_description":"application capability not granted"}'
            with (
                patch.object(Path, "home", return_value=home),
                patch("platform.system", return_value="Darwin"),
                patch.object(native, "install_binary"),
                patch("subprocess.run", side_effect=[
                    subprocess.CompletedProcess([], code) for code in (0, 113, 0, 0, 0)
                ]) as service,
                patch.dict(os.environ),
                patch.object(sys, "argv", ["native.py", "idp"]),
                patch.object(native, "open", create=True) as tty,
                patch.object(readiness.time, "sleep", side_effect=progress),
                patch.object(readiness, "get_https", side_effect=[
                    readiness.PendingHTTPS(readiness.TLS_PENDING), discovery, denied,
                    discovery, (200, b""),
                ]) as probe,
                redirect_stdout(output),
            ):
                os.environ.pop("NILES_AGENT_DIR", None)
                tty.return_value.__enter__.return_value = terminal
                state.mkdir(parents=True)
                state.chmod(0o700)
                log.parent.chmod(0o700)
                log.write_text(f"old {login_prefix}https://login.tailscale.com/a/fixture-stale\n")
                self.assertEqual(native.main(), 2)
                (state / "identity").write_bytes(b"fixture")
                self.assertEqual(native.main(), 0)
                with self.assertRaisesRegex(ValueError, "configuration differs"):
                    native.install("other")
            self.assertEqual(terminal.getvalue().count(current_url), 1)
            self.assertNotIn("fixture-stale", terminal.getvalue())
            self.assertNotIn(current_url, output.getvalue())
            position = output.getvalue().index
            self.assertLess(position("TLS handshake pending"), position("Admin capability denied"))
            self.assertLess(position("Admin capability denied"), position("Admin UI ready"))
            self.assertEqual([args[1] for args, _ in probe.call_args_list], [
                readiness.DISCOVERY, readiness.DISCOVERY, "/", readiness.DISCOVERY, "/",
            ])
            plist = home / "Library/LaunchAgents/dev.niles.tsidp.plist"
            data = plistlib.loads(plist.read_bytes())
            self.assertEqual(data["ProgramArguments"][1:6], ["-hostname", "idp", "-dir", str(state), "-enable-sts"])
            self.assertIn("-funnel=false", data["ProgramArguments"])
            self.assertIn("-debug-all-requests=false", data["ProgramArguments"])
            self.assertEqual(state.stat().st_mode & 0o777, 0o700)
            self.assertEqual((state / "identity").read_bytes(), b"fixture")
            self.assertEqual(len([args for args, _ in service.call_args_list if "bootstrap" in args[0]]), 1)

    def test_backend_secret_handoff_is_private_and_idempotent(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(Path, "home", return_value=Path(temp)):
            client_id, fixture = "a" * 32, "b" * 64
            with patch("builtins.open"), patch("getpass.getpass", return_value=fixture) as prompt:
                with patch("sys.stdout", new_callable=io.StringIO) as output:
                    save_secret(client_id)
                    save_secret(client_id)
                prompt.assert_called_once()
            path = Path(temp) / ".niles/tsidp-clients" / (client_id + ".secret")
            self.assertEqual(output.getvalue().splitlines(), [str(path), str(path)])
            self.assertEqual(path.read_text(), fixture + "\n")
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            os.chmod(path, 0o644)
            with self.assertRaisesRegex(ValueError, "private file"):
                save_secret(client_id)


if __name__ == "__main__":
    unittest.main()
