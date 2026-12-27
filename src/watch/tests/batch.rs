use super::*;
use crate::store::{self, atomic_write};
use crate::test_support;
use crate::wait::{self, Outcome};
use crate::wake::WakeKind;

#[test]
fn reports_disarm_and_partial_wait_leaves_the_next_wake_pending() {
    let (root, mut memory) = one_worker("partial-wait", Some(due_checkin()));
    memory.reports_only = true;
    let mut sink = RecordingSink::default();
    append_log(
        &root,
        "impl",
        &format!("attention: approve\n{DONE}closed: exited\n"),
    );
    let mut check = |memory: &mut WatchMemory, expected: &[String]| {
        sink.sent.clear();
        tick(&root, at(1060), memory, &mut sink, &running()).unwrap();
        assert_eq!(sink.sent, expected);
    };
    let done = [reported("impl", "done")];
    let mut pane = WatchMemory::default();
    check(&mut memory, &done);
    assert!(!worker_dir(&root, "impl").join("checkin").exists());
    check(&mut memory, &[]);
    check(&mut pane, &[reported("impl", "closed")]);
    let wait = |ack| wait::wait(&root, Duration::ZERO, Duration::ZERO, ack).unwrap();
    let batch = |ack, line: &str| {
        match wait(ack) {
            Outcome::Wake { wakes, ack } => {
                assert_eq!(wakes, [line]);
                Some(ack)
            }
            Outcome::Superseded | Outcome::Timeout { .. } => None,
        }
        .expect("expected a wake")
    };
    let ack = batch(None, "impl attention: approve");
    check(&mut memory, &done);
    check(&mut pane, &done);
    let ack = batch(Some(ack), "impl done: shipped");
    assert!(matches!(wait(Some(ack)), Outcome::Timeout { .. }));
    check(&mut memory, &[]);
    check(&mut pane, &[]);
    append_log(&root, "impl", DONE);
    check(&mut memory, &done);
    test_support::remove_workspace(&root).unwrap();
}

#[test]
fn a_replacement_worker_is_new_even_without_an_empty_tick() {
    let (root, mut memory) = one_worker("replaced", None);
    memory.reports_only = true;
    let mut sink = RecordingSink::default();
    test_support::replace_generation(&worker_dir(&root, "impl"), "active");
    append_log(&root, "impl", DONE);
    tick(&root, at(1000), &mut memory, &mut sink, &running()).unwrap();
    let dir = worker_dir(&root, "impl");
    atomic_write(dir.join("status.log"), "closed: agent exited (status 1)\n").unwrap();
    let mut exiting = worker_snapshot(&root).unwrap();
    let fresh = armed_checkin(300, 0, at(1001));
    for gap in [false, true] {
        fs::remove_dir_all(&dir).unwrap();
        if gap {
            tick(&root, at(1001), &mut memory, &mut sink, &running()).unwrap();
        }
        write_worker(&root, "impl", WINDOW);
        test_support::replace_generation(&dir, "active");
        if !gap {
            fresh.write(&dir).unwrap();
            wait::check_exit(&root, exiting.first_mut().unwrap()).unwrap();
            assert!(!dir.join("status.cursor").exists());
            let checkins = read_checkins(&exiting, &mut sink);
            let plan = memory.plan(&exiting, &checkins, at(1001)).unwrap();
            apply(&plan, &mut memory, &mut sink, at(1001), &running()).unwrap();
            assert_eq!(Checkin::read(&dir).unwrap(), Some(fresh));
        }
        append_log(&root, "impl", DONE);
        sink.sent.clear();
        tick(&root, at(1002), &mut memory, &mut sink, &running()).unwrap();
        assert_eq!(sink.sent, [reported("impl", "done")], "gap={gap}");
    }
    test_support::remove_workspace(&root).unwrap();
}

#[test]
fn mixed_batch_commits_all_items_only_after_one_successful_send() {
    let root = workspace("mixed-batch");
    for id in ["a", "b", "c", "d"] {
        write_worker(&root, id, WINDOW);
    }
    let mut memory = WatchMemory::at_start(&worker_snapshot(&root).unwrap());
    append_log(&root, "a", DONE);
    append_log(&root, "b", "blocked: choose\n");
    let checkin = due_checkin();
    for id in ["c", "d"] {
        checkin.write(&worker_dir(&root, id)).unwrap();
    }
    let mut sink = RecordingSink {
        fail: true,
        activity: Some(SessionState::Starting),
        ..RecordingSink::default()
    };
    tick(&root, at(1_300), &mut memory, &mut sink, &running()).unwrap();
    assert_eq!(sink.attempts.len(), 1);
    assert!(sink.sent.is_empty());
    for id in ["c", "d"] {
        assert_eq!(
            Checkin::read(&worker_dir(&root, id)).unwrap(),
            Some(checkin)
        );
    }
    sink.fail = false;
    tick(&root, at(1_301), &mut memory, &mut sink, &running()).unwrap();
    assert_eq!(sink.attempts.len(), 2);
    assert_eq!(
        sink.sent,
        [
            "niles: a reported (done), b reported (blocked), no report from c, no report from d — check workers"
        ]
    );
    for id in ["c", "d"] {
        assert!(
            Checkin::read(&worker_dir(&root, id))
                .unwrap()
                .unwrap()
                .deadline
                > checkin.deadline
        );
    }
    tick(&root, at(1_302), &mut memory, &mut sink, &running()).unwrap();
    assert_eq!(sink.attempts.len(), 2);
    test_support::remove_workspace(&root).unwrap();
}

#[test]
fn reports_that_accumulate_behind_a_composer_draft_land_in_one_line() {
    let root = workspace("draft-batch");
    for id in ["a", "b"] {
        write_worker(&root, id, WINDOW);
    }
    let mut memory = WatchMemory::at_start(&worker_snapshot(&root).unwrap());
    let mut sink = RecordingSink {
        typed: true,
        ..RecordingSink::default()
    };
    append_log(&root, "a", DONE);
    tick(&root, at(1_000), &mut memory, &mut sink, &running()).unwrap();
    append_log(&root, "b", DONE);
    tick(&root, at(1_001), &mut memory, &mut sink, &running()).unwrap();
    assert!(sink.attempts.is_empty());
    sink.typed = false;
    tick(&root, at(1_002), &mut memory, &mut sink, &running()).unwrap();
    assert_eq!(
        sink.sent,
        ["niles: a reported (done), b reported (done) — check workers"]
    );
    test_support::remove_workspace(&root).unwrap();
}

#[test]
fn workspace_wait_suppresses_all_reports_but_due_checkins_still_land() {
    let root = workspace("wait-batch");
    for id in ["a", "b", "c", "d", "pending"] {
        write_worker(&root, id, WINDOW);
    }
    let mut memory = WatchMemory::at_start(&worker_snapshot(&root).unwrap());
    for id in ["a", "b"] {
        append_log(&root, id, DONE);
    }
    let checkin = due_checkin();
    checkin.write(&worker_dir(&root, "c")).unwrap();
    let pending = worker_dir(&root, "pending");
    test_support::replace_generation(&pending, "published");
    // Observe the cursor claim without contacting a live multiplexer.
    let _resume = cursor::lock_exclusive(&cursor::resume_lock_path(&pending)).unwrap();
    let wait = fs::File::create(store::workers_dir(&root).unwrap().join("wait.running")).unwrap();
    wait.lock_shared().unwrap();
    append_log(&root, "d", "blocked: click OK\n");
    let mut sink = RecordingSink {
        activity: Some(SessionState::Starting),
        ..RecordingSink::default()
    };
    tick(&root, at(1_300), &mut memory, &mut sink, &running()).unwrap();
    assert_eq!(sink.sent, ["niles: no report from c — check workers"]);
    assert!(!cursor::cursor_path(&pending).exists());
    // Model a concurrent fork retaining the same open file description until exec.
    let inherited = wait.try_clone().unwrap();
    // flock(2): dup/fork share a lock; closing one descriptor need not release it.
    wait.unlock().unwrap();
    drop(wait);
    tick(&root, at(1_301), &mut memory, &mut sink, &running()).unwrap();
    assert_eq!(
        sink.sent,
        [
            "niles: no report from c — check workers",
            "niles: a reported (done), b reported (done), d reported (blocked) — check workers"
        ]
    );
    assert!(cursor::cursor_path(&pending).exists());
    drop(inherited);
    test_support::remove_workspace(&root).unwrap();
}

#[test]
fn watch_log_batches_feed_one_telemetry_report_per_worker() {
    let root = workspace("log-batch");
    atomic_write(root.join("watch.log"), concat!(
        "2026-01-02T03:04:05Z nudged single: niles: single reported (done) — check workers\n",
        "2026-01-02T03:04:06Z nudged a,b,c: niles: a reported (blocked), no report from b, c reported (failed) — check workers\n",
        "not a report\n",
    )).unwrap();
    let events = super::super::delivered_reports(&root).unwrap();
    assert_eq!(
        events
            .iter()
            .map(|(_, id, kind)| (id.as_str(), *kind))
            .collect::<Vec<_>>(),
        [
            ("single", WakeKind::Done),
            ("a", WakeKind::Blocked),
            ("c", WakeKind::Failed)
        ]
    );
    test_support::remove_workspace(&root).unwrap();
}
