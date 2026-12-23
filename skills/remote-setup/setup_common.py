"""Plan parsing and the read-only checks shared by apply and diagnose."""

import hashlib
import ipaddress
import json
import re
import socket
import ssl
import subprocess
from http.client import HTTPException
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


class SetupError(Exception):
    pass


class Unavailable(SetupError):
    pass


def require(condition, message):
    if not condition:
        raise SetupError(message)


def absolute(value):
    path = Path(value)
    require(path.is_absolute() and ".." not in path.parts
            and not any(ord(char) < 32 for char in value), "expected a safe absolute path")
    return path


def run(*args, **kwargs):
    # subprocess.run owns exit handling and the timeout. Python 3.12 library/subprocess.html.
    return subprocess.run(args, check=True, capture_output=True, **kwargs).stdout


def json_bytes(value):
    return (json.dumps(value, indent=2) + "\n").encode()


def https(value, *, origin=False, query=False):
    try:
        url = urlsplit(value)
        valid = (url.scheme == "https" and url.hostname and url.netloc == url.netloc.lower()
                 and not url.username and "@" not in url.netloc and "#" not in value
                 and (query or "?" not in value) and (not origin or not url.path)
                 and (url.port is None or 0 < url.port < 65536 and (not origin or url.port != 443))
                 and re.fullmatch(r"(?:[a-z0-9.\-]+|\[[a-f0-9:.]+\])(?::[0-9]+)?", url.netloc)
                 and not any(char.isspace() or ord(char) < 32 for char in value))
    except ValueError:
        valid = False
    require(valid, "expected a canonical HTTPS URL")
    return f"https://{url.netloc}"


def unique_object(pairs):
    result = dict(pairs)
    require(len(pairs) == len(result), "JSON contains duplicate keys")
    return result


def keys(value, required, optional=()):
    missing = set(required) - value.keys()
    extra = value.keys() - set(required) - set(optional)
    require(not missing and not extra, f"unexpected plan fields {sorted(extra)}, missing {sorted(missing)}")


class Plan:
    def __init__(self, path):
        data = json.loads(path.read_bytes(), object_pairs_hook=unique_object)
        keys(data, ("version", "origin", "exchange", "hosts"), ("issuer", "backend", "relay", "tsidp"))
        self.version = data["version"]
        require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.-]+)?", self.version),
                "version must be a published release without the v prefix")
        require(tuple(map(int, self.version.split("-")[0].split("."))) >= (1, 16, 0),
                "token-based setup needs Niles 1.16.0 or later")
        self.origin = data["origin"]
        self.default_issuer = data.get("issuer")
        https(self.origin, origin=True)
        if "issuer" in data:
            https(self.default_issuer)
        self.exchange = data["exchange"]
        self.tsidp = data.get("tsidp", False)
        require(type(self.exchange) is bool and type(self.tsidp) is bool, "exchange and tsidp must be booleans")
        require(not self.tsidp or self.exchange, "tsidp needs host token exchange")
        self.hosts = {}
        route_ids = set()
        upstreams = set()
        clients = set()
        for host in data["hosts"]:
            keys(host, ("id", "name", "client_id", "bind"), ("port", "issuer", "token_origin"))
            host_id = host["id"]
            issuer = host.get("issuer", self.default_issuer)
            require(issuer is not None, f"set an issuer for host {host_id or 'direct'}")
            https(issuer)
            client = host["client_id"].strip()
            if "token_origin" in host:
                require(not self.exchange, "token_origin is only used for browser exchange")
                https(host["token_origin"], origin=True)
            require(host_id == "" or re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", host_id),
                    "invalid host ID")
            require(host_id.lower() not in route_ids and host["name"].strip() and client,
                    "duplicate host ID or empty host name or client ID")
            bind = ipaddress.IPv4Address(host["bind"])
            require(bind in ipaddress.IPv4Network("100.64.0.0/10"), "host bind must be a Tailscale IPv4 address")
            port = host.get("port", 8765)
            require(type(port) is int and 0 < port < 65536, "invalid backend port")
            require((bind, port) not in upstreams, "duplicate backend address")
            require(not self.exchange or (issuer, client) not in clients,
                    "host exchange needs distinct client IDs within an issuer")
            upstreams.add((bind, port))
            clients.add((issuer, client))
            route_ids.add(host_id.lower())
            self.hosts[host_id] = {**host, "issuer": issuer, "client_id": client, "port": port}
        require(self.hosts and ("" not in self.hosts or len(self.hosts) == 1),
                "an empty ID is only valid for a single direct host")
        self.backend = data.get("backend")
        self.relay = data.get("relay")
        if self.backend is not None:
            keys(self.backend, ("id", "grants"),
                 ("secret_env", "secret_file", "legacy", "previous_binary", "service", "service_path"))
            require(self.backend["id"] in self.hosts, "local backend must name a manifest host")
            require(type(self.backend.get("legacy", False)) is bool, "legacy must be a boolean")
            if self.exchange:
                name = self.backend.get("secret_env", "")
                require(re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name)
                        and name not in {"PATH", "HOME"} and not name.startswith(("DYLD_", "LD_")),
                        "set a dedicated secret_env name")
                absolute(self.backend["secret_file"])
            else:
                require("secret_file" not in self.backend and "secret_env" not in self.backend,
                        "browser token exchange needs no service secret")
            scopes = set()
            for grant in self.backend["grants"]:
                keys(grant, ("subject", "access"), ("project",))
                subject, project = grant["subject"], grant.get("project")
                require("project" not in grant or (isinstance(project, str) and project.strip()),
                        "grant project must be a nonblank name when present")
                require(isinstance(subject, str) and subject.strip() and grant["access"] in ("read", "operate"),
                        "grant needs a subject and read or operate access")
                require(not self.tsidp or re.fullmatch(r"[0-9]+", subject), "tsidp subject must be a decimal user ID")
                require((subject, project) not in scopes, "multiple proposed grants for the same subject and project")
                scopes.add((subject, project))
        self.service = None
        if self.relay is not None:
            keys(self.relay, ("caddy",),
                 ("port", "previous_binary", "previous_web", "previous_caddyfile", "service", "service_path",
                  "tailscale_service", "tailscale_socket"))
            port = self.relay.get("port", 8080)
            require(type(port) is int and 0 < port < 65536, "invalid Caddy port")
            self.relay = {**self.relay, "caddy": str(absolute(self.relay["caddy"])), "port": port}
            if "tailscale_socket" in self.relay:
                absolute(self.relay["tailscale_socket"])
            if "tailscale_service" in self.relay:
                service = self.relay["tailscale_service"]
                require(isinstance(service, str) and re.fullmatch(r"svc:[a-z0-9][a-z0-9-]*", service),
                        "use a Tailscale Service name such as svc:niles-remote")
                require(self.origin.startswith(f"https://{service[4:]}.") and urlsplit(self.origin).port is None,
                        "use the Tailscale Service HTTPS origin on port 443")
                require(self.backend is not None, "include the local backend in a Service relay plan")
                self.service = service
        for local in (self.backend, self.relay):
            if local is not None:
                for key in ("previous_binary", "previous_web", "previous_caddyfile"):
                    if key in local:
                        absolute(local[key])

    def manifest(self):
        return {**({"issuer": self.default_issuer} if self.default_issuer else {}), "host_token_exchange": self.exchange,
                "hosts": [{key: host[key] for key in ("id", "name", "client_id", "issuer")
                           if key != "issuer" or host[key] != self.default_issuer} for host in self.hosts.values()]}

    def local_relay(self):
        return f'http://127.0.0.1:{self.relay["port"]}'

    def peer(self, host_id):
        return self.service is not None and host_id != self.backend["id"]

    def resource(self, host_id):
        prefix = f"/h/{host_id}" if host_id else ""
        return f"{self.origin}{prefix}/api"

    def upstream(self, host_id):
        host = self.hosts[host_id]
        return f'{host["bind"]}:{host["port"]}'


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, message, headers, newurl):
        return None


def request(url, *, headers=None):
    # urllib's HTTPSHandler uses the system trust store. Never forward a probe across a redirect.
    opener = build_opener(ProxyHandler({}), NoRedirect())
    try:
        response = opener.open(Request(url, headers=headers or {}), timeout=5)
    except HTTPError as error:
        response = error
    except URLError as error:
        if isinstance(error.reason, ssl.SSLError):
            raise SetupError("TLS failed; check the hostname, issuer listener and trust store") from None
        category = "connection"
        if isinstance(error.reason, socket.gaierror):
            category = "DNS"
        raise Unavailable(f"{category} unavailable from this device; check network, hostname and trust") from None
    except (ConnectionError, TimeoutError):
        raise Unavailable("connection lost or timed out from this device") from None
    with response:
        try:
            return response.status, response.headers, response.read(2 * 1024 * 1024)
        except (ConnectionError, TimeoutError, HTTPException):
            raise Unavailable("HTTP response incomplete or timed out from this device") from None


def issuer_checks(plan):
    for issuer in dict.fromkeys(host["issuer"] for host in plan.hosts.values()):
        peer = plan.service is not None and issuer != plan.hosts[plan.backend["id"]]["issuer"]
        yield f"issuer {issuer} discovery", lambda issuer=issuer: discovery(plan, issuer), peer


def discovery(plan, issuer):
    code, headers, body = request(issuer.rstrip("/") + "/.well-known/openid-configuration",
                                  headers={"Origin": plan.origin})
    if code in (502, 503, 504):
        raise Unavailable(f"issuer discovery returned HTTP {code}; check the issuer listener")
    require(code == 200, f"issuer discovery returned HTTP {code}; check the exact issuer URL")
    doc = json.loads(body)
    require(doc.get("issuer") == issuer, "issuer discovery does not match the planned issuer")
    issuer_origin = https(issuer)
    require(issuer_origin == plan.origin
            or headers.get("Access-Control-Allow-Origin") in ("*", plan.origin),
            "issuer discovery CORS excludes the PWA origin")
    endpoints = ["authorization_endpoint", "token_endpoint",
                 "introspection_endpoint" if plan.exchange else "jwks_uri"]
    for endpoint in endpoints:
        require(endpoint in doc, f"issuer discovery is missing {endpoint}")
        https(doc[endpoint], query=True)
    methods = doc.get("code_challenge_methods_supported")
    require(methods is None or "S256" in methods, "issuer does not advertise S256 PKCE")
    if plan.exchange:
        for endpoint in ("token", "introspection"):
            methods = doc.get(f"{endpoint}_endpoint_auth_methods_supported")
            require(methods is None or "client_secret_post" in methods,
                    f"issuer {endpoint} endpoint does not advertise client_secret_post")
    if not plan.exchange:
        token_origin = https(doc["token_endpoint"], query=True)
        for host in plan.hosts.values():
            if host["issuer"] == issuer and (plan.service or "token_origin" in host):
                require(token_origin == host.get("token_origin", issuer_origin),
                        f"set token_origin to {token_origin} for {host['name']}")
        code, _, body = request(doc["jwks_uri"])
        if code in (502, 503, 504):
            raise Unavailable(f"issuer JWKS returned HTTP {code}; check the issuer listener")
        require(code == 200 and json.loads(body).get("keys"), "issuer JWKS unavailable or empty")
        return {token_origin}
    return set() if plan.service else {https(doc["token_endpoint"], query=True)}


def binary_version(binary, version):
    # A non-remote binary also has remote --help. Cargo build identity includes its features.
    reported = run(binary, "--version").decode().strip()
    require(re.fullmatch(rf"niles {re.escape(version)} \(.+, features: remote\)", reported),
            f"backend executable must be Niles {version} built with the remote feature")
    return reported


def shell_release(index, version):
    return {"version": version, "index_sha256": hashlib.sha256(index).hexdigest()}


def denied(url, host_id=None):
    code, headers, _ = request(url, headers={"Tailscale-User-Login": "no-bearer@example.invalid"})
    if code in (502, 503, 504):
        raise Unavailable(f"upstream returned HTTP {code}; check the backend listener and route")
    require(code == 401 and headers.get("WWW-Authenticate", "").lower() == "bearer",
            f"expected HTTP 401 with a Bearer challenge, received HTTP {code}")
    if host_id is not None:
        require(headers.get("X-Niles-Route") == (host_id or "direct"),
                "proxy route does not match the planned host")


def proxy_checks(plan):
    base = plan.local_relay() if plan.service else plan.origin
    ingress = "local relay" if plan.service else "HTTPS"

    def proxy_request(path):
        response = request(base + path)
        if response[0] in (502, 503, 504):
            raise Unavailable(f"proxy returned HTTP {response[0]}; check Serve and Caddy")
        return response

    def shell():
        code, headers, body = proxy_request("/")
        require(code == 200 and headers.get_content_type() == "text/html", f"expected HTML, received HTTP {code}")
        meta_code, _, meta = proxy_request("/niles-release.json")
        require(meta_code == 200 and json.loads(meta) == shell_release(body, plan.version),
                "release stamp or index differs; check Caddy's PWA root and deployed release")

    def manifest():
        code, headers, body = proxy_request("/hosts.json")
        require(code == 200 and json.loads(body) == plan.manifest(),
                f"published manifest differs from the plan (HTTP {code})")
        require("no-store" in headers.get("Cache-Control", "").lower().split(", "),
                "manifest is cacheable; check the Caddy headers")

    def unknown_route():
        unknown = "unknown"
        while unknown in {host_id.lower() for host_id in plan.hosts}:
            unknown += "-host"
        code, _, _ = proxy_request(f"/h/{unknown}/api/projects")
        require(code == 404, f"unknown host route returned HTTP {code}; check Caddy fallback")

    def route(host_id):
        path = plan.resource(host_id).removeprefix(plan.origin)
        try:
            denied(base + path + "/projects", host_id)
        except Unavailable:
            if plan.peer(host_id):
                denied(f"http://{plan.upstream(host_id)}/api/projects")
                raise SetupError("proxy could not reach a backend that answered directly") from None
            raise

    yield f"{ingress} PWA shell and release", shell, False
    yield f"{ingress} host manifest", manifest, False
    yield f"{ingress} unknown host", unknown_route, False
    for host_id in plan.hosts:
        yield f"{ingress} route {host_id or 'direct'} (missing bearer)", lambda host_id=host_id: route(host_id), plan.peer(host_id)
