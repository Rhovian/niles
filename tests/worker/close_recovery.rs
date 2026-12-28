use super::support::*;

#[test]
fn worker_close_recovers_or_reaps_each_window_state() {
    let occupant = "home\tniles-auth-fix\t%2\t0\t\t\t\t@2\t";
    let owned =
        "other\trenamed\t%8\t0\t{root}\tauth-fix\tenv NILES_WORKER_LAUNCH={launch} sh\t@8\t48";
    let retained = owned.trim_end_matches("48").replace("%8\t0", "%8\t1");
    let malformed = "malformed tmux worker pane";
    let unproven = "window state: unknown:unproven";
    let missing = occupant.replace("niles-auth-fix", "shell");
    let duplicate = format!("{owned}\n{}", owned.replace("%8", "%9"));
    let foreign = owned
        .replace("{root}", "/other")
        .replace("{launch}", "other");
    let untagged = owned.replace("{root}\tauth-fix", "\t");
    let partial = format!("{owned}\n{}", missing.replace("%2\t0", "%2\t?"));
    let ambiguous = "window state: unknown:multiple tmux panes";
    let invalid = "window state: unknown:worker auth-fix metadata has invalid tmux window target";
    let recovered = "window state: orphan-recovered:home:niles-auth-fix->other:renamed";
    for (label, panes, expected) in [
        ("reuse", format!("{occupant}\n{owned}"), recovered),
        ("retained", retained, recovered),
        ("gone", "no server".into(), "window state: orphan-gone"),
        ("foreign", foreign, "window state: orphan-gone"),
        ("duplicate", duplicate, ambiguous),
        ("tabs", owned.replace("{root}", "/a\tb"), malformed),
        ("partial", partial, malformed),
        ("empty", String::new(), malformed),
        ("stale", owned.replace("{launch}", "stale"), unproven),
        ("untagged", untagged, unproven),
        ("unowned", occupant.to_owned(), unproven),
        ("missing", missing, "window state: window-dead"),
        ("invalid", String::new(), invalid),
    ] {
        let env = TestEnv::new(label);
        let window = if label == "invalid" {
            "niles-auth-fix"
        } else {
            "home:niles-auth-fix"
        };
        let dir = write_worker(&env.root, "auth-fix", window, None, b"");
        let panes = panes
            .replace("{root}", env.root.to_str().unwrap())
            .replace("{launch}", &launch::publish(&dir));
        let run = |args: &[&str]| {
            env.niles(&env.root, args)
                .env("TMUX_PANES", &panes)
                .env("TMUX_PANE_FILE", env.root.join("pane"))
                .output()
                .unwrap()
        };
        if matches!(label, "reuse" | "unowned") {
            for args in [&["peek", "auth-fix"][..], &["send", "auth-fix", "again"]] {
                let success = run(args).status.success();
                assert_eq!(success, label == "reuse", "{label}: {args:?}");
            }
        }
        let close = run(&["close", "auth-fix"]);
        if expected == malformed {
            assert_failure_contains(label, &close, expected);
            assert!(dir.exists());
            continue;
        }
        assert_success_contains(label, &close, expected);
        if label == "invalid" {
            assert!(!env.tmux_log.exists());
        } else {
            let log = env.tmux_log();
            for action in ["capture-pane", "kill-pane", "send-keys"] {
                let calls: Vec<_> = log.lines().filter(|l| l.starts_with(action)).collect();
                let expected_call =
                    expected == recovered && (action != "send-keys" || label == "reuse");
                assert_eq!(!calls.is_empty(), expected_call, "{label}: {action}: {log}");
                assert!(calls.iter().all(|line| line.contains("-t %8")), "{log}");
            }
        }
        assert_archived_with_closed_sentinel(&env.root, "auth-fix");
    }
}
