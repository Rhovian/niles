---
name: tsidp-setup
description: Set up native Tailscale tsidp for Niles phone sign-in, resume its first enrollment, register one confidential client per backend, or prepare the tailnet policy for those clients. Use with remote-setup when the selected issuer is tsidp, including relays with a public HTTPS origin.
---

Collect the PWA HTTPS origin, the selected Niles host routing IDs and exact API resource URLs, the
operator's Tailscale login and each host's intended phone-user logins. Identify the tailnet IP or
dedicated tag of each backend and, if it serves the PWA on the tailnet, the relay. Ask which issuer
to use independently of relay networking. With an existing tsidp, begin with its HTTPS issuer URL
and actual node selector and skip native installation. For another issuer, use its registration
procedure and return to remote setup.

Use scripts beside this SKILL.md. If Niles loaded the skill, its source line identifies that
directory. Keep that directory with the skill when installing manually.

## Enroll a native issuer

Have the operator enable [MagicDNS and HTTPS](https://tailscale.com/docs/features/tsidp) and choose
a unique tailnet node name. The operator runs
`python3 <skill-dir>/scripts/native.py <node-name>` on the relay as its service user, in their
private terminal outside the agent session. It installs checksum-verified tsidp v0.0.21 for macOS
or Linux (arm64 or amd64) and waits for enrollment. macOS needs an active GUI login for the
LaunchAgent. Linux needs the service user's journal and a user manager that stays running if the
relay must serve after logout. The issuer uses a separate tsnet identity on tailnet TCP 443.
Clients, signing keys and node identity stay under `~/.niles/tsidp/state`.
[Pinned native flags](https://github.com/tailscale/tsidp/blob/v0.0.21/tsidp-server.go)

- Open the current device login URL when it appears in the private terminal. Approve the new
  machine if required. Keep the URL out of agent transcripts and reports. The command waits for
  enrollment and prints the HTTPS issuer URL. [tsnet enrollment loop](https://github.com/tailscale/tailscale/blob/v1.104.6/tsnet/tsnet.go#L1163-L1200)
- Record the actual issuer node's IP or dedicated tag from Machines. If the command is waiting
  for HTTPS reachability, check MagicDNS and apply the reachability grant below as needed. A
  pending TLS handshake is retried automatically with certificate verification enabled. Rerun if
  policy or certificate issuance takes longer than the roughly 90-second HTTPS check.
  [tsnet TLS listener](https://github.com/tailscale/tailscale/blob/v1.104.6/tsnet/tsnet.go#L1456-L1508)
- After verified discovery, the command reports whether the admin UI is ready on the probing
  device. A confirmed HTTP 403 capability denial exits with status 2. Check the operator grant
  below and continue from the operator's user-owned tailnet device. If the relay cannot reach
  the issuer or lacks the operator's identity, use
  `python3 <skill-dir>/scripts/native.py --check <issuer-url>` on that device after the grant.
  [Pinned admin handler](https://github.com/tailscale/tsidp/blob/v0.0.21/server/ui.go#L72-L107)

If interrupted, rerun with the same name and service user. The user service, enrollment and
clients persist while readiness checks resume. Use the operator's browser for client registration.

## Prepare and verify policy

Export the current whole policy from Access controls → JSON editor. Put the actual selectors and
resources into a local `selection.json` shaped like this. Select exact tailnet IPs or tags whose
device membership the operator reviewed. A tag must already be defined and assigned. Omit `relay`
when the PWA uses public HTTPS. For an existing tsidp on a custom HTTPS port, set
`issuer_https_port` to that port. For a single direct Niles host, use its `/api` resource.

```json
{
  "issuer": "100.64.0.5",
  "operator": "admin@example.com",
  "pwa_origin": "https://relay.example.ts.net",
  "relay": "100.64.0.6",
  "hosts": [
    {
      "backend": "100.64.0.7",
      "resource": "https://relay.example.ts.net/h/desktop/api",
      "users": ["phone-user@example.com"]
    }
  ]
}
```

With Go 1.26 or later, run these commands using absolute input and output paths. Use a new output
path so shell redirection preserves the original policy.

```sh
go -C "$skill_dir/scripts/policy" run . "$current_policy" "$selection" > "$merged_policy"
diff -u "$current_policy" "$merged_policy"
```

The merged file keeps existing sections and comments, and adds separate grants for issuer HTTPS
from the operator, users and backends, admin UI from the operator, and token requests for the
selected users of each resource. If a tailnet relay selector is supplied, it also adds PWA HTTPS
from the selected users to that node. Relay-to-backend reachability is configured in remote setup.
In tsidp v0.0.21, `allow_admin_ui` follows the grant's `src`; the capability's `users` and
`resources` fields govern token requests. [App capability](https://github.com/tailscale/tsidp/blob/v0.0.21/server/appcap.go)
[Resource checks](https://github.com/tailscale/tsidp/blob/v0.0.21/server/token.go#L743-L787)

Review the diff with the operator. The helper reports explicit wildcards in existing ACLs, network
grants and tsidp users or resources. Allow rules are additive. An existing allow-all network rule
continues to permit unrelated traffic, and an existing broad tsidp capability can still authorize
other token requests. Report those findings separately from whether Niles sign-in works. Review
existing groups, tags, IP ranges, posture and other grants in Tailscale's rule preview. Get the
operator's review before proposing any narrowing of unrelated access.
[Additive grants](https://tailscale.com/docs/features/access-control/grants/grants-explained)

Local validation checks HuJSON and the generated grant inputs. For tailnet-specific validation,
use the Access controls preview and policy tests, or have an authorized operator submit the whole
file to the [policy validation API](https://tailscale.com/api) at
`POST /api/v2/tailnet/{tailnet}/acl/validate`. If setup has no API access, give the operator the diff
and full merged file. Have them compare the current policy with the export before replacing the
whole JSON editor contents, review validation messages and save. Re-export and regenerate if the
policy changed in the meantime. Repeating the merge with the saved policy and same selection
leaves the file unchanged. [Policy editor and preview](https://tailscale.com/docs/features/tailnet-policy-file/manage-tailnet-policies)

## Register and reuse a client per backend

Open the issuer root directly over HTTPS on the operator's user-owned tailnet device. For each
host, first find the configured client ID, or look for a matching registration in the UI using a
stable name such as `Niles <PWA origin> <host ID>`. Verify its exact redirect and reuse it if the
backend still has its secret. Resolve ambiguous matches before creating or editing a registration.
For a new host, choose **Create Client** and give it exactly one redirect URI, the PWA HTTPS origin
followed by `/` (for example `https://relay.example.ts.net/`). Record the ID. The UI issues a
confidential client secret on creation. Recover a missing secret by coordinating rotation of that
same client with the operator and updating its backend, since rotation affects existing sessions.
[Supported tsidp admin UI](https://tailscale.com/docs/features/tsidp#use-tsidp-to-manage-credentials)

On that backend the operator, as the Niles service user, runs
`python3 <skill-dir>/scripts/save-secret.py <client-id>` in a private interactive terminal, over
trusted SSH for a remote backend. They paste the secret from the UI into its hidden prompt and
clear the clipboard. The script prints only the absolute path
`~/.niles/tsidp-clients/<client-id>.secret`. It saves one raw secret in a mode 0600 file and reuses
the file on rerun. If rotating, the operator moves the old file to a private backup first. Keep the
secret out of chat, logged commands, process arguments, the relay manifest and web assets.

Return the exact issuer URL, each host's client ID, and that backend's private secret path to
remote setup. Use that path as `backend.secret_file` and `NILES_PWA_CLIENT_SECRET` as
`backend.secret_env`. Give the PWA the client IDs and enable host token exchange. Use the user's
decimal Tailscale ID for each Niles project grant. Confirm verified HTTPS discovery from each
backend. On an authorized phone with Tailscale active, sign in to each host and verify its projects
load. From a user without admin access, check the issuer root returns 403. Where permitted, check
that a user outside a resource's grants gets a token denial. Record any checks still waiting for
the appropriate device or user.
