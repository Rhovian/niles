use super::support::*;

#[test]
fn report_prints_worker_report_file() {
    let env = TestEnv::new("niles-worker-report");
    let worker_dir = write_worker(&env.root, "auth-fix", "niles:niles-auth-fix", None, b"");
    atomic_write(worker_dir.join("final-pane.txt"), "pane tail\n").unwrap();
    let read = || env.run(&["report", "auth-fix"]);
    let path = worker_dir.join("meta.json");
    assert_failure_contains("legacy report", &read(), "historical baseline");
    atomic_write(&path, launch::replacement_meta(&path).to_string()).unwrap();
    atomic_write(worker_dir.join("report.md"), "Wave 1").unwrap();
    let missing = || {
        let report = read();
        assert_failure_contains("Wave 1", &report, "no report found for worker 'auth-fix'");
        assert!(stderr_of(&report).contains("final pane snapshot is available"));
        assert!(stdout_of(&report).is_empty());
    };
    missing();
    let archive = state_dir(&env.root).join("worker/archive");
    fs::create_dir_all(&archive).unwrap();
    let archived = archive.join("auth-fix-20000101T000000000000000Z");
    fs::rename(worker_dir, archived).unwrap();
    missing();
}

#[test]
fn report_skips_prefix_sibling_worker_archive() {
    let env = TestEnv::new("niles-worker-prefix-archive");
    for id in ["a".repeat(180), "a".repeat(255), "a".into(), "a-fs".into()] {
        let dir = write_worker(&env.root, &id, "niles:worker", None, b"");
        let generation = launch::publish(&dir);
        atomic_write(dir.join(generation).join("report.md"), &id).unwrap();
        assert_eq!(stdout_of(&env.run(&["report", &id])), id);
        assert_command_success("archive", &env.run(&["close", &id]));
        assert_eq!(stdout_of(&env.run(&["report", &id])), id);
    }
    assert_eq!(stdout_of(&env.run(&["report", "a"])), "a");
}
