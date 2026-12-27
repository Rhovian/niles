#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
use crate::common::atomic_write;

mod common;

use chrono::{Duration, Utc};
use common::{TestEnv, assert_command_success, register_project, state_dir, stderr_of, stdout_of};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::symlink, path::Path};

#[test]
fn prune_previews_then_removes_only_eligible_metadata_across_projects() {
    let env = TestEnv::new("niles-prune");
    let registry = env.home.join(".niles/projects");
    let missing = env.root.join("missing");
    let other = env.root.join("other");
    fs::create_dir(&other).unwrap();
    for (name, target) in [
        ("a-missing", &missing),
        ("b-live", &env.root),
        ("c-other", &other),
    ] {
        register_project(&env, name, target);
    }
    let archive = state_dir(&env.root).join("worker/archive");
    let sessions = state_dir(&other).join("sessions");
    let legacy = env
        .home
        .join(".niles/trees")
        .join(env.root.strip_prefix("/").unwrap())
        .join(".trash/child");
    let retired = |path: &Path| {
        env.home
            .join(".niles/checkouts")
            .join(state_dir(path).parent().unwrap().file_name().unwrap())
            .join("retired")
    };
    let abandoned = sessions.join("19991229T000000000000000Z");
    let preparing = sessions.join("19991228T000000000000000Z");
    let ambiguous = sessions.join("20000105T000000000000000Z");
    let expired = sessions.join("19991231T000000000000000Z");
    let recent = sessions.join("20000101T000000000000000Z");
    let published = sessions.join("20000102T000000000000000Z");
    let removed = [
        retired(&missing).join(uuid::Uuid::new_v4().to_string()),
        registry.join("a-missing"),
        archive.join("auth-fix-20000101T000000000000000Z"),
        retired(&other).join(uuid::Uuid::new_v4().to_string()),
        abandoned.clone(),
        expired.clone(),
    ];
    let kept = [
        retired(&other).join(format!(".{}", uuid::Uuid::new_v4())),
        retired(&other).join(uuid::Uuid::new_v4().simple().to_string()),
        legacy,
        archive.join(format!(
            "new-{}",
            chrono::Utc::now().format("%Y%m%dT%H%M%S%fZ")
        )),
        archive.join("unparseable"),
        sessions.join("19991230T000000000000000Z"),
        preparing.clone(),
        recent.clone(),
        published.clone(),
        ambiguous.clone(),
        state_dir(&env.root).join("worker/live"),
    ];
    for dir in removed.iter().chain(&kept) {
        if !dir.starts_with(&registry) {
            fs::create_dir_all(dir).unwrap();
            let file = if dir.starts_with(&sessions) {
                "lead.md"
            } else {
                "payload"
            };
            atomic_write(dir.join(file), "keep or remove with directory").unwrap();
        }
    }
    atomic_write(ambiguous.join("watch.log"), "historical activity").unwrap();
    let guard = fs::File::open(&preparing).unwrap();
    guard.try_lock().unwrap();
    atomic_write(sessions.join("19991230T000000000000000Z/session.json"), "{").unwrap();
    for (dir, end) in [
        (&expired, Some("2000-01-01T00:00:00Z".parse().unwrap())),
        (&recent, Some(chrono::Utc::now())),
        (&published, None),
    ] {
        atomic_write(
            dir.join("session.json"),
            serde_json::json!({
                "id": dir.file_name().unwrap().to_str().unwrap(), "agent": "claude",
                "entry_skill": "lead", "created_at": "1999-12-31T00:00:00Z",
                "workspace": other, "brief": dir.join("lead.md"), "ended_at": end,
            })
            .to_string(),
        )
        .unwrap();
    }
    let files = [
        archive.join("file-20000101T000000000000000Z"),
        sessions.join("20000103T000000000000000Z"),
        sessions.join("latest"),
        state_dir(&env.root).join("manifest.yaml"),
    ];
    for file in &files {
        atomic_write(file, "keep").unwrap();
    }
    let links = [
        retired(&other).join(uuid::Uuid::new_v4().to_string()),
        archive.join("link-20000101T000000000000000Z"),
        sessions.join("20000104T000000000000000Z"),
    ];
    for link in &links {
        symlink(&kept[1], link).unwrap();
    }
    for apply in [false, true] {
        let mut command = env.niles(&env.root, &["prune"]);
        if apply {
            command.arg("--apply");
        } else {
            command.args(["--older-than", "14"]);
        }
        let output = command.output().unwrap();
        assert_command_success("prune", &output);
        let action = if apply { "removed" } else { "would remove" };
        let expected: String = removed
            .iter()
            .map(|path| format!("{action} {}\n", path.display()))
            .collect();
        assert_eq!(stdout_of(&output), expected);
        for held in [&published, &preparing, &ambiguous] {
            assert!(
                stderr_of(&output).contains(held.to_str().unwrap()),
                "{}",
                stderr_of(&output)
            );
        }
        for path in &removed {
            assert_eq!(fs::symlink_metadata(path).is_ok(), !apply);
        }
        for path in kept.iter().chain(&files).chain(&links) {
            assert!(path.exists(), "{}", path.display());
        }
        assert!(!missing.exists());
        assert_eq!(fs::read_link(registry.join("b-live")).unwrap(), env.root);
        assert_eq!(fs::read_link(registry.join("c-other")).unwrap(), other);
    }
    let output = env.niles(&env.root, &["prune"]).output().unwrap();
    assert_command_success("empty prune", &output);
    assert!(output.stdout.is_empty());
}

#[test]
fn unknown_end_requires_two_confirmed_inactive_observations_a_full_window_apart() {
    let env = TestEnv::new("prune-inactivity");
    register_project(&env, "project", &env.root);
    let id = "20000101T000000000000000Z";
    let dir = state_dir(&env.root).join("sessions").join(id);
    fs::create_dir_all(&dir).unwrap();
    let record = dir.join("session.json");
    let marker = dir.join("inactive.json");
    let meta = serde_json::json!({
        "id":id, "workspace":env.root, "brief":dir.join("lead.md"), "agent":"claude",
        "entry_skill":"lead", "created_at":"2000-01-01T00:00:00Z", "lead_pane":"%3",
        "mux_socket":hex::encode(Sha256::digest(b"/tmp/niles-test-tmux")),
    });
    atomic_write(&record, meta.to_string()).unwrap();
    let prune = |args: &[&str], flag: &str| {
        let output = env
            .niles(&env.root, &["prune"])
            .args(args)
            .env(flag, "1")
            .output()
            .unwrap();
        assert_command_success("prune", &output);
        output
    };
    let dead = "TMUX_PANE_DEAD";
    let live = "TMUX_SESSION_EXISTS"; // The stub reports pane_dead=0.
    let apply = ["--apply", "--older-than", "0"];
    let runner = fs::File::open(&dir).unwrap();
    runner.try_lock().unwrap();
    assert!(stdout_of(&prune(&apply, dead)).is_empty());
    assert!(!marker.exists());
    drop(runner);
    let held = prune(&apply, live);
    assert!(!marker.exists(), "live pane recorded as inactive");
    assert!(stderr_of(&held).contains("live pane"));
    assert!(stderr_of(&prune(&[], dead)).contains("would record inactivity"));
    assert!(!marker.exists());
    prune(&apply, dead);
    assert!(marker.exists());
    assert_eq!(common::read_json(&record), meta);
    let age = |days| {
        common::edit_json(&marker, |value| {
            value["observed_at"] =
                serde_json::json!(Utc::now().checked_sub_signed(Duration::days(days)).unwrap());
        })
    };
    age(89);
    assert!(stdout_of(&prune(&apply, dead)).is_empty());
    age(91);
    assert!(stdout_of(&prune(&["--older-than", "120"], dead)).is_empty());
    // The parsed metadata is identical, but the publication bytes changed.
    atomic_write(&record, serde_json::to_string_pretty(&meta).unwrap()).unwrap();
    assert!(stderr_of(&prune(&apply, dead)).contains("inconsistent inactivity"));
    atomic_write(&record, meta.to_string()).unwrap();
    for flag in [
        "TMUX_PANE_UNCERTAIN",
        "TMUX_PANE_MISSING",
        "TMUX_PANE_EMPTY",
        live,
    ] {
        let held = prune(&apply, flag);
        assert!(
            stdout_of(&held).is_empty() && stderr_of(&held).contains(dir.to_str().unwrap()),
            "{flag}"
        );
        assert!(record.exists());
    }
    prune(&apply, dead);
    assert!(record.exists());
    age(91);
    assert!(stdout_of(&prune(&[], dead)).contains("would remove"));
    assert!(record.exists());
    prune(&["--apply"], dead);
    assert!(!dir.exists());
}
