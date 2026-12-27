use super::*;
use crate::herdr::Herdr;
use crate::watch::{Lead, WatchLog, spawn, start, tick as scoped_tick};
use std::sync::OnceLock;

#[test]
fn each_watcher_disarms_and_nudges_only_its_own_worker_in_either_order() {
    static HERDR: OnceLock<Herdr> = OnceLock::new();
    let herdr = HERDR.get_or_init(|| Herdr::new(Some("/fixture/herdr.sock".as_ref())).unwrap());
    for tmux_first in [true, false] {
        let root = workspace("session-owners");
        let mut leads = [
            (scope(&root), "tmux-job"),
            (
                Scope {
                    server: herdr,
                    ..scope(&root)
                },
                "herdr-job",
            ),
        ];
        write_worker(&root, "broken", "");
        atomic_write(worker_dir(&root, "broken").join("meta.json"), "{").unwrap();
        let armed = due_checkin();
        for (owner, id) in &leads {
            write_worker_in(
                &root,
                id,
                &format!("{WINDOW}{DONE}"),
                at(0),
                &format!("{}{}", owner.server.namespace(), owner.session),
            );
            armed.write(&worker_dir(&root, id)).unwrap();
        }
        if !tmux_first {
            leads.reverse();
        }

        let [first, second] = &leads;
        for ((owner, id), pending) in [(first, Some(second.1)), (second, None)] {
            let mut memory = WatchMemory::default();
            let mut sink = RecordingSink::default();
            scoped_tick(owner, at(1_060), &mut memory, &mut sink, &running()).unwrap();
            assert_eq!(sink.sent, [reported(id, "done")]);
            assert_eq!(Checkin::read(&worker_dir(&root, id)).unwrap(), None);
            if let Some(pending) = pending {
                let foreign = worker_dir(&root, pending);
                assert_eq!(Checkin::read(&foreign).unwrap(), Some(armed));
            }
            scoped_tick(owner, at(1_061), &mut memory, &mut sink, &running()).unwrap();
            assert!(!sink.notes.iter().any(|note| note.contains("broken")));
            assert_eq!(sink.attempts.len(), 1);
        }
        test_support::remove_workspace(&root).unwrap();
    }
}

#[test]
fn watcher_requires_a_recorded_pane_and_logs_its_target() {
    let session = temp_dir("pane-session");
    let root = workspace("pane-workspace");
    write_worker(&root, "impl", &format!("{WINDOW}{DONE}"));
    assert!(start(&session, &root, None, None).is_none());
    let log = WatchLog {
        path: session.join("watch.log"),
    };
    let target = Target::pane("%7").unwrap();
    drop(
        spawn(
            scope(&root),
            &log,
            Lead::Pane {
                target,
                composer: None,
            },
        )
        .unwrap(),
    );
    let notes = fs::read_to_string(log.path).unwrap();
    for phrase in [
        "recorded no lead pane",
        "watcher started: pane=%7",
        "watcher stopped: the foreground agent exited",
    ] {
        assert!(notes.contains(phrase), "{notes}");
    }
    test_support::remove_workspace(&root).unwrap();
}
