#![cfg(feature = "remote")]
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
use common::*;
use serde_json::json;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::time::Duration;

mod common;
#[path = "common/herdr.rs"]
mod herdr_fixture;
#[path = "remote_control/issuer.rs"]
mod issuer;
#[path = "remote_control/listing.rs"]
mod listing;
#[path = "remote_control/ownership.rs"]
mod ownership;

const TMUX: &str = r#"#!/bin/sh
[ "$1" != -u ] || shift
printf '%s\n' "$*" >> "$TMUX_LOG"
case "$1" in
kill-pane)
  if [ -f "$TMUX_LOG.late" ]; then mv "$TMUX_LOG.late" "$(cat "$TMUX_LOG.path")"; fi ;;
has-session)
  if [ -f "$TMUX_LOG.vanish" ]; then
    mv "$(cat "$TMUX_LOG.path")" "$TMUX_LOG.vanish"
  fi
  if [ -f "$TMUX_LOG.replace" ]; then
    mv "$TMUX_LOG.replace" "$(cat "$TMUX_LOG.path")"
  fi
  [ -f "$TMUX_LOG.running" ] || { echo "can't find session" >&2; exit 1; } ;;
display) case "$5" in
  *session_id*) printf '%s\t%s\n' "$TMUX_PROJECT_TAG" "${TMUX_TEST_SESSION_ID:-\$1}"; exit 0 ;;
  *niles-worker-id*) printf '%s\tlive\n' "$TMUX_PROJECT_TAG"; exit 0 ;;
esac
if [ -f "$TMUX_LOG.foreign" ]; then echo /foreign; else printf '%s\n' "$TMUX_PROJECT_TAG"; fi ;;
list-windows) case "$*" in
  *' -a '*) exit 0 ;;
  *) [ -f "$TMUX_LOG.running" ] || { echo "can't find session" >&2; exit 1; } ;;
esac
case "$*" in
  *'#{pane_dead}'*)
    if [ -f "$TMUX_LOG.lead-absent" ]; then printf 'w\t0\n';
    elif [ -f "$TMUX_LOG.lead-exited" ]; then printf 'niles\t1\nw\t0\n';
    else printf 'niles\t0\nw\t0\n'; fi ;;
  *) printf '0\t@0\tniles\n1\t@1\tw\n' ;;
  esac ;;
list-panes)
  if [ "$2" = -a ]; then TMUX_WINDOWS="$(printf 'w\t0')" exec python3 "$TEST_PANES"; fi
  if [ -f "$TMUX_LOG.panes" ]; then cat "$TMUX_LOG.panes"
  elif [ ! -f "$TMUX_LOG.lead-absent" ] && [ ! -f "$TMUX_LOG.lead-exited" ]; then
    printf 'niles\t%%0\t0\t0\t1\t2\t@0\tniles start\n'
  fi ;;
new-session) touch "$TMUX_LOG.running"; if [ -f "$TMUX_LOG.race" ]; then echo duplicate >&2; exit 1; fi ;;
kill-session) rm "$TMUX_LOG.running"; if [ -f "$TMUX_LOG.stop-race" ]; then echo vanished >&2; exit 1; fi ;;
esac
"#;
struct Server {
    child: Child,
    issuer: Option<issuer::Issuer>,
    address: String,
    _diagnostics: BufReader<ChildStderr>,
}
impl Server {
    fn new(env: &TestEnv) -> Self {
        Self::with_issuer(env, issuer::Issuer::start())
    }
    fn with_issuer(env: &TestEnv, issuer: issuer::Issuer) -> Self {
        register_project(env, "api", &env.root);
        Self::configured(env, issuer, "", |_| {})
    }
    fn configured(
        env: &TestEnv,
        issuer: issuer::Issuer,
        config: &str,
        configure: impl FnOnce(&mut Command),
    ) -> Self {
        atomic_write(&env.tmux_log, "").unwrap();
        atomic_write(
            env.home.join(".niles/config.yaml"),
            format!("{config}remote:\n{}", issuer.config()),
        )
        .unwrap();
        // Workspace selection must not affect this multi-project service or its close children.
        let mut command = env.niles(&env.root, &["remote", "--port", "0"]);
        issuer.trust(&mut command);
        configure(&mut command);
        let mut child = command
            .args(["--setup", "workspace:tdd"])
            .env("NILES_SETUP", "invalid:selection")
            .env("TMUX_PROJECT_TAG", &env.root)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut diagnostics = BufReader::new(child.stderr.take().unwrap());
        diagnostics.read_line(&mut line).unwrap();
        assert!(
            line.starts_with("remote listening on "),
            "server failed to start: {line}"
        );
        Self {
            child,
            issuer: Some(issuer),
            address: line
                .strip_prefix("remote listening on ")
                .unwrap()
                .trim()
                .to_owned(),
            _diagnostics: diagnostics,
        }
    }
    fn authorization(&self) -> String {
        match &self.issuer {
            Some(issuer) => issuer.authorization(),
            None => String::new(),
        }
    }
    fn socket(&self, method: &str, path: &str, body: &str) -> TcpStream {
        self.socket_with(method, path, &self.authorization(), body)
    }
    fn socket_with(&self, method: &str, path: &str, headers: &str, body: &str) -> TcpStream {
        let mut socket = TcpStream::connect(&self.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(socket, "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        socket
    }
    fn request(&self, method: &str, path: &str, body: &str) -> String {
        self.request_with(method, path, &self.authorization(), body)
    }
    fn request_with(&self, method: &str, path: &str, headers: &str, body: &str) -> String {
        let mut result = String::new();
        self.socket_with(method, path, headers, body)
            .read_to_string(&mut result)
            .unwrap();
        assert!(!result.contains("access-control-allow-origin"));
        result
    }
    fn status(&self, method: &str, path: &str, body: &str, expected: u16) -> String {
        let response = self.request(method, path, body);
        assert!(
            response.starts_with(&format!("HTTP/1.1 {expected}")),
            "{method} {path}: {response}"
        );
        response
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            self.child.kill().unwrap();
        }
        self.child.wait().unwrap();
    }
}

fn marker(env: &TestEnv, name: &str) -> PathBuf {
    env.tmux_log.with_extension(format!("log.{name}"))
}

#[test]
fn start_checks_manifest_foreign_tag_idempotence_and_duplicate_race() {
    let env = TestEnv::with_tmux("remote-start", TMUX);
    let server = Server::new(&env);
    server.status("PUT", "/api/projects/unknown/session", "", 404);
    register_project(&env, "missing", &env.root.join("missing"));
    assert!(
        server
            .status("PUT", "/api/projects/missing/session", "", 409)
            .contains("Project directory missing")
    );
    assert!(
        server
            .status("PUT", "/api/projects/api/session", "", 409)
            .contains("No saved manifest; start once at the desk")
    );
    assert!(!env.tmux_log().contains("new-session"));
    write_workspace_manifest(&env.root, "claude", "codex", "claude", "claude");
    atomic_write(marker(&env, "running"), "").unwrap();
    atomic_write(marker(&env, "foreign"), "").unwrap();
    assert!(
        server
            .status("PUT", "/api/projects/api/session", "", 409)
            .contains("Project session belongs to another directory")
    );
    server.status("DELETE", "/api/projects/api/session", "{}", 404);
    assert!(!env.tmux_log().contains("kill-session"));
    fs::remove_file(marker(&env, "foreign")).unwrap();
    fs::remove_file(marker(&env, "running")).unwrap();
    let session = state_dir(&env.root).join("sessions/test/session.json");
    fs::create_dir_all(session.parent().unwrap()).unwrap();
    atomic_write(&session, "{").unwrap();
    server.status("PUT", "/api/projects/api/session", "", 200);
    assert!(
        server
            .status("GET", "/api/projects", "", 200)
            .contains("session metadata is unreadable")
    );
    let log = env.tmux_log();
    let launch_id = log
        .split_whitespace()
        .find_map(|argument| argument.strip_prefix("NILES_LEAD_LAUNCH="))
        .expect("the tmux lead launch must carry an identity");
    let command =
        format!("env -u NILES_SETUP NILES_BACKEND=tmux NILES_LEAD_LAUNCH={launch_id} niles start");
    let since = 1767225599;
    for (pane, dead, launch, command, created, expected) in [
        ("%0", 0, None, command.as_str(), since, false),
        ("%0", 0, Some("old"), command.as_str(), since, false),
        ("%1", 0, Some(launch_id), command.as_str(), since, false),
        ("%0", 1, Some(launch_id), command.as_str(), since, false),
        ("%0", 0, Some(launch_id), command.as_str(), since, true),
        ("%0", 0, None, "niles start", since, true),
        ("%0", 0, None, "niles start", since + 2, false),
    ] {
        let meta = json!({"id":"test", "entry_skill":"lead", "agent":"claude", "workspace":env.root,
            "brief":env.root.join("lead.md"), "created_at":"2026-01-01T00:00:00Z", "lead_pane":"%0", "lead_launch":launch});
        atomic_write(&session, meta.to_string()).unwrap();
        atomic_write(
            marker(&env, "panes"),
            format!("niles\t{pane}\t{dead}\t{created}\t1\t2\t@0\t{command}\n"),
        )
        .unwrap();
        let response = server.status("GET", "/api/sessions", "", 200);
        assert_eq!(
            response.contains("api:test"),
            expected,
            "{pane} {dead} {command}: {response}"
        );
    }
    atomic_write(marker(&env, "panes"), "malformed listing\n").unwrap();
    assert!(
        server
            .status("GET", "/api/projects", "", 200)
            .contains("unavailable")
    );
    assert!(log.contains("start --keep-skills"), "{log}");
    assert!(log.contains("env -u NILES_SETUP"));
    assert!(!log.contains("--setup"));
    server.status("PUT", "/api/projects/api/session", "", 200);
    assert_eq!(env.tmux_log().matches("new-session").count(), 1);
    fs::remove_file(marker(&env, "running")).unwrap();
    atomic_write(marker(&env, "race"), "").unwrap();
    server.status("PUT", "/api/projects/api/session", "", 200);
    for path in [
        "/api/projects/api/session",
        "/api/projects/api/workers/w/launches/00000000-0000-4000-8000-000000000000",
    ] {
        server.status("POST", path, "", 405);
    }
    for (state, command) in [
        ("lead-absent", "new-window"),
        ("lead-exited", "respawn-window"),
    ] {
        atomic_write(marker(&env, state), "").unwrap();
        server.status("PUT", "/api/projects/api/session", "", 200);
        assert!(
            env.tmux_log()
                .lines()
                .any(|line| line.starts_with(command) && line.contains("start --keep-skills"))
        );
        fs::remove_file(marker(&env, state)).unwrap();
    }
    // A malformed manifest must propagate instead of launching with defaults.
    atomic_write(
        common::state_dir(&env.root).join("manifest.yaml"),
        "lead: [broken",
    )
    .unwrap();
    server.status("PUT", "/api/projects/api/session", "", 500);
    assert_eq!(env.tmux_log().matches("new-session").count(), 2);
}

#[test]
fn close_and_stop_archive_workers_before_killing_the_session() {
    let env = TestEnv::with_tmux("remote-stop", TMUX);
    atomic_write(marker(&env, "running"), "").unwrap();
    let live = write_worker(&env.root, "live", "api:w", None, b"");
    let lost = write_worker(&env.root, "lost", "api:gone", None, b"");
    let live_id = launch::publish(&live);
    // The transcript cannot resolve a parent, but the window and launch are known.
    edit_json(live.join("meta.json"), |meta| {
        *meta.get_mut("brief").unwrap() = "/".into()
    });

    let server = Server::new(&env);
    let path = lost.join("meta.json");
    let legacy = fs::read(&path).unwrap();
    let lost_id = launch::publish(&lost);
    let original = fs::read(&path).unwrap();
    let mut incomplete = read_json(&path);
    *incomplete.get_mut("execution").unwrap() = serde_json::Value::Null;
    let stop = |workers: serde_json::Value| {
        server.status(
            "DELETE",
            "/api/projects/api/session",
            &workers.to_string(),
            409,
        )
    };
    for record in [legacy.as_slice(), b"{", incomplete.to_string().as_bytes()] {
        atomic_write(&path, record).unwrap();
        let blocked = stop(json!({"live":live_id,"lost":lost_id}));
        assert!(blocked.contains("Worker unavailable"), "{blocked}");
        assert!(live.join("meta.json").exists());
    }
    atomic_write(&path, original).unwrap();
    let foreign = write_worker(&env.root, "foreign", "herdr://other/api:w", None, b"");
    let foreign_id = launch::publish(&foreign);
    let scans = || env.tmux_log().matches("list-panes -a").count();
    let before = scans();
    let response = server.status("GET", "/api/projects", "", 200);
    assert_eq!(scans().checked_sub(before), Some(1));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    assert_fields(
        &serde_json::from_str(body).unwrap(),
        json!({
            "/projects/0/workers/0/generation": live_id, "/projects/0/workers/1/generation": lost_id,
            "/projects/0/workers/0/id": "live", "/projects/0/workers/0/lost": false,
            "/projects/0/workers/1/id": "lost", "/projects/0/workers/1/lost": true,
        }),
    );
    assert!(body.contains("worker target is unavailable"), "{body}");
    assert!(body.contains("foreign"), "{body}");
    server.status(
        "DELETE",
        &format!("/api/projects/api/workers/foreign/launches/{foreign_id}"),
        "",
        409,
    );
    assert!(foreign.join("meta.json").is_file());
    assert!(
        stop(json!({"live":live_id,"lost":lost_id,"foreign":foreign_id}))
            .contains("Worker unavailable")
    );
    fs::remove_file(foreign.join("meta.json")).unwrap();
    assert!(stop(json!({"lost":lost_id})).contains("Worker selection is stale"));
    let replacement = launch::replacement_meta(&path);
    atomic_write(marker(&env, "path"), path.to_str().unwrap()).unwrap();
    atomic_write(marker(&env, "replace"), replacement.to_string()).unwrap();
    let close = |id: &str, code| {
        server.status(
            "DELETE",
            &format!("/api/projects/api/workers/lost/launches/{id}"),
            "",
            code,
        )
    };
    let stale = close(&lost_id, 409);
    assert!(stale.contains("Worker selection is stale"));
    server.status("DELETE", "/api/projects/api/workers/lost", "", 404);
    close(&lost_id, 409);
    server.status(
        "DELETE",
        "/api/projects/api/session",
        &json!({"live":live_id,"lost":lost_id}).to_string(),
        409,
    );
    assert!(live.join("meta.json").exists());
    assert_eq!(read_json(&path), replacement);
    let current = json_field(&replacement, "/generation").as_str().unwrap();
    close(current, 200);
    assert!(!lost.join("meta.json").exists());
    close(current, 404);
    fs::create_dir(&lost).unwrap();
    atomic_write(lost.join("status.log"), "").unwrap();
    atomic_write(&path, replacement.to_string()).unwrap();
    atomic_write(marker(&env, "vanish"), "").unwrap();
    close(current, 404);
    fs::remove_file(marker(&env, "vanish")).unwrap();
    atomic_write(marker(&env, "late"), replacement.to_string()).unwrap();
    server.status("DELETE", "/api/projects/api/session", "", 400);
    server.status(
        "DELETE",
        "/api/projects/api/session",
        &json!({"live":live_id}).to_string(),
        409,
    );
    assert!(!live.join("meta.json").exists());
    assert_eq!(read_json(&path), replacement);
    assert!(!env.tmux_log().contains("kill-session"));
    atomic_write(marker(&env, "stop-race"), "").unwrap();
    server.status(
        "DELETE",
        "/api/projects/api/session",
        &json!({"lost":current}).to_string(),
        200,
    );
    let log = env.tmux_log();
    assert!(
        log.find("kill-pane").unwrap() < log.find("kill-session").unwrap(),
        "{log}"
    );
    assert!(
        fs::read_dir(common::state_dir(&env.root).join("worker/archive"))
            .unwrap()
            .count()
            >= 2
    );
    server.status("DELETE", "/api/projects/api/session", "{}", 404);
}

#[test]
fn phone_server_uses_each_project_default_despite_workspace_selection() {
    let env = TestEnv::with_tmux("remote-project-setups", TMUX);
    let other = env.root.join("other");
    fs::create_dir_all(&other).unwrap();
    for root in [&env.root, &other] {
        write_workspace_manifest(root, "claude", "codex", "claude", "claude");
    }
    let named = env.root.join(".niles/setups/tdd.yaml");
    fs::create_dir_all(named.parent().unwrap()).unwrap();
    atomic_write(named, "invalid selected setup").unwrap();
    let server = Server::new(&env);
    register_project(&env, "other", &other);
    for project in ["api", "other"] {
        server.status("PUT", &format!("/api/projects/{project}/session"), "", 200);
        fs::remove_file(marker(&env, "running")).unwrap();
    }
    let log = env.tmux_log();
    assert_eq!(log.matches("new-session").count(), 2);
    assert!(!log.contains("NILES_SETUP="));
    assert!(!log.contains("--setup"));
    let id = launch::publish(&write_worker(&other, "worker", "other:w", None, b""));
    server.status(
        "DELETE",
        &format!("/api/projects/other/workers/worker/launches/{id}"),
        "",
        200,
    );
}

#[test]
fn remote_init_creates_private_keys_once_and_refuses_invalid_contact() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let env = TestEnv::new("remote-push-init");
    let key = env.home.join(".niles/remote/vapid.json");
    let invalid = env.run(&["remote", "init", "--subject", "file:///private"]);
    assert!(!invalid.status.success());
    assert!(!key.exists());
    let args = ["remote", "init", "--subject", "mailto:operator@example.com"];
    let initialized = env.run(&args);
    assert!(initialized.status.success(), "{}", stderr_of(&initialized));
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let before = fs::read(&key).unwrap();
    let repeated = env.run(&args);
    assert!(!repeated.status.success());
    assert_eq!(fs::read(&key).unwrap(), before);
}
