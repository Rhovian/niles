"""Install or resume a pinned native tsidp user service on the relay."""

import argparse
import hashlib
import io
import os
from pathlib import Path
import platform
import plistlib
import re
import subprocess
import sys
import tarfile
from tempfile import NamedTemporaryFile
from urllib.request import urlopen

from readiness import check_https, file_log, journal_log, wait_for_issuer

VERSION = "0.0.21"
LABEL = "dev.niles.tsidp"
SERVICE_ENVIRONMENT = {"TAILSCALE_USE_WIP_CODE": "1", "TS_AUTHKEY": "", "TS_AUTH_KEY": ""}
# https://github.com/tailscale/tsidp/releases/tag/v0.0.21
CHECKSUMS = {
    "darwin_amd64": "1612e82da1e3a893adec4c63789077143d9249fdca0b0ee469adf361b7aa7c6d",
    "darwin_arm64": "649677537bb2f86b0f8e0ddf02a788807d6604313b04d419f77a40d50f7ef913",
    "linux_amd64": "a21f35eb377aec2a9a5cd7be5a63aa19ebbbcc71c4da4b89c945b87716faf23a",
    "linux_arm64": "d14d9851b3ea9872bdb20c1825356cbd6ba3c6c96d5de269801ee9dde44e0cbb",
}


def private_dir(path):
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = path.lstat()
    if path.is_symlink() or not path.is_dir() or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError(f"{path} must be a private directory owned by this user")


def publish(path, data, mode):
    # Publish complete files without overwriting existing service configuration.
    with NamedTemporaryFile(dir=path.parent) as staged:
        os.fchmod(staged.fileno(), mode)
        staged.write(data)
        staged.flush()
        try:
            os.link(staged.name, path)
        except FileExistsError:
            if path.is_symlink() or path.read_bytes() != data:
                raise ValueError(f"existing configuration differs: {path}") from None


def install_binary(binary):
    if not binary.exists():
        arch = {"arm64": "arm64", "aarch64": "arm64", "x86_64": "amd64"}.get(
            platform.machine()
        )
        target = f"{platform.system().lower()}_{arch}"
        if target not in CHECKSUMS:
            raise ValueError(f"no pinned tsidp release binary for {target}")
        name = f"tsidp_{VERSION}_{target}.tar.gz"
        with urlopen(
            f"https://github.com/tailscale/tsidp/releases/download/v{VERSION}/{name}",
            timeout=60,
        ) as response:
            archive = response.read()
        if hashlib.sha256(archive).hexdigest() != CHECKSUMS[target]:
            raise ValueError(f"checksum mismatch for {name}")
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
            publish(binary, tar.extractfile("tsidp").read(), 0o700)
    if binary.is_symlink() or subprocess.check_output(
        [binary, "-version"], text=True
    ).strip() != VERSION:
        raise ValueError(f"expected tsidp {VERSION} at {binary}")


def launch_agent(home, args, log):
    plist = home / "Library/LaunchAgents" / f"{LABEL}.plist"
    plist.parent.mkdir(parents=True, exist_ok=True)
    publish(plist, plistlib.dumps({
        "Label": LABEL,
        "ProgramArguments": args,
        "EnvironmentVariables": SERVICE_ENVIRONMENT,
        "RunAtLoad": True,
        "KeepAlive": True,
        "StandardOutPath": str(log),
        "StandardErrorPath": str(log),
        "Umask": 0o077,
    }), 0o600)
    subprocess.run(["plutil", "-lint", "--", plist], check=True)
    domain = f"gui/{os.getuid()}"
    loaded = subprocess.run(
        ["launchctl", "print", f"{domain}/{LABEL}"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    offset = 0
    if loaded.returncode == 113:
        try:
            offset = log.stat().st_size
        except FileNotFoundError:
            pass
        subprocess.run(["launchctl", "bootstrap", domain, plist], check=True)
    elif loaded.returncode != 0:
        raise ValueError(f"launchctl print failed ({loaded.returncode}); check the relay's GUI login")
    return lambda: file_log(log, offset)


def systemd_user(home, args, _log):
    unit = f"{LABEL}.service"
    directory = Path(os.environ.get("XDG_CONFIG_HOME") or home / ".config")
    path = directory / "systemd/user" / unit
    path.parent.mkdir(parents=True, exist_ok=True)
    # systemd.syntax quoting plus systemd.service ExecStart specifier escaping.
    command = " ".join(
        '"' + arg.replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%").replace("$", "$$") + '"'
        for arg in args
    )
    environment = " ".join(f"{key}={value}" for key, value in SERVICE_ENVIRONMENT.items())
    publish(path, f"""[Service]
Environment={environment}
UMask=0077
ExecStart={command}
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
""".encode(), 0o600)
    subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
    subprocess.run(["systemctl", "--user", "enable", "--now", unit], check=True)
    return lambda: journal_log(unit)


def install(hostname):
    if not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?", hostname):
        raise ValueError("issuer hostname must be one lowercase DNS label")
    service = {"Darwin": launch_agent, "Linux": systemd_user}.get(platform.system())
    if service is None:
        raise ValueError("native setup supports macOS and Linux user services")
    home = Path.home()
    root = home / ".niles/tsidp"
    private_dir(root)
    state = root / "state"
    private_dir(state)
    publish(root / "hostname", f"{hostname}\n".encode(), 0o600)
    binary = root / f"tsidp-{VERSION}"
    install_binary(binary)
    # v0.0.21 takes flag defaults from the environment. Keep the service on a
    # dedicated tailnet node with interactive enrollment and no request dumps.
    args = [
        str(binary), "-hostname", hostname, "-dir", str(state), "-enable-sts",
        "-use-local-tailscaled=false", "-funnel=false", "-local-port=-1", "-port=443",
        "-debug-all-requests=false", "-authkey-file=", "-login-server=", "-advertise-tags=", "-log=info",
    ]
    return service(home, args, root / "service.log")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("hostname", nargs="?", help="native issuer node hostname")
    mode.add_argument("--check", metavar="ISSUER", help="retry just HTTPS and admin checks from a tailnet device")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        if args.check:
            return check_https(args.check)
        if os.getuid() == 0:
            raise ValueError("run as the relay service user")
        if os.environ.get("NILES_AGENT_DIR"):
            raise ValueError("run native enrollment in the operator's private terminal outside the Niles worker")
        try:
            terminal = open("/dev/tty", "w", encoding="utf-8")
        except OSError:
            raise ValueError("native enrollment requires the operator's private terminal") from None
        with terminal as operator:
            return check_https(wait_for_issuer(install(args.hostname), operator))
    except KeyboardInterrupt:
        print("\nReadiness check interrupted. Rerun to resume; existing issuer state is preserved.", file=sys.stderr)
        return 130
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
