use super::*;
use herdr_fixture::HerdrFixture;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::{io::ErrorKind, path::Path};

#[test]
fn mixed_backend_discovery_and_actions_follow_the_recorded_socket() {
    let tmux = TMUX
        .replace(
            r#"[ "$1" != -u ] || shift"#,
            r#"[ "$1" != -u ] || shift
target=api
if [ "$1" = -S ]; then
  target=custom
  TMUX_LOG="$TMUX_LOG.custom"
  TMUX_PROJECT_TAG="$TMUX_PROJECT_TAG/custom"
  shift 2
fi"#,
        )
        .replace(
            "has-session) [",
            "has-session) [ \"$3\" = \"=$target\" ] && [",
        );
    let mut env = TestEnv::with_tmux("mixed-mux", &tmux);
    register_project(&env, "api", &env.root);
    let sockets = tempfile::Builder::new()
        .prefix("niles-h-")
        .tempdir_in("/tmp")
        .unwrap();
    // A short HOME keeps the managed socket path within the Unix socket limit.
    let short_home = sockets.path().join("home");
    symlink(&env.home, &short_home).unwrap();
    env.home = short_home;
    let managed = HerdrFixture::new(env.home.join(".niles/herdr.sock"));
    let custom_socket = sockets.path().join("tmux");
    let desk_socket = sockets.path().join("desk");
    let other_socket = sockets.path().join("other");
    let desk = HerdrFixture::new(desk_socket.clone());
    let other = HerdrFixture::new(other_socket.clone());
    let config = format!(
        "tmux: {{sockets: [{}]}}\nherdr:\n  sockets:\n    - {}\n    - {}\n  sound: false\n",
        custom_socket.display(),
        desk_socket.display(),
        other_socket.display()
    );

    atomic_write(marker(&env, "running"), "").unwrap();
    atomic_write(marker(&env, "custom.running"), "").unwrap();
    let marker_pane = "niles\t%0\t0\t0\tenv NILES_LEAD_LAUNCH=tmux-lead niles start";
    atomic_write(marker(&env, "panes"), marker_pane).unwrap();
    atomic_write(marker(&env, "custom.panes"), marker_pane).unwrap();
    let now = chrono::Utc::now();
    let session = |root: &Path,
                   id: &str,
                   pane: &str,
                   launch: Option<&str>,
                   socket: Option<&str>| {
        let dir = common::state_dir_at(&env.home, root)
            .join("sessions")
            .join(id);
        fs::create_dir_all(&dir).unwrap();
        atomic_write(dir.join("session.json"), json!({
            "id":id, "agent":"claude", "entry_skill":"lead", "workspace":root,
            "brief":dir.join("lead.md"), "created_at":now, "lead_pane":pane, "lead_launch":launch, "mux_socket":socket
        }).to_string()).unwrap();
    };
    let lead_id = now.format("%Y%m%dT%H%M%S%9fZ").to_string();
    session(&env.root, &lead_id, "%0", Some("tmux-lead"), None);
    let register = |name: &str| {
        let root = env.root.join(name);
        fs::create_dir_all(&root).unwrap();
        register_project(&env, name, &root);
        root
    };
    let fingerprint = |path: &Path| hex::encode(Sha256::digest(path.to_str().unwrap().as_bytes()));
    let custom = register("custom");
    session(
        &custom,
        &lead_id,
        "%0",
        Some("tmux-lead"),
        Some(&fingerprint(&custom_socket)),
    );
    let first = register("desk");
    let second = register("other");
    let default = register("managed");
    managed.add_lead("managed", &default);
    desk.add_lead("desk", &first);
    other.add_lead("other", &second);
    session(&default, &lead_id, &managed.pane(), None, None);
    session(&first, &lead_id, &desk.pane(), None, None);
    session(&second, &lead_id, &other.pane(), None, None);
    let stale = register("stale");
    let foreign_socket = sockets.path().join("foreign");
    let foreign = UnixListener::bind(&foreign_socket).unwrap();
    foreign.set_nonblocking(true).unwrap();
    session(
        &stale,
        &lead_id,
        &format!("herdr://{}/old", fingerprint(&foreign_socket)),
        None,
        None,
    );

    for backend in ["tmux", "herdr"] {
        let server = Server::configured(&env, issuer::Issuer::start(), &config, |command| {
            if backend == "herdr" {
                command
                    .env("NILES_BACKEND", backend)
                    .env("HERDR_SOCKET_PATH", &desk_socket);
            }
        });
        let projects = server.status("GET", "/api/projects", "", 200);
        let (_, project_body) = projects.split_once("\r\n\r\n").unwrap();
        let project_json: Value = serde_json::from_str(project_body).unwrap();
        let project_rows = project_json.get("projects").unwrap().as_array().unwrap();
        let sessions = server.status("GET", "/api/sessions", "", 200);
        for project in ["api", "custom", "desk", "managed", "other", "stale"] {
            let row = project_rows
                .iter()
                .find(|row| row.get("name").and_then(Value::as_str) == Some(project))
                .unwrap();
            assert_eq!(
                row.get("target_unavailable").and_then(Value::as_bool),
                (project == "stale").then_some(true),
            );
            assert_eq!(
                sessions.contains(&format!("{project}:{lead_id}")),
                project != "stale",
                "{sessions}"
            );
        }
        let telemetry = server.status("GET", "/api/telemetry", "", 200);
        let (_, body) = telemetry.split_once("\r\n\r\n").unwrap();
        let data: Value = serde_json::from_str(body).unwrap();
        let rows = data.get("sessions").and_then(Value::as_array).unwrap();
        for project in ["api", "custom", "desk", "managed", "other", "stale"] {
            let row = rows
                .iter()
                .find(|row| row.get("project").is_some_and(|v| v == project));
            assert_eq!(
                row.unwrap().get("target").and_then(Value::as_str),
                (project == "stale").then_some("unavailable")
            );
        }
        if backend == "herdr" {
            desk.add_lead("other", &second);
            assert!(
                server
                    .status("DELETE", "/api/projects/other/session", "", 409)
                    .contains("Session ownership is ambiguous")
            );
            assert!(other.closed().is_empty());
            assert!(desk.closed().is_empty());
            server.status("DELETE", "/api/projects/desk/session", "", 200);
            assert_eq!(desk.closed(), ["desk"]);
            assert!(other.closed().is_empty());
            server.status("DELETE", "/api/projects/managed/session", "", 200);
            assert_eq!(managed.closed(), ["managed"]);
            server.status("DELETE", "/api/projects/stale/session", "", 409);
            server.status("DELETE", "/api/projects/custom/session", "", 200);
            assert!(
                fs::read_to_string(marker(&env, "custom"))
                    .unwrap()
                    .contains("kill-session -t =custom")
            );
            assert!(!env.tmux_log().contains("kill-session -t =custom"));
            server.status("DELETE", "/api/projects/api/session", "", 200);
            assert!(env.tmux_log().contains("kill-session -t =api"));
        }
    }
    assert_eq!(foreign.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}
