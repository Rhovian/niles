use super::support::*;

#[test]
fn report_prints_worker_report_file() {
    let workspace = temp_workspace("niles-worker-report");

    let worker_dir = write_worker(&workspace, "auth-fix", "niles:niles-auth-fix", None, b"");
    atomic_write(worker_dir.join("final-pane.txt"), "pane tail\n").unwrap();

    let report = run_bare(&workspace, &["report", "auth-fix"]);
    assert_failure_contains(
        "missing report",
        &report,
        "no report found for worker 'auth-fix'",
    );
    assert!(stdout_of(&report).is_empty());
    let stderr = stderr_of(&report);
    assert!(stderr.contains("worker/auth-fix/report.md"));
    assert!(stderr.contains("final pane snapshot is available"));

    let body = "# Findings\n\n- durable content\n";
    atomic_write(worker_dir.join("report.md"), body).unwrap();

    let report = run_bare(&workspace, &["report", "auth-fix"]);
    assert_command_success("report", &report);
    assert_eq!(stdout_of(&report), body);
}

#[test]
fn report_skips_prefix_sibling_worker_archive() {
    let workspace = temp_workspace("niles-worker-prefix-archive");
    let archive_root = state_dir(&workspace).join("worker/archive");
    for len in [180, 255] {
        let long = "a".repeat(len);
        let dir = write_worker(&workspace, &long, "invalid", None, b"");
        atomic_write(dir.join("report.md"), "long").unwrap();
        assert_command_success("archive long id", &run_bare(&workspace, &["close", &long]));
        assert_eq!(stdout_of(&run_bare(&workspace, &["report", &long])), "long");
    }
    let worker_archive = archive_root.join("a-20260705T120000000000Z");
    let sibling_archive = archive_root.join("a-fs-20260705T130000000000Z");
    fs::create_dir_all(&worker_archive).unwrap();
    fs::create_dir_all(&sibling_archive).unwrap();
    atomic_write(worker_archive.join("report.md"), "short worker report\n").unwrap();
    atomic_write(sibling_archive.join("report.md"), "sibling worker report\n").unwrap();

    atomic_write(worker_archive.join("meta.json"), "{").unwrap();
    let report = run_bare(&workspace, &["report", "a"]);

    assert_command_success("prefix sibling archived report", &report);
    assert!(stderr_of(&report).contains("launch identity unknown"));
    assert_eq!(stdout_of(&report), "short worker report\n");
}
