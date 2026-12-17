---
name: remote-setup
description: Use to install or upgrade Niles phone access through a Tailscale relay, migrate relay_node authentication, enroll a second host, or diagnose PWA sign-in, refresh and routing.
---
# Remote setup

Use [terminal.md](terminal.md) for the plan and commands. Locate it and `remote_setup.py`
in the directory containing the `SKILL.md` path printed when loading this skill.
An import keeps the guide and helpers together in the cached skill directory.

## Inventory and agree on access

Inventory the relay and each Niles host before making changes. Record the owning user, actual
service labels, running executable paths and versions, configured ports, dedicated Caddyfile,
served PWA directory and its release if identifiable, and existing manifest, issuer and client
registrations. Use `niles doctor` for the documented Niles user service or inspect the named
service locally. Treat launchd output and service files as private because they can contain
credentials. Inspect `tailscale serve status --json`, Funnel status, and the current network
policy. Record every unrelated mount. Verify the installed Tailscale CLI and daemon agree
(`type -a tailscale`, `tailscale version --daemon --json`), authenticated MagicDNS and HTTPS
are enabled, and the intended relay name appears in `tailscale status --json` CertDomains.
Get the tailnet IPv4 of each host with `tailscale ip -4`.

Prefer an existing working issuer. For tsidp, run `niles agent skill tsidp-setup` for issuer
enrollment, issuer policy and per-host clients. Importing this skill installs the companion
at the same revision. Give it the exact PWA origin,
resources and intended tailnet logins. Retrieve each client ID and its secret **file path**.
For other issuers, use their client registration procedure and the same HTTPS discovery
checks. Every client uses the PWA origin followed by `/` as redirect URI and the exact
host API URL as resource.

Show the operator the release, proposed services, host routes and changes to existing
authentication before staging. Agree on the exact issuer subjects and `read` or `operate`
access on each host, including the relay when it runs Niles. Omit `project` for access to all
current and future registered projects on that host. Include `project` for narrower access.
`operate` lets those subjects run shell commands through agents. Confirm changes to existing grants.
Write only agreed grants into the plan. `preview` is read-only and can show proposed grants
before approval.

Keep the PWA tailnet-only. Review existing grants and ACLs for broad allows, then add only
the necessary phone → relay HTTPS and relay → backend TCP access. This includes the relay's
own listener if it hosts Niles. Issuer reachability and Niles grants are separate. Verify
policy in the admin console with the operator before saving. A refused SSH connection may
need attended console access to enable Remote Login or Tailscale SSH. For macOS Serve use
the open-source Homebrew daemon. If operator permission errors persist, check the
daemon's PATH for the Tailscale CLI, especially after Homebrew regenerates the job.
If mounts require root or SSH lacks access to the GUI
launchd domain, give the operator the exact terminal command and plan path. Run as the
service user, using sudo only for the specific Tailscale prerequisite when needed.

## Stage and activate

Prepare a plan for each machine. Use the published crate and PWA archive from the same
version. On an older active installation set the plan's previous paths from the inventory.
For relay identity set `backend.legacy` on each affected backend. The helper keeps Niles
settings, unrelated grants and the shared VAPID key, and retires old subscriptions at cutover.
If push is wanted, generate the key once on the relay and copy it privately to each backend.
Keep existing keys and ask before making changes to push.

Run `stage` on each machine before any cutover. Fix issuer, config or artifact errors before
proceeding. For a fresh relay, have the operator add only the approved HTTPS root Serve
mount after checking ownership. Reuse the existing mount for cutovers and upgrades. Run
`apply` for other backends first and the relay last in one maintenance window. A machine's
failed activation restores its prior service state. If interrupted, rerun the same command or
use `recover` with the same state directory to restore first. Report the resulting state and
backup path. When the guiding agent lacks service permissions, hand the operator the same
`stage` and `apply` commands to run from a terminal, together with the expected output.

For a second host, keep the working release, relay origin and issuer. Choose a new stable
ID and derive `/h/<id>/api` on the existing origin. A single direct host with empty ID needs
an explicit migration to a named route and token audience before enrollment. On the new
host, configure its issuer registration, secret and grants, stage and apply its backend, and
confirm the matching running release. On the relay, confirm it can reach the new listener
and run `enroll` with a relay-only plan containing the complete existing host list and the
addition. Enrollment retains every previously published route. It never needs the new host's
secret. Run from the service-owning terminals if the agent cannot access them.

## Verify and report

Run `diagnose` from the relay, each backend and an allowed client where available. Record each
failed or inaccessible component. From an allowed phone, complete the terminal guide's
attended checks for sign-in, projects, transcripts, refresh and two-host token rejection.
Report untested checks by name. Keep tokens and secrets out of transcripts, reports and
logs. If push is enabled, register again after migration or enrollment and verify a
notification opens the correct host and session. For handback, include changed services,
files and Serve mounts, running versions, verification results and the backup path.
