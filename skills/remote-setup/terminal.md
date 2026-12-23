# Set up Niles remote access from a terminal

Run these commands as the service user on each machine. This guide and its Python
helpers are included in the imported skill. To install a released copy, set
`skill_release` to the Niles tag's version without `v`. Use a release that contains
this guide.

```sh
niles skills import "Rhovian/niles/skills/remote-setup@v$skill_release" --global
niles agent skill remote-setup
```

Set `skill_dir` to the absolute directory containing the `SKILL.md` path shown on
the first output line. For an import this directory ends in `/@skill`. The helper
is `$skill_dir/remote_setup.py` and this guide is `$skill_dir/terminal.md`.
For a local checkout, set `skill_dir` to its absolute `skills/remote-setup` path.

For two relays at one HTTPS origin, follow the [Tailscale Service guide](failover.md).

## Prerequisites

- Rust and system OpenSSL development files to build the published crate with
  `--features remote`. Niles 1.16.0 needs Rust 1.89 or newer.
  [OpenSSL build instructions](https://docs.rs/openssl/0.10.81/openssl/#automatic)
- Tailscale 1.96.2 or newer on the host and phone, both on your tailnet, with tailnet ACLs or
  grants restricting the relay's TCP 443 and the backend ports to the intended peers.
- An HTTPS issuer that supports browser-based OAuth authorization code with S256 PKCE,
  OpenID Connect discovery, and bearer access tokens with host-specific audiences. Niles
  supports JWTs and opaque tokens with RFC 7662 introspection.
- MagicDNS and HTTPS enabled in the [Tailscale DNS settings](https://login.tailscale.com/admin/dns).
- On macOS, the open-source `tailscaled` from Homebrew instead of the GUI app, which can't
  serve a directory. See [Serve's requirements](https://tailscale.com/docs/features/tailscale-serve).

## Inventory and plan

Run on each host as the user that will run Niles. Inventory the running user service and
executable version, Niles config, and, on the relay, the Caddy service, its dedicated
Caddyfile and the served asset directory. `niles doctor` reports the executable for the
standard Niles user service. For a custom service, inspect the unit or launch agent
privately and run the configured executable with `--version`. Inspect the active PWA
manifest and record the release if available. Check `tailscale serve status --json`,
`tailscale funnel status`, `tailscale status --json`, and `tailscale version --daemon --json`
on the relay. Record the stable IPv4 of each backend with `tailscale ip -4`.
Keep service environment values and credential files private.

The relay serves the PWA and routes `/h/<id>/api/…` to each backend's tailnet IPv4 and port.
Tailscale Serve terminates HTTPS and forwards the root to Caddy on `127.0.0.1:8080`.
Serve's dialer bypasses Tailscale routes to other nodes, so use the relay's Caddy for
backend routing. Review additive tailnet ACLs and grants. Permit only intended client
devices to reach relay TCP 443, and the relay to reach each backend port, including its
own if applicable. Use the [remote-setup skill](SKILL.md) for an attended agent session
and for handoffs involving SSH, tailnet policy and issuer access.

Agree on the issuer, host routes, exact subjects and `read` or `operate` access before
writing grants. Omit `project` to cover all current and future registered projects on that host.
For narrower access, set `project` to the exact registered name. Null and blank are invalid.
Grants are additive. Each plan entry replaces the grant for the same issuer, subject and
scope. An empty grants list leaves existing grants in place. The preview shows each proposed
scope. Give every OAuth client the PWA origin followed by `/` as its
redirect URI. Use the host-specific API URL, including `/api`, as the token resource.

Save a JSON plan for each machine. The example is a combined backend and relay plan with
a public OAuth client. Set `version` to a release that supports grants without `project` when
using host-wide access. Keep the same top-level fields and complete `hosts` list on every
machine, omit `relay` on a backend-only machine, and omit `backend` for a relay-only
apply. For a backend, set `backend.id` to that machine's host ID.

```json
{
  "version": "<chosen release version>",
  "origin": "https://relay.example.ts.net",
  "issuer": "https://login.example.com",
  "exchange": false,
  "hosts": [
    {"id": "relay", "name": "Relay", "client_id": "public-client", "bind": "100.64.0.6"}
  ],
  "backend": {
    "id": "relay",
    "grants": [{"subject": "operator", "access": "read"}]
  },
  "relay": {"caddy": "/opt/homebrew/bin/caddy"}
}
```

Each host may set its own `issuer`. An entry that omits `issuer` uses the top-level value.
Keep existing route IDs and pick lowercase IDs for new hosts. Backend entries can
specify a TCP `port` (default 8765).
The relay's optional `port` controls its loopback Caddy listener (default 8080).
The helper uses `dev.niles.remote` and `dev.niles.caddy` LaunchAgents on macOS or
`niles-remote.service` and `niles-caddy.service` user units on Linux. Set `service`
in the relevant plan section to adopt a different name in the same user service directory.
Set `service_path` for the PATH of a new service if the terminal PATH differs. Include
tmux and the agent CLIs. Existing launchd settings and systemd unit definitions are retained
apart from the command and the selected credential environment entry. Isolate a shared Caddy
configuration into a dedicated Niles instance before adopting it.

On first adoption of a running service, supply that section's absolute `previous_binary`.
If the Niles launch command was changed outside setup, inventory its running executable and
set `backend.previous_binary` to that absolute path before reapplying.
For the relay also supply `previous_caddyfile` and `previous_web` from the inventory.
Set `backend.legacy` to true to migrate relay identity. This removes `remote.relay_node`,
`remote.allowed_users` and `remote.wake_hosts` and merges old MCP issuer grants into
`remote.issuers`. Resolve conflicting existing grants before applying. The old push
subscription directory moves aside when the service stops. Keep the shared VAPID key and
re-register notifications after migrating.

## Stage and apply

Use Python 3.12 or newer. On each backend, put the setup bin directory before other
Niles installs, including Cargo or Homebrew, in the service user's shell PATH. Keep this setting
in the shell profile.
If you pass `--state-dir`, use its `bin` directory here.

```sh
export PATH="$HOME/.niles/remote-setup/bin:$PATH"
```

```sh
python3 "$skill_dir/remote_setup.py" preview "$plan"
python3 "$skill_dir/remote_setup.py" stage "$plan"
```

Staging installs the pinned published crate with the remote feature under
`~/.niles/remote-setup/releases` and downloads that tag's `niles-web.tar.gz` on the relay.
It checks issuer discovery, uses the staged Niles to prepare config without listening, and validates
the Caddy and service definitions before changing a running service.
For Niles 1.16.0, pass `--tool /absolute/path/to/niles` before `stage` and `apply` with a
remote-enabled build of 1.17.0 or later that provides `remote prepare-config`.
Serve only the dedicated PWA directory and its public metadata. Keep the checkout,
the rest of the deployment state and all credentials outside the served directory.

For a fresh root Serve mount, review the existing mounts and run the following from the relay.
Use the plan's loopback port and the intended HTTPS port. If the machine requires privileged
Serve changes, run only the Serve command with sudo from the operator's terminal. On an
existing relay, keep a matching mount and resolve ownership of a conflicting root before
proceeding.

```sh
tailscale serve --bg --https=443 --set-path=/ http://127.0.0.1:8080
tailscale serve status --json
```

Stage all machines first. Apply on the additional backends and then on the relay in the
same maintenance window. Run these commands on each machine from its service user's terminal.
macOS requires that user's GUI login domain. For new Linux services, enable the resulting
user units with `systemctl --user enable niles-remote.service` or
`systemctl --user enable niles-caddy.service` after verifying the relevant unit. Use user
lingering if the service must survive logout.

```sh
python3 "$skill_dir/remote_setup.py" apply "$plan"
python3 "$skill_dir/remote_setup.py" diagnose "$plan"
```

Apply verifies the existing Serve root and rejects Funnel on that listener. It links the shell's
`niles` to the exact executable installed in the service definition. Refresh the shell's command
cache or open a new shell after the first apply. Apply backs up the previous config, service
definitions, shell link, executable and assets before shutdown, verifies the new listeners and
HTTPS routes, and prints the backup location. It leaves a healthy
deployment in place on repeated runs. If activation fails after shutdown, it restores the
previous local deployment. After interruption, rerun the same apply or use
`python3 "$skill_dir/remote_setup.py" recover` to finish restoring before applying again.
Use the same `--state-dir` on every invocation if overriding the default. A machine's
backup and recovery cover only its own services. Keep the private backup directory until
every host and the phone have passed verification.
If an attended check fails after activation, `python3 "$skill_dir/remote_setup.py" rollback "$backup"`
restores the pre-activation shell link and service using the absolute backup path printed by
apply. It checks for later edits before replacing files. The merge rewrites Niles config as
JSON-compatible YAML and the original formatting remains available in the backup.
Rolling back the first migration restores the previous service command and removes the new shell
link. Check `command -v niles` in a fresh shell to see which installation takes precedence.

### Configure tsidp

Run `niles agent skill tsidp-setup` for issuer enrollment, policy in the Tailscale editor,
and per-host client registration and private secret storage.

In the plan use the verified issuer URL, set `tsidp` and `exchange` to true, and put each
client ID in its host entry. Set `backend.secret_file` to the absolute path of that backend's
mode-0600 secret file and `backend.secret_env` to `NILES_PWA_CLIENT_SECRET`. Use the exact
decimal Tailscale user ID as the Niles grant subject. Use a user-owned tailnet device for
phone sign-in.

### Other issuers

For a JWT issuer with a public browser client, put its `client_id` on each relevant
host and leave `exchange` false. Register authorization code with S256 PKCE and issue
signed access tokens with the exact host resource as sole audience. Browser discovery and
public token endpoints must allow the PWA origin through CORS. The generated proxy allows
discovery and token endpoint origins in the shell's `connect-src` policy.
For another opaque issuer, set `exchange` true and use per-host credentials as for tsidp.
The issuer must advertise HTTPS introspection and token endpoints and accept
`client_secret_post` on both. Active introspection returns `active`, `iss`, `sub`,
`exp`, `aud` and the issuing `client_id`. A host can have one opaque issuer alongside
existing JWT issuers, including separate JWT issuers for MCP.

A single direct route may use a sole host with an empty `id`, in which case the
resource is the PWA origin plus `/api`. With named routes, `handle_path` strips only
`/h/<id>`, preserving the API path and Authorization header. Projects and transcripts
are available with either grant. Starting and stopping sessions, messaging and closing
workers require `operate`. The web and MCP listeners share grants and require different
resource audiences.

## Enroll another host

Reuse the relay's current release and PWA origin. Preserve each existing host's issuer.
Pick a new named route ID and
derive its resource as `https://<relay>/h/<id>/api`. If the live app uses an empty ID,
first schedule a migration of its existing host to a named route and new audience, then
verify sign-in there. Enroll against the managed relay state created by `apply`.

1. On the new host, register or reuse its issuer client for the exact resource and root
   redirect. Install its own secret if using host exchange and approve its own project
   grants. Add the permitted relay-to-backend network path. If sharing push, copy the
   existing VAPID file privately before startup.
2. On the new host, run `stage` and `apply` with its backend section and the planned host
   list. Run `diagnose` there and require the matching running backend version and
   direct listener denial. The new HTTPS route and manifest are pending at this point.
3. On the relay, use a plan with the existing host entries plus the addition, a relay
   section and no backend section. Run
   `python3 "$skill_dir/remote_setup.py" enroll "$relay_plan"`. This checks the new
   listener before publication and rejects changes to existing host entries. Bring
   existing hosts online for the relay's direct listener checks as well.
   Repeat the command with the same plan if needed. Run `diagnose` after publication.

## Verify sign-in and refresh

Run `diagnose` on the relay, each backend, and an allowed client with a plan that omits
the local sections on that client. It checks issuer DNS, HTTPS, discovery and discovery CORS, the
relay's shell release stamp and index, the manifest, each route, and the expected
401 Bearer challenge without credentials. A matching route marker confirms the proxy
matcher. The authenticated checks below establish whether the route reaches the intended
host with the expected grant. A remote-only check cannot read the running executable
version. Compare each host's local report with the published shell release.

On an allowed phone or browser:

1. Sign in to each named host, verify the expected projects appear, and open a known
   session's transcript. Compare these with the desk view. A read-only user's permitted
   projects should be visible without write controls. Record which hosts and grants you used.
2. For host token exchange, wait for the access token to expire using the issuer's
   configured lifetime. Reopen the same PWA and load projects and a transcript again.
   Observe automatic refresh without a login prompt. If inspecting the network, record
   only the refresh request's status and the successful subsequent read. Keep browser
   storage, bodies and headers private. The PWA's public-client mode requires signing
   in again after expiry.
3. For two hosts, use a short-lived access token for a signed-in host. Run
   `python3 "$skill_dir/remote_setup.py" isolation "$plan" relay desktop` in a private
   interactive terminal. Paste only the source access token into the hidden prompt.
   This requires an authenticated project response at the source, then a 401 invalid
   token response at the destination. Repeat in reverse with the other host's token.
   Clear the clipboard and let the tokens expire. Keep token values out of terminal
   commands, screenshots and reports.
4. From a tailnet peer outside the allowed network policy, confirm the HTTPS listener
   is unreachable. If push is enabled, re-register and confirm that a notification from
   each host opens that host and session.

Report each check as passed, failed or untested. Include inaccessible devices, missing
test identities and refresh intervals still in progress.
