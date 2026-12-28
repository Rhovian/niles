use super::*;

#[test]
fn session_activity_lifecycle_requires_a_record_and_a_live_pane() {
    let fixture = fixture("niles-session-lifecycle");
    assert_command_success("spawn", &fixture.spawn("impl", None));
    let meta = read_json(fixture.worker_file("impl", "meta.json"));
    let id = meta.pointer("/session_link/session_id").unwrap();
    let session = id.as_str().unwrap();
    let workers = |dead: bool| {
        let output = fixture
            .env
            .niles(&fixture.env.root, &["workers"])
            .env("TMUX_WINDOWS", format!("niles-impl\t{}", u8::from(dead)))
            .output()
            .unwrap();
        assert_command_success("workers", &output);
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        value.pointer("/workers/0/state").unwrap().clone()
    };
    assert_eq!(workers(false), "starting");
    let store = fixture.env.home.join(".claude/projects/project");
    fs::create_dir_all(&store).unwrap();
    let path = store.join(format!("{session}.jsonl"));
    atomic_write(&path, "").unwrap();
    assert_eq!(workers(false), "starting");
    let turn = serde_json::json!({"type":"assistant","timestamp":chrono::Utc::now(),"message":{
        "id":"working","usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0},"stop_reason":"tool_use","content":[]}});
    atomic_write(&path, format!("{turn}\n")).unwrap();
    assert_eq!(workers(false), "working");
    assert_eq!(workers(true), "waiting");
    edit_json(fixture.worker_file("impl", "meta.json"), |meta| {
        meta.as_object_mut().unwrap().remove("execution").unwrap();
    });
    assert_eq!(workers(false), "unknown");
}

#[test]
fn session_activity_missing_after_one_interval_reports_unknown_once() {
    let fixture = fixture("niles-session-unknown");
    assert_command_success("spawn", &fixture.spawn("impl", None));
    let path = fixture.worker_file("impl", "meta.json");
    let deadline = chrono::Utc::now() - chrono::TimeDelta::seconds(1);
    edit_json(&path, |meta| {
        meta["created_at"] = (deadline - chrono::TimeDelta::seconds(300))
            .to_rfc3339()
            .into();
        meta["starting_until"] = deadline.to_rfc3339().into();
    });
    atomic_write(
        fixture.checkin_path("impl"),
        format!(
            "deadline={}\ndelay=300\nrecheck=backoff\narmed_len=0\n",
            deadline.to_rfc3339()
        ),
    )
    .unwrap();
    for (id, prior) in [("lost", ""), ("prior", "done: shipped\n")] {
        assert_command_success("spawn", &fixture.spawn(id, None));
        atomic_write(
            fixture.status_log(id),
            format!("{prior}closed: agent exited (status 1)\n"),
        )
        .unwrap();
    }
    write_executable(&fixture.env.bin.join("claude"), "#!/bin/sh\nsleep 3\n");
    let output = fixture
        .env
        .niles(&fixture.env.root, &["start"])
        .env(
            "TMUX_WINDOWS",
            "niles-impl\t0\nniles-lost\t1\nniles-prior\t1",
        )
        .env("TMUX_PANE", "%9")
        .env("TMUX_PANE_FILE", &fixture.pane_file)
        .output()
        .unwrap();
    assert_command_success("lead", &output);
    assert_eq!(
        fs::read_to_string(fixture.status_log("impl")).unwrap(),
        "blocked: session state unknown (claude:sonnet): session activity unavailable after one check-in interval\n"
    );
    assert!(!fixture.checkin_path("impl").exists());
    let log = fixture.env.tmux_log();
    let digest = "niles: impl reported (blocked), lost reported (gone) — check workers";
    assert_eq!(log.matches("niles: ").count(), 1, "{log}");
    assert!(log.contains(digest), "{log}");
}
