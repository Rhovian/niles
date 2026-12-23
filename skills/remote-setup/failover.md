# Run Remote at one URL with two Tailscale Service hosts

Run Niles, Caddy, and an issuer on each machine. Both relays serve the same PWA and `hosts.json`
at a single Service HTTPS origin. Each `/h/<id>/api` route always goes to its own backend.
Projects, sessions and issuer credentials stay on their original machines. Use a Niles release
that includes per-host issuer support in its web archive and setup helper.

## Configure the Service and tailnet grants

1. Enable MagicDNS and HTTPS. In the Tailscale admin console create `svc:niles-remote` with
   endpoint `tcp:443`. Use Tailscale 1.96.2 or later on both relays and the phone. Copy the
   Service's MagicDNS name to use as the PWA origin. [Tailscale Services](https://tailscale.com/docs/features/tailscale-services)
2. On each machine keep the existing personal Tailscale client and use an additional
   `tailscaled` process for the Service. Give each additional node its own hostname,
   persistent state directory, Unix socket, and dedicated tag. Tagging the personal node
   would replace its user identity. The Service daemon uses userspace networking so the
   personal client supplies the OS routes Caddy uses to reach the backends and issuers.
   [Tailscale tags](https://tailscale.com/docs/features/tags) · [Daemon flags](https://tailscale.com/docs/reference/tailscaled)
3. Edit the tailnet policy. Limit `tagOwners` for the two Service node tags to the administrators
   enrolling them. Grant the intended phone users TCP 443 on `svc:niles-remote` and
   on both issuer endpoints. Grant the two existing backend node IPs access to one another's
   Niles TCP ports and to both issuers on 443 so they can proxy routes and run discovery probes.
   If your issuers use tsidp, retain the separate app capability grants for their exact API
   resources. Review broader grants and ACLs, which can also permit access.
   [Service access grants](https://tailscale.com/docs/features/tailscale-services#configure-service-access)

On each machine run the dedicated daemon as the service user. On macOS use the open source
`tailscale` and `tailscaled` binaries and the existing personal app. Use the dedicated binary
paths if `tailscale` on `PATH` resolves to the personal app. Use a user service with restart on
failure to keep the daemon running. Pass the same absolute paths to the service and setup plan.
On Linux use a systemd user unit with the daemon command as `ExecStart` and
`Restart=on-failure`. On macOS use a LaunchAgent with those arguments in `ProgramArguments`
and `RunAtLoad` and `KeepAlive` enabled. Run either under the same account as setup.

```sh
relay_state="$HOME/.niles/tailscale-relay"
install -d -m 700 "$relay_state"
tailscaled --tun=userspace-networking --port=0 --statedir="$relay_state" --socket="$relay_state/relay.sock"
```

In a second terminal as the same user, enroll the dedicated daemon. Substitute `desktop`
for `laptop` and use the matching tag on the second machine. Make all Service changes with
this socket so the personal client keeps its existing login and Serve configuration.

```sh
relay_state="$HOME/.niles/tailscale-relay"
tailscale --socket="$relay_state/relay.sock" up --hostname=niles-relay-laptop \
  --advertise-tags=tag:niles-relay-laptop --accept-dns=false --accept-routes=false
tailscale --socket="$relay_state/relay.sock" serve --service=svc:niles-remote \
  --https=443 http://127.0.0.1:8080
```

Use the Caddy loopback port in the plan on that machine. Leave host approval pending until
its loopback checks pass. Approve both advertisements in the Services admin console after
applying the plans. Check that `tailscale --socket="$relay_state/relay.sock" status --json`
reports the Service under `.Self.CapMap["service-host"]`.
[Service host configuration and approval](https://tailscale.com/docs/features/tailscale-services#step-2-configure-a-service-host)

## Register each issuer and publish both routes

On each issuer register a client for the shared root callback `https://niles-remote.example.ts.net/`.
Give the laptop client resource `https://niles-remote.example.ts.net/h/laptop/api` and the
desktop client resource `https://niles-remote.example.ts.net/h/desktop/api`. Replace the example
domain with the Service hostname. Keep each secret and its issuer state on its own machine.
Use host token exchange for automatic refresh. For tsidp, follow the
[issuer registration instructions](terminal.md#configure-tsidp) and use both resource URLs
in their respective app capability grants. Browser exchange requires the discovery and token
endpoints to allow the new origin through CORS. If a public token endpoint is on a different
origin from discovery, put its HTTPS origin alone in that host entry as `token_origin` so the
relay can publish the same CSP when that issuer is unavailable.

Make two plans with the same `version`, `origin`, `exchange` and `hosts`. The `bind` values are
the existing backend nodes' Tailscale addresses. Keep `id` stable on both relays. For a shared
issuer, you can still set the top-level `issuer` and omit it in each host entry.

```json
{
  "version": "<release with per-host issuers>",
  "origin": "https://niles-remote.example.ts.net",
  "exchange": true,
  "tsidp": true,
  "hosts": [
    {"id": "laptop", "name": "Laptop", "issuer": "https://laptop-idp.example.ts.net", "client_id": "<laptop client>", "bind": "100.64.0.6"},
    {"id": "desktop", "name": "Desktop", "issuer": "https://desktop-idp.example.ts.net", "client_id": "<desktop client>", "bind": "100.64.0.7"}
  ],
  "backend": {
    "id": "laptop",
    "grants": [],
    "secret_file": "/home/operator/.niles/tsidp-clients/laptop.secret",
    "secret_env": "NILES_PWA_CLIENT_SECRET"
  },
  "relay": {
    "caddy": "/usr/bin/caddy",
    "tailscale_service": "svc:niles-remote",
    "tailscale_socket": "/home/operator/.niles/tailscale-relay/relay.sock"
  }
}
```

On the desktop change `backend.id` and `backend.secret_file` and use local absolute paths.
An empty `grants` list preserves existing grants. On fresh installs add the intended `read`
or `operate` grants for the corresponding local issuer. Stage both plans, then apply and
diagnose each one as its service user. Record both backup paths. The Service-mode helper
probes Caddy through loopback, checks the local Serve mapping, and reports unreachable peer
issuers and backends as `UNAVAILABLE`. A failure of the corresponding local checks prints
`FAIL` in `diagnose` and exits nonzero. After approval, check the shared HTTPS hostname from
an allowed phone. [Stage, apply, and diagnose commands](terminal.md#stage-and-apply)

A relay whose Tailscale node is still advertising can receive traffic during a local Caddy
failure. Drain that relay before repairs and advertise it again after its loopback checks pass.

## Migrate from separate URLs and roll back if needed

Inventory the old service commands, asset paths, Serve mounts, issuer registrations, and grants.
Keep the old registrations and tailnet policy entries until the cutover passes verification.
Stage both new plans before the maintenance window. Each backend switches its web audience
when its plan is applied. Plan for its old URL to stop working at that point. Leave distinct
old Serve mounts in place for rollback. Open the shared URL after both activations, sign in
once to each host and install the new PWA. Browser credentials and notification subscriptions
are scoped to the old origins. If using push, enable it again from the new PWA once both hosts
are reachable. [Shared push setup](https://github.com/Rhovian/niles/blob/main/docs/remote.md#shared-push-through-a-relay)

To roll back, drain the shared Service on both dedicated sockets, then run `rollback "$backup"`
with the setup helper and that machine's backup path. Restore any old Serve mounts or issuer
settings changed outside the helper. Verify the original URLs, clients, and project grants.
After verifying the old deployment, remove the shared endpoint from each dedicated socket.
[Drain and remove a Service endpoint](https://tailscale.com/docs/features/tailscale-services#common-scenarios)

```sh
tailscale --socket="$relay_state/relay.sock" serve clear svc:niles-remote
```

## Verify on the phone

1. With both machines up, verify both relays publish the same `/hosts.json` and
   `/niles-release.json` through their loopback listeners. Open the Service URL, sign in to
   both hosts, compare the project grants with the desk and open a chat on each host.
2. Try a fresh browser with the laptop fully offline, including its issuer. Open the shared
   URL, verify the laptop is listed as unavailable, and sign in to the desktop. Open a chat
   and let its access token expire to verify automatic refresh. Bring back the laptop and
   confirm it becomes available with its original projects and sessions. Repeat with the
   desktop offline.
3. For live failover, open a chat on one host through the other host's relay. Confirm which
   Caddy is serving the active stream via its connections to the loopback listener port.
   Take that serving machine offline. Time how long until the transcript returns and the
   connection notice clears at the shared URL. Send one harmless message and verify it appears once
   on the surviving host's desk. For a send interrupted at cutover, check the transcript before
   resending. Repeat in the other direction. Record the serving and surviving machines,
   recovery time, and every manual step. Routing convergence depends on the failure and the
   tailnet's routing mode. [Tailscale route selection](https://tailscale.com/docs/features/route-selection)

Both relays terminate HTTPS and can serve or replace the app and proxy both hosts' traffic.
Approve only machines and operators you trust with access to both hosts' Remote sessions.
See the [Remote threat model](https://github.com/Rhovian/niles/blob/main/docs/security.md#remote-api).
