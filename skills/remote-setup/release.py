"""Published release artifacts and the dedicated relay proxy configuration."""

import tarfile
import tempfile
from pathlib import Path

from setup_common import binary_version, require, run


def stage_release(state, plan):
    release = state / "releases" / plan.version
    release.mkdir(parents=True, exist_ok=True)
    binary = release / "backend/bin/niles"
    web = release / "web"
    if plan.backend is not None and not binary.exists():
        with tempfile.TemporaryDirectory(dir=release) as work:
            artifact = Path(work) / "backend"
            # Cargo's install command provides version resolution and locking.
            run("cargo", "install", "niles", "--locked", "--version", f"={plan.version}",
                "--features", "remote", "--root", artifact)
            binary_version(artifact / "bin/niles", plan.version)
            artifact.rename(release / "backend")
            print(f"Staged Niles {plan.version} with remote support")
    if plan.backend is not None:
        binary_version(binary, plan.version)
        # `niles update` uses this marker to keep the staged Cargo root pinned.
        marker = binary.parent.parent / ".niles-remote-setup"
        if not marker.exists():
            marker.touch()
    if plan.relay is not None and not web.exists():
        with tempfile.TemporaryDirectory(dir=release) as work:
            archive = Path(work) / "niles-web.tar.gz"
            # web-release.yml publishes a gzip tar of the Vite dist directory at the tag.
            run("curl", "--fail", "--silent", "--show-error", "--location", "--proto", "=https",
                "--proto-redir", "=https", "--max-time", "120", "--output", archive,
                f"https://github.com/Rhovian/niles/releases/download/v{plan.version}/niles-web.tar.gz")
            assets = Path(work) / "web"
            assets.mkdir()
            with tarfile.open(archive, "r:gz") as source:
                for member in source.getmembers():
                    relative = Path(member.name)
                    require(not relative.is_absolute() and ".." not in relative.parts
                            and (member.isdir() or member.isfile()), "unsafe entry in the web release")
                # Python 3.12 tarfile extractall(data) enforces destination containment.
                source.extractall(assets, filter="data")
            require((assets / "index.html").is_file(), "web release is missing index.html at its root")
            require(not any((assets / name).exists() for name in ("hosts.json", "niles-release.json")),
                    "web release contains deployment-specific metadata")
            assets.rename(web)
            print(f"Staged published PWA {plan.version}")
    return binary, web


def caddyfile(plan, web, origins):
    def quote(path):
        require(not any(char in str(path) for char in '"\\{}\n\r'), "Caddy asset path contains a reserved character")
        return f'"{path}"'

    routes = []
    for host_id in plan.hosts:
        matcher = f"handle_path /h/{host_id}/*" if host_id else "handle /api/*"
        routes.append(f"""    {matcher} {{
        header X-Niles-Route "{host_id or 'direct'}"
        reverse_proxy {plan.upstream(host_id)}
    }}""")
    host_routes = "\n".join(routes)
    return f"""{{
    admin off
    auto_https off
}}
http://:{plan.relay['port']} {{
    bind 127.0.0.1
{host_routes}
    @unknown path /api /api/* /h /h/*
    handle @unknown {{
        respond 404
    }}
    handle {{
        root * {quote(web)}
        @metadata path /hosts.json /niles-release.json
        header @metadata Cache-Control no-store
        header Content-Security-Policy "connect-src 'self' {' '.join(origins)}"
        file_server
    }}
}}
""".encode()
