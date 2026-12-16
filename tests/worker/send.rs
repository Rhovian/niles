use super::support::*;
use std::process::Command;

#[test]
fn auth_spawn_peek_and_send_use_tmux_worker_metadata() {
    let env = TestEnv::with_manifest("niles-worker-test", "claude");
    let pane_file = env.root.join("pane.txt");

    let spawn = env
        .spawn_command("solo", &["auth-fix", "--task", "auth", "Fix", "auth"])
        .env("TMUX_PANE_FILE", &pane_file)
        .output()
        .unwrap();
    assert_command_success("spawn", &spawn);
    for (args, capability) in [
        (&["cancel", "auth-fix"][..], "cancel"),
        (&["resume", "auth-fix"][..], "resume"),
        (&["approve", "auth-fix", "100", "yes"][..], "attention"),
    ] {
        assert_failure_contains(
            capability,
            &env.run(args),
            &format!("harness does not support {capability}"),
        );
    }
    let spawn_stdout = stdout_of(&spawn);
    assert!(spawn_stdout.contains("spawned: auth-fix"));
    assert!(spawn_stdout.contains("window: niles-auth-fix"));
    assert!(spawn_stdout.contains("task: auth"));
    assert!(spawn_stdout.contains("peek: niles peek auth-fix"));
    assert!(spawn_stdout.contains("report: niles report auth-fix"));
    assert!(spawn_stdout.contains("close: niles close auth-fix"));
    assert!(spawn_stdout.contains("close_task: niles close --task auth"));
    assert!(spawn_stdout.contains("workers: niles workers"));

    let meta = fs::read_to_string(state_dir(&env.root).join("worker/auth-fix/meta.json")).unwrap();
    assert!(meta.contains("\"agent\": \"claude:sonnet:high\""));
    assert!(meta.contains("\"task_label\": \"auth\""));
    assert!(meta.contains("\"created_at\":"));
    assert!(meta.contains("\"window\": \"niles-test-session:niles-auth-fix\""));
    let target = "=niles-test-session:=niles-auth-fix";
    let project = env.root.display();

    let brief = fs::read_to_string(state_dir(&env.root).join("worker/auth-fix/brief.md")).unwrap();
    assert!(brief.contains("task_label: auth"));
    assert!(brief.contains("Fix auth"));
    assert!(brief.contains("report_file:"));
    assert!(brief.contains("worker/auth-fix/report.md"));
    assert!(brief.contains("niles agent status --help"));

    let launch =
        fs::read_to_string(state_dir(&env.root).join("worker/auth-fix/launch.sh")).unwrap();
    let assignment = launch
        .lines()
        .find(|line| line.starts_with("export NILES_AGENT_DIR="))
        .unwrap();
    let assigned = Command::new("sh")
        .args([
            "-c",
            &format!("{assignment}\nprintf '%s' \"$NILES_AGENT_DIR\""),
        ])
        .output()
        .unwrap();
    assert_command_success("worker directory assignment", &assigned);
    assert_eq!(
        stdout_of(&assigned),
        state_dir(&env.root)
            .join("worker/auth-fix")
            .to_str()
            .unwrap()
    );
    assert!(launch.contains("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false"));
    assert!(launch.contains("CLAUDE_CODE_DISABLE_AGENT_VIEW=1"));
    // The agent runs as a child, not via exec, so the script survives to report its exit.
    assert!(launch.contains("'claude'"), "{launch}");
    assert!(!launch.contains("exec "), "{launch}");
    assert!(launch.contains("|| code=$?"), "{launch}");
    assert!(launch.contains(">> \"$STATUS\""), "{launch}");

    let peek = env
        .niles(&env.root, &["peek", "auth-fix", "--lines", "7"])
        .env("TMUX_PANE_FILE", &pane_file)
        .output()
        .unwrap();
    assert!(peek.status.success());
    assert_eq!(stdout_of(&peek), "pane output\n");

    let finished = env.root.join("finished");
    let started = env.root.join("started");
    assert!(
        Command::new("mkfifo")
            .args([&finished, &started])
            .status()
            .unwrap()
            .success()
    );
    let hook = r#"if [ ! -e "$RACES.close" ]; then
        if "$NILES_TEST_BIN" close auth-fix > "$RACES.close" 2>&1; then exit 1; fi
        # Let read see EOF if the second sender fails before looking up the pane.
        (TMUX_SEND_HOOK= SEND_STARTED=1 "$NILES_TEST_BIN" send auth-fix beta 3>"$STARTED" > "$RACES" 2>&1; echo finished > "$FINISHED") > /dev/null 2>&1 &
        read started < "$STARTED"
    fi"#;
    let send = env
        .niles(&env.root, &["send", "auth-fix", "continue", "please"])
        .env("NILES_TEST_BIN", env!("CARGO_BIN_EXE_niles"))
        .env("RACES", env.root.join("races"))
        .env("FINISHED", &finished)
        .env("STARTED", &started)
        .env("TMUX_SEND_HOOK", hook)
        .env("TMUX_PANE_FILE", &pane_file)
        .output()
        .unwrap();
    let close = fs::read_to_string(env.root.join("races.close")).unwrap();
    assert!(close.contains("is busy"), "{close}");
    assert_command_success("send", &send);
    assert_eq!(fs::read_to_string(&finished).unwrap(), "finished\n");
    let races = fs::read_to_string(env.root.join("races")).unwrap();
    assert!(races.contains("sent: auth-fix"), "{races}");
    let composer = fs::read_to_string(&pane_file).unwrap();
    let submit = composer.find("submitted").unwrap();
    assert!(
        composer.find("continue please").unwrap() < submit
            && submit < composer.find("beta").unwrap(),
        "{composer}"
    );
    assert_eq!(composer.matches("submitted").count(), 2);
    let send_stdout = stdout_of(&send);
    assert!(send_stdout.contains("sent: auth-fix"));
    // `wait` first, as spawn prints it: the send just armed a wake, and collecting it is the
    // next move.
    assert!(send_stdout.contains("wait: niles wait"), "{send_stdout}");
    assert!(
        send_stdout.contains("peek: niles peek auth-fix"),
        "{send_stdout}"
    );

    let log = env.tmux_log();
    assert!(log.contains("display-message -p #S"));
    assert!(
        !log.contains("new-session"),
        "niles must not create tmux sessions; it uses the one it was run from"
    );
    assert!(log.contains("new-window -d -t =niles-test-session: -n niles-auth-fix"));
    assert!(log.contains(": -n niles-auth-fix"));
    assert!(
        log.contains(&format!(
            "set-option -w -t {target} @niles-project {project}"
        )),
        "{log}"
    );
    assert!(log.contains(&format!(
        "set-option -w -t {target} @niles-worker-id auth-fix"
    )));
    assert!(log.contains(&format!("capture-pane -p -t {target} -S -7")));
    assert!(log.contains(&format!(
        "send-keys -t {target} -l \x1b[200~continue please"
    )));
    assert!(log.contains(&format!("send-keys -t {target} C-m")));
}

#[test]
fn send_accepts_stdin_and_literal_flag_text() {
    let env = TestEnv::with_manifest("niles-worker-send message'input", "claude");
    let pane_file = env.root.join("pane.txt");
    let spawn = env.spawn("solo", &["worker", "--", "--wait"]);
    assert_command_success("fixture spawn", &spawn);

    let literal_brief =
        fs::read_to_string(state_dir(&env.root).join("worker/worker/brief.md")).unwrap();
    assert!(literal_brief.contains("\n--wait\n"), "{literal_brief}");
    assert!(stdout_of(&spawn).contains("wait: niles wait"));
    let mut command = env.niles(&env.root, &["send", "worker", "-"]);
    command.env("TMUX_PANE_FILE", &pane_file);
    let stdin = output_with_stdin(command, b"  stdin first\nstdin second\n\n");
    assert_command_success("send stdin", &stdin);
    let delivered = fs::read_to_string(&pane_file).unwrap();
    assert!(delivered.starts_with("composer: \x1b[200~  stdin first\nstdin second\n\x1b[201~"));
    assert!(delivered.ends_with("\nsubmitted\n"));

    let literal = env
        .niles(&env.root, &["send", "worker", "--", "--wait"])
        .env("TMUX_PANE_FILE", &pane_file)
        .output()
        .unwrap();
    assert_command_success("send literal --wait", &literal);
    assert!(stdout_of(&literal).contains("wait: niles wait"));

    let log = env.tmux_log();
    let dir = state_dir(&env.root).join("worker/worker");
    assert_eq!(
        fs::read_to_string(dir.join("status.log")).unwrap(),
        "working: follow-up dispatch started\nworking: follow-up dispatch started\n"
    );
    for message in ["  stdin first\nstdin second\n", "--wait"] {
        assert!(
            log.contains(&format!(
                "send-keys -t =niles-test-session:=niles-worker -l \x1b[200~{message}"
            )),
            "message {message:?} was not delivered verbatim:\n{log}"
        );
    }
}
