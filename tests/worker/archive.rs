use super::support::*;
use std::os::unix::fs::MetadataExt;
use std::process::Command;

#[test]
fn respawn_is_isolated_and_report_uses_the_latest_archive() {
    let env = TestEnv::with_manifest("niles-worker-respawn-same-cwd", "codex");

    let spawn = || env.spawn("solo", &["reviewer", "FIRST"]);
    assert_command_success("first spawn", &spawn());

    let worker_dir = state_dir(&env.root).join("worker/reviewer");
    let brief = || fs::read_to_string(worker_dir.join("brief.md")).unwrap();
    let first_brief = brief();
    let meta = read_json(worker_dir.join("meta.json"));
    let generation = json_field(&meta, "/generation").as_str().unwrap();
    assert!(first_brief.contains(&format!("generation: {generation}\n")));
    assert_eq!(json_field(&meta, "/phase"), "active");
    let first = Path::new(
        first_brief
            .lines()
            .find_map(|line| line.strip_prefix("report_file: "))
            .unwrap(),
    );
    atomic_write(first, "first report\n").unwrap();
    let launch = Path::new(json_field(&meta, "/launch").as_str().unwrap());
    let check_layout = |dir: &Path| {
        let launch_dir = dir.join(generation);
        for (owner, other, names) in [
            (dir, launch_dir.as_path(), ["brief.md", "status.log"]),
            (launch_dir.as_path(), dir, ["launch.sh", "report.md"]),
        ] {
            for name in names {
                let path = owner.join(name);
                assert!(!other.join(name).try_exists().unwrap(), "duplicate {name}");
                let file = fs::symlink_metadata(&path).unwrap();
                assert!(
                    file.is_file() && file.nlink() == 1,
                    "expected one regular file at {path:?}"
                );
            }
        }
    };
    check_layout(&worker_dir);
    let delayed = env.root.join("delayed.sh");
    fs::copy(launch, &delayed).unwrap();
    let log = worker_dir.join("status.log");
    atomic_write(&log, "done: first\nclosed: exit\ngone: reported\n").unwrap();
    assert_success_contains("exit", &env.run(&["workers"]), r#""phase":"exited""#);
    let close = || env.run(&["close", "reviewer"]);
    assert_command_success("close first worker", &close());
    assert!(!worker_dir.exists());

    let archive_dir = latest_archive_dir(&env.root, "reviewer");
    check_layout(&archive_dir);
    let archived = fs::read_to_string(archive_dir.join(generation).join("report.md")).unwrap();
    assert_eq!(archived, "first report\n");

    // A backwards clock step must not make the previous report win.
    let name = archive_dir.file_name().unwrap().to_str().unwrap();
    let stamp = name.split('.').nth(1).unwrap();
    let future = name.replace(stamp, "20991231T235959000000000Z");
    fs::rename(&archive_dir, archive_dir.with_file_name(future)).unwrap();
    assert_command_success("respawn after close", &spawn());

    assert!(atomic_write(first, "late").is_err());
    let exit = Command::new("sh")
        .arg(delayed)
        .env("PATH", format!("{}:/bin", env.bin.display()))
        .output()
        .unwrap();
    assert_failure_contains("delayed launcher", &exit, "stale worker launch");
    assert!(fs::read(&log).unwrap().is_empty());
    // Some editors recreate missing parents when writing a stale brief's report.
    fs::create_dir_all(first.parent().unwrap()).unwrap();
    atomic_write(first, "late").unwrap();
    let root_report = worker_dir.join("report.md");
    atomic_write(&root_report, "wrong layout").unwrap();
    assert_failure_contains(
        "orphan report",
        &env.run(&["report", "reviewer"]),
        "no report found",
    );
    let mut stale = env.niles(&env.root, &["agent", "status", "failed", "late"]);
    stale.env("NILES_AGENT_DIR", &worker_dir);
    assert_failure_contains("unbound reporter", &stale.output().unwrap(), "generation");
    stale.env("NILES_AGENT_GENERATION", generation);
    assert_failure_contains(
        "stale reporter",
        &stale.output().unwrap(),
        "worker generation changed",
    );
    assert!(fs::read(log).unwrap().is_empty());
    assert_eq!(fs::read_to_string(root_report).unwrap(), "wrong layout");
    assert!(!worker_dir.join("final-pane.txt").exists());
    assert!(brief().contains("FIRST"));
    assert_ne!(brief(), first_brief);
    let done = env.niles(&env.root, &["agent", "status", "done", "second"]);
    assert_command_success(
        "current writer",
        &launch::submit_report(done, &worker_dir, "second report\n"),
    );
    assert_command_success("close second worker", &close());
    let report = env.run(&["report", "reviewer"]);
    assert_command_success("local archived report", &report);
    assert_eq!(stdout_of(&report), "second report\n");
    let stderr = stderr_of(&report);
    assert!(stderr.contains("serving archived report from"));
    assert!(stderr.contains("worker/archive/reviewer-"));
}

#[test]
fn worker_close_does_not_write_or_advertise_empty_final_pane() {
    let env = TestEnv::new("niles-worker-empty-pane-close");

    let dir = launch::worker(&env.root, "auth-fix", "niles:niles-auth-fix", None, b"");
    let mut command = env.niles(&env.root, &["close", "auth-fix"]);
    command.env("TMUX_WINDOWS", "niles-auth-fix\t0");
    let root = state_dir(&env.root).join("worker/archive");
    atomic_write(&root, "occupied").unwrap();
    assert!(!command.output().unwrap().status.success());
    assert!(!env.tmux_log().contains("kill-window"));
    fs::remove_file(root).unwrap();
    let status = dir.join("status.log");
    fs::remove_file(&status).unwrap();
    fs::create_dir(&status).unwrap();
    let refused = command.output().unwrap();
    assert_failure_contains("unwritable log", &refused, "failed to append");
    assert!(!env.tmux_log().contains("kill-window"));
    fs::remove_dir(&status).unwrap();
    atomic_write(status, "working: close requested").unwrap();
    let close = command.env("TMUX_CAPTURE_EMPTY", "1").output().unwrap();
    assert_command_success("close empty pane worker", &close);
    let stdout = stdout_of(&close);
    assert!(!stdout.contains("pane:"));
    let archive_dir = latest_archive_dir(&env.root, "auth-fix");
    assert!(!archive_dir.join("final-pane.txt").exists());
}

#[test]
fn quarantine_requires_an_unreadable_local_slot_and_unused_evidence_path() {
    use std::os::unix::fs::{MetadataExt, symlink};

    let env = TestEnv::with_manifest("niles-quarantine", "codex");
    let log = b"working: here\n";
    let dir = write_worker(&env.root, "-Job", "niles:niles--Job", None, log);
    let meta = dir.join("meta.json");
    let state = state_dir(&env.root);
    let root = state.with_file_name("@worker-quarantine");
    let evidence = root.join("-Job");
    let isolate = || env.run(&["quarantine", "--", "-Job"]);
    let refuse = |why| assert_failure_contains("quarantine", &isolate(), why);
    refuse("metadata is readable");
    let saved = fs::read(&meta).unwrap();
    fs::remove_file(&meta).unwrap();
    refuse("metadata is missing");
    atomic_write(&meta, saved).unwrap();
    edit_json(&meta, |record| record["id"] = "foreign".into());
    let original = fs::read(&meta).unwrap();
    let foreign = env.root.join("foreign");
    for parent in [&state, &state.join("worker")] {
        fs::rename(parent, &foreign).unwrap();
        symlink(&foreign, parent).unwrap();
        refuse("filesystem alias");
        fs::remove_file(parent).unwrap();
        fs::rename(&foreign, parent).unwrap();
    }
    symlink(&env.root, &root).unwrap();
    refuse("filesystem alias");
    fs::remove_file(&root).unwrap();
    fs::create_dir_all(&evidence).unwrap();
    refuse("evidence already exists");
    fs::remove_dir(&evidence).unwrap();
    let project = reservation_file(&env, serde_json::json!({"Project": env.root}));
    project.try_lock().unwrap();
    refuse("busy");
    project.unlock().unwrap();
    let worker = reservation_file(&env, serde_json::json!({"Worker": [env.root, "-Job"]}));
    worker.try_lock_shared().unwrap();
    refuse("busy");
    drop(worker);

    let inode = dir.metadata().unwrap().ino();
    project.try_lock_shared().unwrap();
    let result = isolate();
    drop(project);
    assert_success_contains("quarantine", &result, evidence.to_str().unwrap());
    assert!(stdout_of(&result).contains("may still exist"));
    assert!(stderr_of(&result).contains("ownership mismatch"));
    assert!(!dir.exists() && !env.root.join("tmux.log").exists());
    for id in ["-Job", "-job"] {
        let spawn = env.spawn("solo", &["--", id, "task"]);
        assert_failure_contains("reuse", &spawn, "reserved by quarantine");
    }
    register_project(&env, "local", &env.root);
    let prune = env.run(&["prune", "--older-than", "0", "--apply"]);
    assert_command_success("prune", &prune);
    assert_eq!(evidence.metadata().unwrap().ino(), inode);
    assert_eq!(fs::read(evidence.join("meta.json")).unwrap(), original);
    assert_eq!(fs::read(evidence.join("status.log")).unwrap(), log);
}
