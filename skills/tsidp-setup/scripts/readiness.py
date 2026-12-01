"""Wait for tsidp v0.0.21's private enrollment and verified HTTPS endpoints."""

import http.client
import json
import re
import socket
import ssl
import subprocess
import time
from urllib.parse import urlsplit

START = "tsnet running state path "
LOGIN = re.compile(r"To start this tsnet server, .* go to: (https://[A-Za-z0-9./?=&_%+-]+)$")
ISSUER = re.compile(r"tsidp server started server_url=(https://[a-z0-9.-]+\.ts\.net)$")
DISCOVERY = "/.well-known/openid-configuration"
ADMIN_DENIALS = ("application capability not granted", "application capability not found")
TLS_PENDING = "TLS handshake pending. Retrying verified HTTPS while the certificate provisions."


def file_log(path, offset):
    try:
        with path.open("rb") as log:
            log.seek(offset)
            return log.read().decode("utf-8", "replace").splitlines()
    except FileNotFoundError:
        return []


def journal_log(unit):
    # journalctl(1)'s field matches select the current systemd service invocation.
    invocation = subprocess.check_output(
        ["systemctl", "--user", "show", "--property=InvocationID", "--value", unit],
        text=True, timeout=10,
    ).strip()
    if not invocation or invocation == "0" * 32:
        return []
    return subprocess.check_output(
        ["journalctl", "--user", "--no-pager", "--output=cat",
         f"_SYSTEMD_INVOCATION_ID={invocation}"],
        text=True, errors="replace", timeout=10,
    ).splitlines()


def enrollment_event(lines):
    # The versioned tsnet AuthLoop logs the current URL every five seconds while
    # in NeedsLogin. v0.0.21 exposes no external status API for its tsnet node.
    # https://github.com/tailscale/tailscale/blob/v1.104.6/tsnet/tsnet.go#L1163-L1200
    event = ("starting", "")
    for line in lines:
        if START in line:
            event = ("starting", "")
        elif match := LOGIN.search(line):
            event = ("login", line, match[1])
        elif "AuthLoop: state is NeedsMachineAuth;" in line:
            event = ("approval", "")
        elif "AuthLoop: state is " in line and event[0] != "issuer":
            event = ("starting", "")
        elif match := ISSUER.search(line):
            event = ("issuer", match[1])
        elif "ERROR failed to listen" in line:
            if "enable MagicDNS" in line or "enable HTTPS" in line:
                event = ("error", "Enable MagicDNS and HTTPS in Tailscale, then rerun.")
            else:
                event = ("error", "tsidp could not start its HTTPS listener. Check the private service log.")
        elif "ERROR failed to start tsnet server" in line or "ERROR could not load funnel clients" in line:
            event = ("error", "tsidp failed to start. Check the private service log.")
    return event


def wait_for_issuer(read_log, terminal):
    print("Waiting for tsidp enrollment and startup.", flush=True)
    initial = enrollment_event(read_log())
    shown = None
    previous_phase = None
    deadline = time.monotonic() + 90
    event = initial
    while True:
        phase = event[0]
        if phase == "issuer":
            return event[1]
        if phase == "error":
            raise ValueError(event[1])
        if phase == "login" and event != initial and event[2] != shown:
            # Never surface a cached login URL from a prior run. Wait for tsnet
            # to re-emit the outstanding URL, and show it only on the operator TTY.
            shown = event[2]
            print(f"Open this Tailscale device login URL: {shown}", file=terminal, flush=True)
            print("Waiting for device login. Approve the device if Tailscale requests it.", flush=True)
        if phase == "approval" and phase != previous_phase:
            print("Waiting for device approval in the Tailscale admin console.", flush=True)
        if phase == "starting" and previous_phase in ("login", "approval"):
            deadline = time.monotonic() + 90
        if phase == "starting" and time.monotonic() >= deadline:
            raise ValueError("tsidp startup did not report enrollment or an issuer. Check the private service log.")
        if phase == "login" and shown is None and time.monotonic() >= deadline:
            raise ValueError("tsidp did not emit a current enrollment URL. Check the private service log.")
        previous_phase = phase
        time.sleep(1)
        event = enrollment_event(read_log())


class PendingHTTPS(Exception):
    """A reachability or TLS handshake failure that can clear during setup."""


def get_https(host, path, context):
    # Python's HTTPSConnection.connect combines TCP and TLS. Open them in two
    # steps so a handshake timeout during first issuance differs from a TCP timeout.
    # https://docs.python.org/3.15/library/http.client.html#http.client.HTTPSConnection
    try:
        tcp = socket.create_connection((host, 443), timeout=8)
    except OSError as error:
        raise PendingHTTPS("Waiting for HTTPS reachability. Check MagicDNS and issuer TCP 443 policy.") from error
    with tcp:
        try:
            wire = context.wrap_socket(tcp, server_hostname=host)
        except ssl.SSLCertVerificationError as error:
            raise ValueError("Issuer TLS verification failed. Check the issuer hostname and trust chain.") from error
        except (TimeoutError, ssl.SSLEOFError) as error:
            raise PendingHTTPS(TLS_PENDING) from error
        except ssl.SSLError as error:
            if error.reason == "TLSV1_ALERT_INTERNAL_ERROR":
                raise PendingHTTPS(TLS_PENDING) from error
            raise ValueError("Issuer TLS handshake failed. Check the private tsidp service log.") from error
        with wire:
            connection = http.client.HTTPConnection(host)
            connection.sock = wire
            try:
                connection.request("GET", path, headers={"Accept": "application/json", "Connection": "close"})
                with connection.getresponse() as response:
                    body = response.read(65536) if path == DISCOVERY or response.status == 403 else b""
                    return response.status, body
            except (OSError, http.client.HTTPException) as error:
                raise ValueError("Issuer TLS succeeded but no complete HTTP response arrived. Rerun the check.") from error


def json_field(body, field):
    try:
        value = json.loads(body)
    except ValueError:
        return None
    return value.get(field) if isinstance(value, dict) else None


def check_https(issuer):
    host = urlsplit(issuer).hostname
    if not host or not re.fullmatch(r"[a-z0-9.-]+\.ts\.net", host) or issuer != f"https://{host}":
        raise ValueError("expected the native tsidp HTTPS issuer URL on port 443")
    print(f"Issuer: {issuer}", flush=True)
    context = ssl.create_default_context()
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    deadline = time.monotonic() + 90
    previous = None
    while True:
        try:
            status, discovery = get_https(host, DISCOVERY, context)
            if status != 200 or json_field(discovery, "issuer") != issuer:
                raise ValueError("Verified HTTPS discovery did not return the expected issuer.")
            status, body = get_https(host, "/", context)
            break
        except PendingHTTPS as pending:
            if str(pending) != previous:
                print(pending, flush=True)
                previous = str(pending)
            if time.monotonic() >= deadline:
                raise ValueError(
                    f"HTTPS readiness timed out. Check issuer policy and certificate status, then rerun. "
                    f"From a tailnet device you can rerun just this check with native.py --check {issuer}."
                ) from None
            time.sleep(2)
    print("Verified HTTPS discovery.", flush=True)
    if status == 403 and json_field(body, "error_description") in ADMIN_DENIALS:
        print("Admin capability denied on this device (HTTP 403). Apply the admin grant or check from the operator's user-owned tailnet device.", flush=True)
        return 2
    if status != 200:
        raise ValueError(f"Unexpected issuer admin response (HTTP {status}).")
    print(f"Admin UI ready on this device: {issuer}/", flush=True)
    return 0
