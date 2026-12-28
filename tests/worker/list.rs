use super::support::*;

#[test]
fn workers_prints_complete_json_for_readable_and_unreadable_workers() {
    let env = TestEnv::new("niles-workers-json");
    let readable = write_worker(
        &env.root,
        "a-readable",
        "niles:niles-a-readable",
        Some("json"),
        b"working: first\ndone: complete\n",
    );
    atomic_write(
        readable.join("checkin"),
        "deadline=2026-02-03T04:05:06Z\ndelay=300\nrecheck=backoff\narmed_len=0\n",
    )
    .unwrap();
    let log = b"closed: exited\n\ndone: partial";
    let clear = write_worker(&env.root, "b-clear", "old:niles-b-clear", None, log);
    let broken = write_corrupt_worker_fixture(&env.root, "z-unreadable");

    let a = launch::publish(&readable);
    let b = launch::publish(&clear);
    let root = env.root.display();
    let panes = format!(
        "niles\tniles-a-readable\t%1\t0\t{root}\ta-readable\tenv NILES_WORKER_LAUNCH={a} sh\t@1\t11\nold\tmoved\t%2\t0\t{root}\tb-clear\tenv NILES_WORKER_LAUNCH={b} sh\t@2\t12"
    );
    let output = env
        .niles(&env.root, &["workers"])
        .env("TMUX_PANES", panes)
        .output()
        .unwrap();

    assert_command_success("workers", &output);
    assert_eq!(env.tmux_log().matches("list-panes -a").count(), 1);
    let metadata_path = broken.join("meta.json");
    let context = format!("failed to parse {}", metadata_path.display());
    let cause = "missing field `skill` at line 4 column 1";
    let hint = "niles quarantine z-unreadable";
    assert!(stderr_of(&output).contains(hint));
    let wait = env.run(&["wait", "--timeout", "0"]);
    assert_failure_contains("wait blocked", &wait, hint);
    assert!(wait.stdout.is_empty());
    let close = env.run(&["close", "z-unreadable"]);
    assert!(stderr_of(&close).contains(hint));
    assert_failure_contains("close unreadable worker", &close, &context);
    assert!(stderr_of(&close).contains(cause));
    let error = serde_json::to_string(&format!("to isolate unreadable metadata without stopping the worker, run `{hint}`: {context}: {cause}")).unwrap();
    assert_eq!(
        stdout_of(&output),
        format!(
            "{{\"workers\":[{{\"id\":\"a-readable\",\"generation\":\"{a}\",\"phase\":\"active\",\"skill\":\"worker\",\"agent\":\"codex\",\"tree\":null,\"task_label\":\"json\",\"started_at\":\"2026-01-02T03:04:05Z\",\"window\":{{\"state\":\"live\"}},\"wake\":\"pending\",\"last_status\":\"done: complete\",\"state\":\"waiting\",\"checkin\":{{\"deadline\":\"2026-02-03T04:05:06Z\"}},\"error\":null}},{{\"id\":\"b-clear\",\"generation\":\"{b}\",\"phase\":\"exited\",\"skill\":\"worker\",\"agent\":\"codex\",\"tree\":null,\"task_label\":null,\"started_at\":\"2026-01-02T03:04:05Z\",\"window\":{{\"state\":\"orphan-recovered\",\"target\":\"old:moved\"}},\"wake\":\"clear\",\"last_status\":\"closed: exited\",\"state\":\"waiting\",\"checkin\":null,\"error\":null}},{{\"id\":\"z-unreadable\",\"generation\":null,\"phase\":\"unreadable\",\"skill\":null,\"agent\":null,\"tree\":null,\"task_label\":null,\"started_at\":null,\"window\":null,\"wake\":null,\"last_status\":null,\"state\":null,\"checkin\":null,\"error\":{error}}}]}}\n"
        )
    );
    atomic_write(broken.join("report.md"), "ready").unwrap();
    let generation = uuid::Uuid::new_v4().to_string();
    let as_worker = |args: &[&str]| {
        env.niles(&env.root, args)
            .env("NILES_AGENT_DIR", &broken)
            .env("NILES_AGENT_GENERATION", &generation)
            .output()
            .unwrap()
    };
    for kind in ["done", "working"] {
        let failed = as_worker(&["agent", "status", kind, "update"]);
        assert_failure_contains(kind, &failed, cause);
        assert!(!stderr_of(&failed).contains("niles quarantine"));
    }
    let isolate = ["quarantine", "z-unreadable"];
    assert_failure_contains("self-quarantine", &as_worker(&isolate), "lead");
    assert_command_success("isolate", &env.run(&isolate));
    let resumed = env.run(&["wait", "--timeout", "0"]);
    assert_success_contains("retry wait", &resumed, "a-readable done: complete");
}
