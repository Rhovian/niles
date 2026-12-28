use super::*;
use std::os::unix::fs::OpenOptionsExt;

#[test]
fn headless_lead_wakes_once_for_reports_still_pending_after_a_turn() {
    let env = TestEnv::with_manifest("headless-lead", "codex");
    write_executable(&env.bin.join("codex-acp"), PEER);
    let mut lead = Running::spawn(
        env.niles(&env.root, &["start", "--keep-skills"])
            .args(["--mode", "headless", "--billing", "subscription"])
            .env_remove("TMUX_PANE")
            .env("NILES_TEST_BINARY", env!("CARGO_BIN_EXE_niles")),
    );
    let state = state_dir(&env.root);
    let workers = state.join("worker");
    let probe = workers.join("probe/checkin");
    wait_until(&probe, || probe.exists().then_some(()));
    let mut sessions = fs::read_dir(state.join("sessions")).unwrap();
    let session = sessions.next().unwrap().unwrap().path();
    let lead_meta = read_json(session.join("session.json"));
    assert_eq!(json_field(&lead_meta, "/execution/billing"), "subscription");
    assert_eq!(
        json_field(&lead_meta, "/execution/capabilities/attention"),
        true
    );
    // Check-ins are read after the snapshot at every worker age. Hold EOF
    // on a one-shot pipe until the turn or concurrent wait has completed.
    fs::remove_file(&probe).unwrap();
    let pause = || {
        assert!(
            Command::new("mkfifo")
                .arg(&probe)
                .status()
                .unwrap()
                .success()
        );
        let mut writer = fs::File::options();
        writer.write(true).custom_flags(libc::O_NONBLOCK);
        let mut pipe = wait_until(&probe, || match writer.open(&probe) {
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => None,
            result => Some(result.unwrap()),
        });
        fs::remove_file(&probe).unwrap();
        pipe.write_all(b"deadline=2020-01-01T00:00:00Z\ndelay=300\nrecheck=backoff\narmed_len=0\n")
            .unwrap();
        pipe
    };
    let report = |id: &str| {
        let dir = workers.join(id);
        assert!(dir.join("checkin").exists());
        let command = env.niles(&env.root, &["agent", "status", "done", "private detail"]);
        assert_command_success(id, &launch::submit_report(command, &dir, "result"));
    };
    let windows =
        "niles-a\t0\nniles-b\t0\nniles-late\t0\nniles-next\t0\nniles-lost\t0\nniles-probe\t0";
    let wait = |args: &[&str]| {
        env.niles(&env.root, &["wait", "--timeout", "0"])
            .args(args)
            .env("TMUX_WINDOWS", windows)
            .output()
            .unwrap()
    };
    wait_for_turn(&session, json!({"Idle": "EndTurn"}));
    report("job");
    wait_for_turn(&session, json!("RequiresAction"));

    let report_while_busy = |id: &str| {
        report(id);
        let checkin = workers.join(id).join("checkin");
        wait_until(&checkin, || (!checkin.exists()).then_some(()));
    };
    let batch = |args: &[&str], expected: &[&str]| {
        let output = wait(args);
        assert_command_success("wait", &output);
        let batch = wake_batch(&output);
        let wakes: Vec<_> = batch
            .wakes
            .lines()
            .map(|line| line.split_once(':').unwrap().0)
            .collect();
        assert_eq!(wakes, expected);
        batch.ack
    };
    report_while_busy("read");
    let ack = batch(&[], &["job done", "read done"]);
    report_while_busy("a");
    report_while_busy("b");
    // Give the silent probe its own idle conversation before the due check-in.
    let slot = workers.join("probe");
    let mut record = read_json(slot.join("meta.json"));
    *record.get_mut("execution").unwrap() = json_field(&lead_meta, "/execution").clone();
    let generation = json_field(&record, "/generation");
    let opening = json!({"role":"user","binding":{"session":"probe","generation":generation},"content":{"type":"text","text":"task"}});
    atomic_write(slot.join("transcript.jsonl"), format!("{opening}\n")).unwrap();
    atomic_write(slot.join("acp-state.json"), r#"{"session":"probe","assignment_submitted":true,"capabilities":{"cancel":true,"resume":true,"attention":true},"turn":{"state":{"Idle":"EndTurn"}}}"#).unwrap();
    atomic_write(slot.join("meta.json"), record.to_string()).unwrap();
    let busy = pause();
    report("late");
    writeln!(lead.0.stdin.as_mut().unwrap(), "ordinary\n:approve 100 yes").unwrap();
    wait_for_turn(&session, json!({"Idle": "MaxTokens"}));
    drop(busy);
    wait_for_turn(&session, json!({"Idle": "MaxTurnRequests"}));

    // Leave the delivered batch unread through a complete idle tick.
    drop(pause());
    let before = pause();
    report("next");
    drop(before);
    // Publish and acknowledge a fresh report after the idle snapshot.
    let during = pause();
    let ack = batch(
        &["--ack", &ack],
        &["a done", "b done", "late done", "next done"],
    );
    assert_eq!(wait(&["--ack", &ack]).status.code(), Some(22));
    // Closure requests a liveness check. The independent pane scan confirms the exit.
    let inventory = env.root.join("tmux.log.replaced");
    atomic_write(&inventory, "other\tshell\t%0\t0\t\t\t\t@0\t1\n").unwrap();
    append_status(&workers.join("next/status.log"), b"closed: exited\n");
    append_status(
        &workers.join("lost/status.log"),
        b"closed: agent exited (status 1)\n",
    );
    drop(during);
    drop(pause());
    drop(pause());
    drop(lead);
    let calls = fs::read_to_string(env.root.join("peer.log")).unwrap();
    assert_eq!(calls.matches("session/new").count(), 1);
    let prompts: Vec<_> = calls
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|message| message.pointer("/params/prompt/0/text").cloned())
        .skip(1)
        .collect();
    assert_eq!(
        prompts,
        [
            "niles: job reported (done) — check workers",
            "ordinary",
            "niles: a reported (done), b reported (done), late reported (done) — check workers",
            "niles: lost reported (gone) — check workers",
        ]
    );
    fs::remove_file(inventory).unwrap();
    batch(&[], &["lost gone"]);
}
