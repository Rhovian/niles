use super::support::*;

#[test]
fn report_prints_worker_report_file() {
    let env = TestEnv::new("niles-worker-report");

    let worker_dir = write_worker(&env.root, "auth-fix", "niles:niles-auth-fix", None, b"");
    atomic_write(worker_dir.join("final-pane.txt"), "pane tail\n").unwrap();

    let read = || env.run(&["report", "auth-fix"]);
    let path = worker_dir.join("meta.json");
    assert_failure_contains("legacy report", &read(), "historical baseline");
    let meta = launch::replacement_meta(&path);
    atomic_write(&path, meta.to_string()).unwrap();
    atomic_write(worker_dir.join("report.md"), "Wave 1").unwrap();
    let report = read();
    assert_failure_contains(
        "missing report",
        &report,
        "no report found for worker 'auth-fix'",
    );
    assert!(stdout_of(&report).is_empty());
    assert!(stderr_of(&report).contains("final pane snapshot is available"));
    assert_command_success("archive Wave 1", &env.run(&["close", "auth-fix"]));
    assert_failure_contains("archived Wave 1", &read(), "no report found");
}

#[test]
fn report_skips_prefix_sibling_worker_archive() {
    let workspace = temp_workspace("niles-worker-prefix-archive");
    for id in ["a".repeat(180), "a".repeat(255), "a".into(), "a-fs".into()] {
        let dir = write_worker(&workspace, &id, "invalid", None, b"");
        let generation = launch::publish(&dir);
        atomic_write(dir.join(generation).join("report.md"), &id).unwrap();
        assert_eq!(stdout_of(&run_bare(&workspace, &["report", &id])), id);
        assert_command_success("archive", &run_bare(&workspace, &["close", &id]));
        assert_eq!(stdout_of(&run_bare(&workspace, &["report", &id])), id);
    }
    let report = run_bare(&workspace, &["report", "a"]);
    assert_eq!(stdout_of(&report), "a");
}
