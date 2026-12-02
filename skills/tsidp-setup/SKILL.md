---
name: tsidp-setup
description: Use to set up or resume Tailscale tsidp for Niles phone sign-in, register another Niles host, or troubleshoot a tsidp resource grant. Use with remote-setup when tsidp is the chosen issuer.
---

## Check the issuer and host registration

Start with the active remote setup plan and deployed host list. Find the configured issuer URL,
the selected host's client ID and backend secret path, and its relay route. Check the issuer
in Tailscale Machines and the client in the issuer admin UI once reachable. Match the client
by configured ID or a stable name such as `Niles <PWA origin> <host ID>`. Resolve ambiguous
matches before creating a client. Check the exact redirect, whether the backend still has its
private secret, and the effective policy for the host. On a repeat visit, mark each verified
step complete and continue with the first missing step. Reuse a working issuer and registration.
If the plan is incomplete, check for an existing tsidp process, user service and state before
installing. Resume a partial install with its configured executable, node name and state directory.
For another issuer, use its client registration procedure and return to remote setup.

## Start a fresh issuer if needed

Enable MagicDNS and HTTPS in the tailnet and choose an unused DNS label for a separate tsnet
node. On the relay, as its service user, download the official v0.0.21 release archive for
`darwin` or `linux` and `arm64` or `amd64`. Compare its SHA-256 (`shasum -a 256 <archive>`
on macOS or `sha256sum <archive>` on Linux) with the matching release digest before extracting
`tsidp` with `tar -xzf <archive> tsidp`. Keep the executable under `~/.niles/tsidp/` and create
`~/.niles/tsidp/state`. Keep both directories owned by that user with mode 0700.
Keep that state across restarts. It holds the enrolled node, clients and signing keys.
[tsidp release assets](https://github.com/tailscale/tsidp/releases/tag/v0.0.21)
[Tailscale prerequisites](https://tailscale.com/docs/features/tsidp#configure-your-tailnet)

Give the operator the following command with their chosen node name. Run it first in a
private terminal as the service user. Leave it running through enrollment and the HTTPS
checks. Use the same executable, arguments and environment for the persistent user service.

```sh
TAILSCALE_USE_WIP_CODE=1 TS_AUTHKEY= TS_AUTH_KEY= "$HOME/.niles/tsidp/tsidp" \
  -hostname '<node-name>' -dir "$HOME/.niles/tsidp/state" -enable-sts \
  -use-local-tailscaled=false -funnel=false -local-port=-1 -port=443 \
  -authkey-file= -advertise-tags= -login-server= -log=info -debug-all-requests=false
```

The operator opens the current device login URL from that terminal and approves the device
in Machines if required. Keep the login URL private. When startup logs `server_url`, record
that exact HTTPS issuer URL and the new node's actual IP or assigned dedicated tag from
Machines. If interrupted, first check whether the process or user service is still running.
Resume with its current output or restart under the same user with the same node name and state
directory. After the attended step, ask only for the issuer URL, node selector and status.
[Pinned server flags](https://github.com/tailscale/tsidp/blob/v0.0.21/tsidp-server.go)
[tsnet enrollment](https://github.com/tailscale/tailscale/blob/v1.104.6/tsnet/tsnet.go#L1163-L1200)

## Set the host's redirect, resource and policy

Give the operator copy-ready values for their actual PWA HTTPS origin, host route ID,
operator login and intended phone-user logins. The redirect URI is the PWA origin followed
by `/`. The API resource is that origin followed by `/h/<id>/api`, or `/api` for a single
direct host with an empty routing ID. Include any explicit nondefault port and use the exact
API resource without a trailing slash. Use the same resource in the backend and policy.

Use **Access controls → JSON editor** in the Tailscale admin console. Inspect the current
policy and keep a copy for comparison. Show the operator only the missing grants using
actual logins and node selectors. The entries below illustrate a relay at
`https://relay.example.ts.net`, host `desktop`, issuer `100.64.0.5` and backend
`100.64.0.7`. The redirect is `https://relay.example.ts.net/`. The third grant is the
scoped grant for this host. It matches the login both as a source and in the tsidp capability.

```json
[
  {
    "src": ["admin@example.com", "phone-user@example.com", "100.64.0.7"],
    "dst": ["100.64.0.5"],
    "ip": ["tcp:443"]
  },
  {
    "src": ["admin@example.com"],
    "dst": ["100.64.0.5"],
    "app": {"tailscale.com/cap/tsidp": [{"allow_admin_ui": true}]}
  },
  {
    "src": ["phone-user@example.com"],
    "dst": ["100.64.0.5"],
    "app": {"tailscale.com/cap/tsidp": [{
      "users": ["phone-user@example.com"],
      "resources": ["https://relay.example.ts.net/h/desktop/api"]
    }]}
  }
]
```

Use exact node IPs or dedicated tags with reviewed membership. Use the actual issuer HTTPS
port in the network grant. In remote setup, also check phone-to-relay HTTPS for a tailnet PWA
and relay-to-backend listener access. Repeat the scoped app grant for each host with its
own resource and intended users. Review existing matches first, including groups and broad
or wildcard rules. Allows are additive and a narrower grant cannot revoke broader access.
[Additive grants](https://tailscale.com/docs/features/access-control/grants/grants-explained)

Have the operator insert the needed objects into the existing top-level `grants` array,
adding a comma between entries while keeping the surrounding rules and comments. If absent,
add one `"grants": [...]` property to the top-level object. Review the change against the
original policy, use **Preview rules** for network reachability and resolve any editor
validation or policy test failures before saving. Keep unrelated access edits separate.
[Tailscale policy editor](https://tailscale.com/docs/features/tailnet-policy-file/manage-tailnet-policies)
[tsidp app capability](https://github.com/tailscale/tsidp/blob/v0.0.21/server/appcap.go)
[Exact resource matching](https://github.com/tailscale/tsidp/blob/v0.0.21/server/token.go#L743-L787)

## Verify HTTPS and register the client

From the operator's user-owned tailnet device and each backend, open or fetch
`<issuer>/.well-known/openid-configuration` over verified HTTPS. Expect HTTP 200 and an
`issuer` field matching the configured issuer URL. If DNS or TCP fails, check MagicDNS,
device approval and the issuer network grant. If the first TLS handshake stalls, allow time
for certificate issuance and retry with verification enabled. Open the issuer root in the
operator's browser. A capability 403 there means to check the source login and
`allow_admin_ui` grant on that device.
[Tailscale deployment and TLS](https://tailscale.com/docs/features/tsidp#deploy-a-tsidp-instance)
[Pinned admin handler](https://github.com/tailscale/tsidp/blob/v0.0.21/server/ui.go#L72-L107)

For persistent operation, prepare the native service definition with the actual absolute paths.
On Linux use a systemd user unit in `~/.config/systemd/user/dev.niles.tsidp.service` (or the
user's XDG config directory). In `[Service]` set `ExecStart` to the executable and arguments above,
`Environment=TAILSCALE_USE_WIP_CODE=1 TS_AUTHKEY= TS_AUTH_KEY=`, `UMask=0077`,
and `Restart=on-failure`. In `[Install]` set `WantedBy=default.target`. On macOS use
`~/Library/LaunchAgents/dev.niles.tsidp.plist` with label `dev.niles.tsidp`,
`ProgramArguments` (one array element per argument, beginning with the executable),
`EnvironmentVariables` for the same values, `RunAtLoad` and `KeepAlive` true, `Umask` an
integer of 63, and `StandardOutPath` and `StandardErrorPath` in the user's private issuer
directory. Keep that user's GUI session logged in while the service is needed.
Stop the foreground process before starting the service. On Linux run
`systemctl --user daemon-reload` followed by
`systemctl --user enable --now dev.niles.tsidp.service`. Enable user lingering if the issuer
must run after logout. On macOS lint the plist with `plutil -lint`, then run
`launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/dev.niles.tsidp.plist"`.
Inspect startup logs privately using the configured log paths on macOS or
`journalctl --user -u dev.niles.tsidp.service -b` on Linux. Repeat discovery after the switch.

If the host has no matching client, choose **Create Client**, give it the stable host name
and enter the exact redirect URI as its only redirect. Record the client ID and privately save
the secret while it is visible. If a reused client's secret is missing, coordinate regeneration
of that same client's secret and backend update with the operator. Regeneration affects the
existing deployment. [tsidp client management](https://tailscale.com/docs/features/tsidp#use-tsidp-to-manage-credentials)

On the corresponding backend, the service user saves the raw secret in a regular, owned
mode-0600 file, for example `~/.niles/tsidp-clients/<client-id>.secret`. If the directory
exists, check that it is a real directory owned by that user with mode 0700. Use trusted SSH
if the backend is remote. For a new file, use this in a private interactive Bash terminal
with the actual client ID substituted. On rotation, first move the prior file
to a private backup. Keep the secret out of chat, command arguments, service plans and web assets.
Clear the clipboard after pasting.

```bash
(
  set +x
  umask 077
  set -C
  path="$HOME/.niles/tsidp-clients/<client-id>.secret"
  [[ -t 0 && ! -e "$path" && ! -L "$path" ]] || exit 1
  mkdir -p "${path%/*}" || exit 1
  IFS= read -r -s -p 'tsidp client secret: ' secret || exit 1
  printf '\n' >&2
  if [[ ! "$secret" =~ ^[0-9a-f]{64}$ ]]; then
    printf 'Expected the 64-character secret from tsidp.\n' >&2
    exit 1
  fi
  printf '%s\n' "$secret" > "$path"
)
```

Return the issuer URL, host client ID and absolute secret path to remote setup.
Set `tsidp` and `exchange` to true, put each ID in its host entry and use the path as
`backend.secret_file` with `NILES_PWA_CLIENT_SECRET` as `backend.secret_env`.
Use the decimal Tailscale user ID as the Niles project grant subject.

## Check from the phone

After remote setup publishes the host, open the PWA on a user-owned phone with Tailscale
active under the intended login. Choose **Sign in to** for that host and verify the
projects match its Niles grants. Repeat for each configured host.

If the host is absent, check the relay's `/hosts.json` for its entry. If sign-in fails,
visit the host resource plus `/projects` without credentials and inspect the response
headers, for example with `curl -i '<resource>/projects'`. The managed relay gives a
working route `X-Niles-Route: <id>` (or `direct`) and HTTP 401 with a Bearer challenge.
A 404 or absent route marker calls for checking relay publication and route matching.
A 502 calls for checking the upstream listener. With a working route, tsidp can reject
an ungranted resource during code exchange (`invalid resource` in tsidp v0.0.21, surfaced
as HTTP 400 by Niles). Check the phone's login and the exact resource in the app grant.
A 400 alone can also indicate another exchange error.
[tsidp code exchange](https://github.com/tailscale/tsidp/blob/v0.0.21/server/token.go#L187-L247)

Record the host selection and project checks that passed or still need an attended test.
