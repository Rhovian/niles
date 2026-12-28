use super::support::*;

#[test]
fn peek_quiet_disarms_only_after_a_successful_capture() {
    let env = TestEnv::new("niles-worker-peek-quiet");
    let dir = write_worker(&env.root, "worker", "niles:niles-worker", None, b"");
    for command in ["close", "cancel", "quiet"] {
        assert_failure_contains(command, &env.run(&[command, "worker"]), "launch UUID");
    }
    let denied = env.run(&["peek", "worker", "--quiet"]);
    assert_failure_contains("legacy peek", &denied, "launch UUID");
    assert!(stdout_of(&denied).is_empty());
    launch::publish(&dir);
    let checkin = dir.join("checkin");
    let arm = "deadline=2026-01-01T00:00:00Z\ndelay=300\nrecheck=backoff\narmed_len=0\n";
    let peek = |args: &[&str]| env.run(&[&["peek", "worker"][..], args].concat());
    assert_command_success("default peek", &peek(&[]));
    assert_command_success("full-history peek", &peek(&["--lines", "0"]));

    let log = env.tmux_log();
    assert!(
        log.lines()
            .any(|line| line == "capture-pane -p -t %1 -S -200")
    );
    assert!(log.lines().any(|line| line == "capture-pane -p -t %1 -S -"));

    atomic_write(&checkin, arm).unwrap();

    let lock = reservation_file(&env, serde_json::json!({"Worker": [env.root, "worker"]}));
    lock.lock().unwrap();
    for args in [
        ["cancel", "worker"].as_slice(),
        &["approve", "worker", "100", "yes"],
        &["peek", "worker", "--quiet"],
    ] {
        assert_failure_contains(args.first().unwrap(), &env.run(args), "is busy");
    }
    assert_failure_contains("capture during replacement", &peek(&[]), "is busy");
    assert_eq!(fs::read_to_string(&checkin).unwrap(), arm);

    drop(lock);
    let locks = || fs::read_dir(env.home.join(".niles/locks")).unwrap().count();
    let before = locks();
    assert_failure_contains("invalid", &env.run(&["cancel", "bad!"]), "worker id");
    assert_eq!(locks(), before);
    let quiet = peek(&["--quiet"]);
    assert_command_success("peek quiet", &quiet);
    assert_eq!(stdout_of(&quiet), "pane output\n");
    assert_eq!(stderr_of(&quiet), "quiet: worker\n");
    assert!(!checkin.exists());

    let repeated = peek(&["--quiet"]);
    assert_command_success("peek already quiet", &repeated);
    assert!(stderr_of(&repeated).contains("no check-in armed"));

    fs::create_dir(&checkin).unwrap();
    let failed_disarm = peek(&["--quiet"]);
    assert!(!failed_disarm.status.success());
    assert_eq!(stdout_of(&failed_disarm), "pane output\n");
    assert!(stderr_of(&failed_disarm).contains("failed to remove"));
    fs::remove_dir(&checkin).unwrap();

    atomic_write(&checkin, arm).unwrap();
    write_executable(
        &env.bin.join("tmux"),
        "#!/bin/sh\nprintf 'capture failed' >&2\nexit 1\n",
    );
    let failed = peek(&["--quiet"]);
    assert!(!failed.status.success());
    assert!(stderr_of(&failed).contains("capture failed"));
    assert_eq!(fs::read_to_string(&checkin).unwrap(), arm);
}
