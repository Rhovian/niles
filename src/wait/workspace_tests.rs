use super::*;
use crate::store::atomic_write;
use crate::telemetry::SessionLink;
use crate::test_support::{self, TempDir, remove_workspace, write_worker_meta};
use crate::wait;
use std::io::Write;

struct Fixture {
    workspace: TempDir,
    dir: Utf8PathBuf,
    targets: BTreeMap<String, Target>,
    output: Vec<u8>,
}

impl Fixture {
    fn poll(&mut self) -> Result<bool> {
        let wakes = poll_workers(&self.workspace, &mut self.targets)?;
        let delivered = !wakes.is_empty();
        for (line, receipt) in wakes {
            writeln!(self.output, "{line}")?;
            receipt.acknowledge(&self.workspace)?;
        }
        Ok(delivered)
    }

    fn append(&self, text: &str) {
        fs::OpenOptions::new()
            .append(true)
            .open(self.dir.join("status.log"))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        remove_workspace(&self.workspace).unwrap();
    }
}

fn fixture(label: &str, log: &str) -> Fixture {
    let workspace = test_support::temp_dir(label);
    write_worker_meta(
        &workspace,
        "worker",
        "unresolved",
        "2026-01-02T03:04:05Z".parse().unwrap(),
        None,
    );
    let dir = store::workers_dir(&workspace).unwrap().join("worker");
    atomic_write(dir.join("status.log"), log).unwrap();
    Fixture {
        workspace,
        dir,
        targets: BTreeMap::new(),
        output: Vec::new(),
    }
}

#[test]
fn repeated_polls_retain_scan_offsets_without_persisting_unprinted_lines() {
    let log = "working: busy\n".repeat(10_000);
    let mut f = fixture("wait-scanned", &log);
    assert!(!f.poll().unwrap());
    assert_eq!(f.targets.get("worker").unwrap().scanned, log.len() as u64);
    assert_eq!(fs::read_to_string(f.dir.join("status.cursor")).unwrap(), "");

    // Make a re-read of the already scanned prefix observable without timing a large log.
    fs::OpenOptions::new()
        .write(true)
        .open(f.dir.join("status.log"))
        .unwrap()
        .write_all(b"done: old\n")
        .unwrap();
    assert!(!f.poll().unwrap());
    assert!(f.output.is_empty());
    f.append("done: new\n");
    assert!(f.poll().unwrap());
    assert_eq!(f.output, b"worker done: new\n");
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "exercise same-inode truncation separately from atomic replacement"
)]
fn replacing_or_truncating_a_log_invalidates_its_cached_offset() {
    for (replace, lines, taken, expected) in [
        (false, 10, "", &b"worker done: new\n"[..]),
        (true, 10, "", &b"worker done: new\n"[..]),
        (true, 1, "done: taken\n", &b"worker blocked: next\n"[..]),
    ] {
        let log = "working: busy\n".repeat(lines);
        let mut f = fixture("wait-replaced", &log);
        assert!(!f.poll().unwrap());
        if replace {
            let replacement = if taken.is_empty() {
                format!("done: new\n{log}")
            } else {
                format!("{taken}blocked: next\n")
            };
            atomic_write(f.dir.join("status.log"), replacement).unwrap();
        } else {
            fs::write(f.dir.join("status.log"), "done: new\n").unwrap();
        }
        if !taken.is_empty() {
            atomic_write(f.dir.join("status.cursor"), format!("{}\n", taken.len())).unwrap();
        }
        assert!(f.poll().unwrap());
        assert_eq!(f.output, expected);
    }
}

#[test]
fn skipped_closed_lines_neither_consume_a_cursor_nor_hide_a_later_report() {
    let mut f = fixture("wait-closed", "closed: old\nworking: new\n");
    assert!(!f.poll().unwrap());
    assert_eq!(fs::read_to_string(f.dir.join("status.cursor")).unwrap(), "");
    f.append("closed: again\ndone: new\nblocked: next\n");
    assert!(f.poll().unwrap());
    assert_eq!(f.output, b"worker done: new\n");
    f.output.clear();
    assert!(f.poll().unwrap());
    assert_eq!(f.output, b"worker blocked: next\n");
}

#[test]
fn an_idle_unreported_worker_is_recorded_once_after_the_grace() {
    for restarted in [false, true] {
        let mut f = fixture("wait-idle-gone", "attention: approve\n");
        let sessions = f.dir.join("sessions");
        fs::create_dir(&sessions).unwrap();
        atomic_write(sessions.join("session.jsonl"), "{\"type\":\"message\",\"timestamp\":\"2026-10-01T16:00:00Z\",\"message\":{\"role\":\"assistant\",\"stopReason\":\"stop\"}}\n").unwrap();
        write_worker_meta(
            &f.workspace,
            "worker",
            "unresolved",
            "2026-01-02T03:04:05Z".parse().unwrap(),
            Some(SessionLink::Pi {
                session_dir: sessions,
            }),
        );
        assert!(f.poll().unwrap());
        assert_eq!(f.output, b"worker attention: approve\n");
        f.output.clear();
        if restarted {
            f.targets.clear();
        }
        assert!(!f.poll().unwrap());
        let mut past = super::super::liveness::Liveness::default();
        assert!(
            past.observe(
                Some(worker::WaitHealth::Idle),
                Instant::now() - Duration::from_secs(31)
            )
            .is_none()
        );
        f.targets.get_mut("worker").unwrap().liveness = past;
        assert!(f.poll().unwrap());
        assert_eq!(
            f.output,
            b"worker gone: worker idle for 30s without reporting\n"
        );
        f.targets.clear();
        f.output.clear();
        assert!(!f.poll().unwrap());
        assert!(f.output.is_empty());
    }
}

#[test]
fn corrupt_worker_metadata_stops_the_wait_without_consuming_reports() {
    let mut f = fixture("wait-corrupt-meta", "done: pending\n");
    let broken = f.dir.parent().unwrap().join("broken");
    fs::create_dir_all(&broken).unwrap();
    atomic_write(broken.join("meta.json"), "{").unwrap();
    let error = f.poll().unwrap_err();
    assert!(format!("{error:#}").contains(broken.join("meta.json").as_str()));
    assert!(f.output.is_empty());
    assert!(!f.dir.join("status.cursor").exists());
    fs::remove_dir_all(broken).unwrap();
    assert!(f.poll().unwrap());
    assert_eq!(f.output, b"worker done: pending\n");
}

#[test]
fn a_later_probe_error_leaves_the_whole_batch_unacknowledged() {
    let mut f = fixture("wait-partial-probe-error", "done: ready\n");
    let broken = f.dir.parent().unwrap().join("z-broken");
    let sessions = broken.join("sessions");
    fs::create_dir_all(sessions.join("unreadable.jsonl")).unwrap();
    write_worker_meta(
        &f.workspace,
        "z-broken",
        "unresolved",
        "2026-01-02T03:04:05Z".parse().unwrap(),
        Some(SessionLink::Pi {
            session_dir: sessions.clone(),
        }),
    );
    atomic_write(broken.join("status.log"), "working: busy\n").unwrap();
    let error = f.poll().unwrap_err();
    assert!(f.output.is_empty());
    assert_eq!(fs::read_to_string(f.dir.join("status.cursor")).unwrap(), "");
    assert_eq!(
        fs::read_to_string(broken.join("status.cursor")).unwrap(),
        ""
    );
    assert_eq!(error.to_string(), "failed to probe worker z-broken");
    assert!(format!("{error:#}").contains(sessions.join("unreadable.jsonl").as_str()));

    atomic_write(broken.join("status.log"), "done: repaired\n").unwrap();
    f.targets.clear();
    f.output.clear();
    assert!(f.poll().unwrap());
    assert_eq!(f.output, b"worker done: ready\nz-broken done: repaired\n");
}

#[test]
fn receipts_preserve_advances_and_ignore_replacement_before_snapshot_or_refresh() {
    enum Change {
        AdvanceCursor,
        ReplaceLog,
        ReplaceWorker,
    }
    for change in [
        Change::AdvanceCursor,
        Change::ReplaceLog,
        Change::ReplaceWorker,
    ] {
        let mut f = fixture("wait-receipt", "done: original\nblocked: another\n");
        test_support::replace_generation(&f.dir, "active");
        let mut batch = poll_workers(&f.workspace, &mut f.targets).unwrap();
        let (_, receipt) = batch.pop().unwrap();
        let generation = receipt.generation;
        let path = f.dir.join("status.cursor");
        let batch_path = Batch::path(&f.workspace).unwrap();
        let token = Batch::publish(&batch_path, vec![receipt]).unwrap();
        match change {
            Change::AdvanceCursor => {
                let connect = || {
                    for lock in ["checkin.lock", "status.cursor", "../wait.lock"] {
                        assert!(locked(&f.dir.join(lock))?, "connect before {lock}");
                    }
                    Ok(())
                };
                wait::prepare_send("worker", &f.dir, generation, |_| Ok(()), connect).unwrap();
            }
            Change::ReplaceLog => {
                let snapshot = || {
                    worker::worker_snapshot(&f.workspace)
                        .unwrap()
                        .pop()
                        .unwrap()
                };
                let mut original = snapshot();
                assert_eq!(original.delivered(), 15);
                atomic_write(f.dir.join("status.log"), "done: replacement\n").unwrap();
                original.refresh_log().unwrap();
                assert_eq!(
                    original.delivered(),
                    0,
                    "replacement between snapshot and refresh"
                );
                assert_eq!(snapshot().delivered(), 0);
            }
            Change::ReplaceWorker => {
                // Keep the log inode to model inode reuse by the replacement worker.
                let replace = |_: &str| {
                    test_support::replace_generation(&f.dir, "active");
                    Ok(())
                };
                let sent = wait::prepare_send("worker", &f.dir, generation, replace, || Ok(()));
                test_support::assert_err_contains(sent, "changed before send");
                assert_eq!(fs::read_to_string(&path).unwrap(), "");
            }
        }
        let expected = fs::read_to_string(&path).unwrap();
        Batch::acknowledge(&batch_path, &f.workspace, &token).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), expected);
    }
}
