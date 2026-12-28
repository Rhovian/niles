use super::*;
use herdr_fixture::HerdrFixture;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::{io::ErrorKind, path::Path};

fn project_row<'a>(rows: &'a [Value], name: &str) -> &'a Value {
    rows.iter()
        .find(|row| row.get("name").and_then(Value::as_str) == Some(name))
        .unwrap()
}

#[test]
fn mixed_backend_discovery_and_actions_follow_the_recorded_socket() {
    let tmux = TMUX
        .replace(
            r#"[ "$1" != -u ] || shift"#,
            r#"[ "$1" != -u ] || shift
target=api
if [ "$1" = -S ]; then
  target=custom
  TMUX_TEST_SESSION_ID='$2'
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
    let marker_pane = "niles\t%0\t0\t0\t1\t2\t@0\tenv NILES_LEAD_LAUNCH=tmux-lead niles start";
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
    managed.add_lead("api", &env.root);
    desk.add_lead("desk", &first);
    other.add_lead("other", &second);
    session(&default, &lead_id, &managed.pane(), None, None);
    session(&first, &lead_id, &desk.pane(), None, None);
    session(&second, &lead_id, &other.pane(), None, None);
    let mut launches = json!({});
    for id in ["research", "review"] {
        let generation = uuid::Uuid::new_v4();
        set_json_field(&mut launches, id, json!(generation));
        let dir = common::state_dir_at(&env.home, &custom)
            .join("worker")
            .join(id);
        let ticket = dir
            .join("launching")
            .join(format!("{generation}.{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&ticket).unwrap();
        atomic_write(dir.join("status.log"), "").unwrap();
        desk.add_worker("custom", id, &custom, Some(ticket));
        atomic_write(
            dir.join("meta.json"),
            json!({
                "execution": launch::native(), "generation": generation, "phase": "active", "id": id, "project": custom, "agent": "codex", "skill": "worker", "created_at": now,
                "window": format!("herdr://{}/custom:niles-{id}", fingerprint(&desk_socket)),
                "brief": dir.join("brief.md"), "launch": dir.join("launch.sh"),
            })
            .to_string(),
        )
        .unwrap();
    }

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
        if backend == "herdr" {
            desk.add_lead("custom", &custom);
            session(
                &custom,
                &lead_id,
                &format!("herdr://{}/custom", fingerprint(&desk_socket)),
                None,
                None,
            );
        }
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
            let row = project_row(project_rows, project);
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
            // The recorded Herdr lead wins even though tmux claims the same registration.
            assert!(desk.closed().is_empty());
            let custom_row = project_row(project_rows, "custom");
            let ownership = custom_row
                .get("session_target")
                .and_then(Value::as_str)
                .unwrap();
            for worker in ["research", "review"] {
                let link = custom_row
                    .get("workers")
                    .and_then(Value::as_array)
                    .unwrap()
                    .iter()
                    .find(|link| link.get("id").is_some_and(|id| id == worker))
                    .unwrap();
                assert_eq!(link.get("lost"), Some(&json!(false)), "{link}");
                let generation = json_field(link, "/generation").as_str().unwrap();
                let mut events = server.socket(
                    "GET",
                    &format!("/api/projects/custom/workers/{worker}/launches/{generation}/events?candidate={ownership}"),
                    "",
                );
                let mut head = [0; 12];
                events.read_exact(&mut head).unwrap();
                assert_eq!(&head, b"HTTP/1.1 200");
            }

            // A reused tmux pane with the wrong launch cannot resolve the reverse conflict.
            atomic_write(
                marker(&env, "panes"),
                marker_pane.replace("tmux-lead", "replacement"),
            )
            .unwrap();
            let api_project = || {
                let response = server.status("GET", "/api/projects", "", 200);
                let listing: Value =
                    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
                let rows = listing.get("projects").and_then(Value::as_array).unwrap();
                project_row(rows, "api").clone()
            };
            let record = |root: &Path| {
                common::state_dir_at(&env.home, root)
                    .join("sessions")
                    .join(&lead_id)
                    .join("session.json")
            };
            let saved = record(&env.root);
            let row = api_project();
            let choices = row
                .get("session_candidates")
                .and_then(Value::as_array)
                .unwrap();
            assert_eq!(choices.len(), 2, "{row}");
            let choice = |backend: &str| {
                choices
                    .iter()
                    .find(|candidate| {
                        let label = candidate.get("label").and_then(Value::as_str).unwrap();
                        label.starts_with(backend)
                    })
                    .and_then(|candidate| candidate.get("id"))
                    .and_then(Value::as_str)
                    .unwrap()
            };
            assert!(
                server
                    .status("DELETE", "/api/projects/api/session", "{}", 409)
                    .contains("Session ownership is ambiguous")
            );
            server.status(
                "POST",
                &format!("/api/sessions/api%3Atarget%3A{}/message", choice("herdr")),
                r#"{"text":"hello"}"#,
                503,
            );
            server.status(
                "PUT",
                &format!("/api/projects/api/session?candidate={}", choice("herdr")),
                "",
                400,
            );
            atomic_write(marker(&env, "panes"), marker_pane).unwrap();
            edit_json(&saved, |meta| meta["ended_at"] = json!(now));
            assert!(api_project().get("session_candidates").is_some());
            edit_json(&saved, |meta| meta["ended_at"] = Value::Null);
            server.status(
                "DELETE",
                &format!("/api/projects/api/session?candidate={}", choice("tmux")),
                "{}",
                409,
            );
            assert!(managed.closed().is_empty());
            assert!(!env.tmux_log().contains("kill-session"));

            session(
                &first,
                &(now + chrono::TimeDelta::seconds(1))
                    .format("%Y%m%dT%H%M%S%9fZ")
                    .to_string(),
                &format!("herdr://{}/gone", fingerprint(&desk_socket)),
                None,
                None,
            );
            assert!(
                server
                    .status("GET", "/api/sessions", "", 200)
                    .contains(&format!("desk:{lead_id}"))
            );
            server.status("DELETE", "/api/projects/desk/session", "{}", 200);
            assert!(
                read_json(record(&first))
                    .get("ended_at")
                    .is_some_and(Value::is_string)
            );
            assert_eq!(desk.closed(), ["desk"]);
            assert!(other.closed().is_empty());
            server.status("DELETE", "/api/projects/managed/session", "{}", 200);
            assert_eq!(managed.closed(), ["managed"]);
            server.status("DELETE", "/api/projects/stale/session", "{}", 409);
            server.status(
                "DELETE",
                "/api/projects/custom/session",
                &launches.to_string(),
                200,
            );
            assert_eq!(
                desk.closed(),
                ["desk", "niles-research", "niles-review", "custom"]
            );
            assert!(marker(&env, "custom.running").exists());
            server.status("DELETE", "/api/projects/api/session", "{}", 200);
            assert!(env.tmux_log().contains("kill-session -t $1"));
            assert!(
                read_json(saved)
                    .get("ended_at")
                    .is_some_and(Value::is_string)
            );
            assert_eq!(managed.closed(), ["managed"]);
            // The remaining claim becomes usable and a stale selection still cannot reach it.
            let row = api_project();
            assert!(row.get("session_candidates").is_none(), "{row}");
            server.status(
                "DELETE",
                &format!("/api/projects/api/session?candidate={}", choice("tmux")),
                "{}",
                409,
            );
            server.status(
                "DELETE",
                &format!("/api/projects/api/session?candidate={}", choice("herdr")),
                "{}",
                200,
            );
            assert_eq!(managed.closed(), ["managed", "api"]);
        }
    }
    assert_eq!(foreign.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}
