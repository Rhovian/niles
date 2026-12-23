#!/usr/bin/env python3
"""Stage, apply and diagnose a release deployment from an operator-reviewed plan."""

import argparse
import getpass
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from deployment import Deployment, check_named, check_serve, explain
from services import Service
from setup_common import (
    Plan, SetupError, absolute, binary_version, denied, issuer_checks, proxy_checks, request, require, run,
)


def preview(plan, home, state):
    print(f"Proposed Niles and PWA release {plan.version}")
    print(f'PWA redirect URI {plan.origin}/; exchange {"on each host" if plan.exchange else "in browser"}')
    for host_id, host in plan.hosts.items():
        print(f"{host['name']}: {plan.resource(host_id)} -> {plan.upstream(host_id)}; issuer {host['issuer']}; client {host['client_id']}")
    for role, settings in (("remote", plan.backend), ("caddy", plan.relay)):
        if settings is None:
            continue
        service = Service(role, settings, home, state)
        loaded, program = service.status()
        print(f"{service.name}: {'loaded' if loaded else 'stopped or absent'}, definition {service.file}")
        if program is not None:
            # Print only release identity lines, since some service commands also log environment.
            version = run(program, "--version", timeout=10).decode().splitlines()[0]
            print(f"  Running {program}: {version}")
    if plan.backend is not None:
        print(f"Shell executable {Deployment(state, home).shell}")
        print(f"Backend config {home / '.niles/config.yaml'}")
        for grant in plan.backend["grants"]:
            scope = repr(grant["project"]) if "project" in grant else "all registered projects"
            print(f"  Proposed {grant['access']} grant {grant['subject']!r} on {scope}")
    if plan.relay is not None:
        print(f"Dedicated Caddyfile {state / 'Caddyfile'}; {plan.service or 'Serve'} root forwards to {plan.local_relay()}")


def diagnose(plan, home, state):
    checks = list(issuer_checks(plan))
    if plan.relay is not None:
        checks.append(("Serve HTTPS root", lambda: check_serve(plan), False))
    if plan.backend is not None:
        def local_version():
            service = Service("remote", plan.backend, home, state)
            _, binary = service.status()
            require(binary is not None, "backend service is stopped; inspect its local service log")
            print(binary_version(binary, plan.version))
            deployment = Deployment(state, home)
            deployment.check_shell_path()
            shell = deployment.shell
            require(shell.exists() and shell.samefile(binary),
                    "shell and service differ; check PATH and reapply the plan")
        checks.append(("running local backend release", local_version, False))
    for host_id in plan.hosts:
        if plan.relay is not None or (plan.backend is not None and plan.backend["id"] == host_id):
            checks.append((f"direct backend {host_id or 'direct'} (missing bearer)",
                           lambda host_id=host_id: denied(f"http://{plan.upstream(host_id)}/api/projects"), plan.peer(host_id)))
        if plan.backend is None or plan.backend["id"] != host_id:
            print(f"UNTESTED backend release for {host_id or 'direct'}; run diagnose on that host")
    checks.extend(proxy_checks(plan))
    failed = False
    for label, check, peer in checks:
        try:
            check_named(label, check, peer=peer)
        except SetupError as error:
            print(f"FAIL {error}", file=sys.stderr)
            failed = True
    if plan.service:
        print("UNTESTED shared ingress from the phone; verify Service host approval and the HTTPS URL")
    print("UNTESTED browser sign-in, project list, transcript, refresh and cross-host token isolation")
    return int(failed)


def isolation(plan, source, destination):
    require(source in plan.hosts and destination in plan.hosts and source != destination,
            "choose two distinct configured host IDs")
    require(sys.stdin.isatty() and sys.stderr.isatty(), "use an interactive terminal for the hidden token prompt")
    token = getpass.getpass(f"Short-lived access token for {source} (hidden): ")
    require(token and token.isascii() and not any(char.isspace() for char in token), "invalid bearer input")
    headers = {"Authorization": f"Bearer {token}"}
    status, route, body = request(plan.resource(source) + "/projects", headers=headers)
    require(status == 200 and route.get("X-Niles-Route") == source and json.loads(body).get("api_version") == 1,
            f"source did not accept the token with API version 1 (HTTP {status}); check credentials and route")
    status, route, _ = request(plan.resource(destination) + "/projects", headers=headers)
    require(status == 401 and route.get("X-Niles-Route") == destination
            and route.get("WWW-Authenticate") == 'Bearer error="invalid_token"',
            f"destination did not reject the source token as invalid (HTTP {status}); check issuer and audience")
    print(f"OK {source} accepts its own token; {destination} rejects it")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir", type=absolute, default=Path.home() / ".niles/remote-setup")
    parser.add_argument("--tool", type=absolute, help="override the staged Niles for prepare-config on older releases")
    subs = parser.add_subparsers(dest="command", required=True)
    for command in ("preview", "stage", "apply", "enroll", "diagnose", "isolation"):
        subs.add_parser(command).add_argument("plan", type=Path)
    subs.choices["isolation"].add_argument("source")
    subs.choices["isolation"].add_argument("destination")
    subs.add_parser("recover")
    subs.add_parser("rollback").add_argument("backup", type=absolute)
    args = parser.parse_args()
    home = Path.home()
    deployment = Deployment(args.state_dir, home)
    if args.command == "rollback":
        require(os.geteuid() != 0, "run as the logged-in service user")
        with deployment.lock():
            deployment.rollback(args.backup)
        return 0
    if args.command == "recover":
        if not deployment.pending.exists():
            print("No interrupted deployment to recover")
            return 0
        with deployment.lock():
            deployment.restore()
        return 0
    plan = Plan(args.plan)
    if args.command == "preview":
        preview(plan, home, args.state_dir)
    elif args.command == "diagnose":
        return diagnose(plan, home, args.state_dir)
    elif args.command == "isolation":
        isolation(plan, args.source, args.destination)
    else:
        require(os.geteuid() != 0, "run as the logged-in service user")
        with deployment.lock():
            if args.command == "stage":
                require(not deployment.pending.exists(), "recover the interrupted deployment before staging")
                with tempfile.TemporaryDirectory(dir=args.state_dir) as work:
                    deployment.prepare(plan, args.tool, Path(work))
                print("Release and configuration validated. Running services left in place.")
            else:
                deployment.apply(plan, args.tool, enroll=args.command == "enroll")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (SetupError, OSError, ValueError, TypeError, AttributeError, KeyError, subprocess.SubprocessError) as error:
        print(f"remote setup: {explain(error)}", file=sys.stderr)
        sys.exit(1)
