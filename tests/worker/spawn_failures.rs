use super::support::*;
use serde_json::json;

#[test]
fn missing_agent_binary_leaves_no_worker_state() {
    let env = TestEnv::with_manifest("niles-worker-missing-binary", "claude");
    fs::remove_file(env.bin.join("claude")).unwrap();
    let output = env
        .spawn_command("solo", &["missing-cli", "Check", "setup"])
        .env("PATH", &env.bin)
        .output()
        .unwrap();

    assert_failure_contains(
        "missing agent binary",
        &output,
        "agent binary claude not found on PATH",
    );
    assert!(!state_dir(&env.root).join("worker/missing-cli").exists());
}

#[test]
fn spawn_window_failure_cleans_partial_worker_and_allows_respawn() {
    let env = TestEnv::with_manifest("niles-worker-failed-spawn", "claude");

    let dir = state_dir(&env.root).join("worker/auth-fix");
    let exclusive: fn(&fs::File) -> _ = fs::File::try_lock;
    let shared = fs::File::try_lock_shared;
    for (key, lock) in [
        (json!({"Project": env.root}), exclusive),
        (json!({"Worker": [env.root, "auth-fix"]}), shared),
    ] {
        let reservation = reservation_file(&env, key);
        lock(&reservation).unwrap();
        let output = env.spawn("solo", &["auth-fix", "Fix"]);
        assert_failure_contains("reserved spawn", &output, "busy");
        assert!(!dir.exists());
    }
    fs::create_dir_all(&dir).unwrap();
    atomic_write(dir.join("report.md"), "unpublished").unwrap();
    atomic_write(dir.with_extension("json"), r#"{"id":"auth-fix"}"#).unwrap();
    let workers = env.run(&["workers"]);
    assert_command_success("workers ignores leftovers", &workers);
    assert_eq!(stdout_of(&workers), "{\"workers\":[]}\n");
    let tag = "@niles-worker-id";
    for (key, value, fail_kill, cause) in [
        ("TMUX_FAIL_NEW_WINDOW", "1", false, "create window failed"),
        ("TMUX_FAIL_TAG", tag, false, "tag failed"),
        ("TMUX_FAIL_TAG", tag, true, "kept worker auth-fix"),
    ] {
        let failed = env
            .spawn_command("solo", &["auth-fix", "Fix", "auth"])
            .env(key, value)
            .env("TMUX_FAIL_KILL_WINDOW", if fail_kill { "1" } else { "0" })
            .output()
            .unwrap();
        assert_failure_contains("failed spawn", &failed, cause);
        if fail_kill {
            let listing = env.run(&["workers"]);
            assert_success_contains("unconfirmed launch", &listing, r#""phase":"published""#);
            let wait = env.run(&["wait", "--timeout", "0"]);
            assert_success_contains("interrupted launch", &wait, "auth-fix gone:");
            assert_command_success("close retained worker", &env.run(&["close", "auth-fix"]));
            continue;
        }
        assert!(!dir.exists());
        let report = env.run(&["report", "auth-fix"]);
        assert_failure_contains("unpublished", &report, "no live worker or archive");
        let peek = run_bare(&env.root, &["peek", "auth-fix"]);
        assert_failure_contains("peek failed spawn", &peek, "unknown worker id 'auth-fix'");
    }

    let log = env.tmux_log();
    assert!(log.contains("new-window -d -t =niles-test-session: -n niles-auth-fix"));
    assert!(log.contains(" @niles-worker-id auth-fix"));
    assert!(log.contains("kill-window -t =niles-test-session:=niles-auth-fix"));

    let hook = r#""$NILES_TEST_BIN" wait --timeout 0; echo $? > wait-code"#;
    let respawn = env
        .spawn_command("solo", &["auth-fix", "Fix", "auth"])
        .env("TMUX_NEW_WINDOW_HOOK", hook)
        .env("NILES_TEST_BIN", env!("CARGO_BIN_EXE_niles"))
        .output()
        .unwrap();
    assert_command_success("respawn", &respawn);
    assert!(dir.join("meta.json").is_file());
    let code = fs::read_to_string(env.root.join("wait-code")).unwrap();
    assert_eq!(
        code, "22\n",
        "wait must not declare a launching worker gone"
    );
}
