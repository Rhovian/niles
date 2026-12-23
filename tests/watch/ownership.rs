use super::*;
use serde_json::Value;
use std::time::{Duration, Instant};
use std::{path::Path, process::Stdio, thread};

#[test]
fn native_and_headless_watchers_require_a_unique_legacy_tmux_owner() {
    let tmux = STUB_TMUX
        .replace(
            r#"case "$1" in"#,
            r#"TMUX_WINDOWS=$(printf 'niles-ambiguous\t0\nniles-local\t0\nniles-claim-changed\t0')
if [ "$1" = -S ]; then
    shift 2
    TMUX_WINDOWS=$(printf 'niles-ambiguous\t0\nniles-foreign\t0')
    if [ -n "$CLAIM_CHECKIN" ] && [ ! -e "$CLAIM_CHECKIN" ]; then
        TMUX_WINDOWS=$(printf '%s\nniles-claim-changed\t0' "$TMUX_WINDOWS")
    fi
fi
case "$1" in"#,
        )
        .replace(
            r#"if [ "$2" = "-pt" ]; then"#,
            r#"if [ "$5" = '#{@niles-project}	#{@niles-worker-id}' ]; then
        window=${4##*:}
        printf '%s\t%s\n' "$PWD" "${window#=niles-}"
        exit 0
    fi
    if [ "$2" = "-pt" ]; then"#,
        );
    for args in [
        &[][..],
        &["--mode", "headless", "--billing", "subscription"][..],
    ] {
        let env = TestEnv::with_tmux("legacy-watch-owner", &tmux);
        write_spawn_manifest(&env.root, "codex");
        write_executable(&env.bin.join("codex-acp"), include_str!("../worker/acp.py"));
        let codex = env.bin.join("codex");
        let fixture = fs::read_to_string(&codex).unwrap();
        let catalogue = fixture.strip_suffix("exit 0\n").unwrap();
        write_executable(&codex, &format!("{catalogue}exec cat\n"));
        atomic_write(
            env.home.join(".niles/config.yaml"),
            format!(
                "tmux: {{sockets: [{}]}}\n",
                env.root.join("other.sock").display()
            ),
        )
        .unwrap();
        let changing = (!args.is_empty()).then_some("claim-changed");
        let workers: Vec<_> = ["ambiguous", "local", "foreign", "missing"]
            .into_iter()
            .chain(changing)
            .map(|id| {
                let dir = write_worker(
                    &env.root,
                    id,
                    &format!("niles-test-session:niles-{id}"),
                    None,
                    b"working: task\n",
                );
                atomic_write(
                    dir.join("checkin"),
                    "deadline=2099-01-01T00:00:00Z\ndelay=300\nrecheck=backoff\narmed_len=0\n",
                )
                .unwrap();
                (id, dir)
            })
            .collect();
        let mut command = env.niles(&env.root, &["start", "--keep-skills"]);
        if let Some(id) = changing {
            // Keep the second copy invisible during planning. It becomes a
            // candidate after the verified worker's report disarms its check-in.
            let checkin = state_dir(&env.root).join("worker").join(id).join("checkin");
            command.env("CLAIM_CHECKIN", checkin);
        }
        let mut lead = command
            .args(args)
            .env("TMUX_PANE", "%9")
            .env("TMUX_PANE_FILE", env.root.join("pane"))
            .env("NILES_TEST_BINARY", "true")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let sessions = state_dir(&env.root).join("sessions");
        let watch_log = poll(|| {
            if !sessions.is_dir() {
                return None;
            }
            let log = fs::read_dir(&sessions)
                .unwrap()
                .next()?
                .unwrap()
                .path()
                .join("watch.log");
            (log.is_file()
                && fs::read_to_string(&log)
                    .unwrap()
                    .contains("watcher started"))
            .then_some(log)
        });
        let acp_state = watch_log.parent().unwrap().join("acp-state.json");
        if changing.is_some() {
            wait_for_idle(&acp_state, "EndTurn");
        }
        for (_, dir) in &workers {
            atomic_write(dir.join("status.log"), "working: task\ndone: finished\n").unwrap();
        }
        let log = poll(|| {
            let log = fs::read_to_string(&watch_log).unwrap();
            log.contains("nudged ").then_some(log)
        });
        if changing.is_some() {
            wait_for_idle(&acp_state, "MaxTurnRequests");
        }
        drop(lead.stdin.take());
        assert!(lead.wait().unwrap().success());
        assert!(
            log.contains("nudged local: niles: local reported (done)"),
            "{log}"
        );
        assert!(
            log.contains("ambiguous tmux ownership for worker ambiguous"),
            "{log}"
        );
        assert!(
            log.contains("missing tmux socket ownership for worker missing"),
            "{log}"
        );
        if changing.is_some() {
            assert!(
                log.contains("ambiguous tmux ownership for worker claim-changed"),
                "{log}"
            );
            assert!(!log.contains("claim-changed reported"), "{log}");
        }
        for (id, dir) in workers {
            assert_eq!(
                dir.join("checkin").exists(),
                id != "local" && Some(id) != changing,
                "{id}: {log}"
            );
        }
    }
}

fn wait_for_idle(path: &Path, reason: &str) {
    poll(|| {
        if !path.is_file() {
            return None;
        }
        let state = read_json(path);
        let submitted = state.get("assignment_submitted").and_then(Value::as_bool);
        let idle = state.pointer("/turn/state/Idle").and_then(Value::as_str);
        (submitted == Some(true) && idle == Some(reason)).then_some(())
    });
}

fn poll<T>(ready: impl Fn() -> Option<T>) -> T {
    let deadline = Instant::now().checked_add(Duration::from_secs(15)).unwrap();
    loop {
        if let Some(result) = ready() {
            return result;
        }
        assert!(Instant::now() < deadline, "watcher fixture timed out");
        thread::sleep(Duration::from_millis(20));
    }
}
