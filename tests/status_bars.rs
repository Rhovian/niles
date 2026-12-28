#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
use crate::common::atomic_write;
use common::{
    TestEnv, assert_command_success, launch, register_project, state_dir, stdout_of, write_worker,
};
use std::fs;
use std::process::Command;

mod common;

const STATUS_TMUX: &str = r#"#!/bin/sh
[ "$1" != -u ] || shift
printf '%s\n' "$*" >> "$TMUX_LOG"
case "$1:$3" in
  has-session:=absent) printf "can't find session\n" >&2; exit 1 ;;
  display:*)
    if [ "$4" = '=wrong:' ]; then printf '/wrong/project\n';
    else printf '%s\n' "$PROJECT_PATH"; fi ;;
  list-windows:*) printf '%s\n' "$TMUX_WINDOWS" ;;
  list-panes:-t)
    dead=0; [ "$4" != '=dead:' ] || dead=1
    printf 'niles\t%%0\t%s\t1\t2\t3\t@0\t"sleep 300"\n' "$dead" ;;
esac
"#;

#[test]
fn window_labels_need_metadata_but_never_logs_or_telemetry() {
    let env = TestEnv::new("niles-bar-labels");
    register_project(&env, "api", &env.root);
    let worker = write_worker(&env.root, "parse", "api:old", None, b"");
    let generation = launch::publish(&worker);
    fs::remove_file(worker.join("status.log")).unwrap();
    fs::create_dir(worker.join("status.log")).unwrap();
    let joined = launch::publish(&write_worker(&env.root, "lost", "api:gone", None, b""));
    let root = env.root.display();
    let panes = format!(
        "api\tw\t%7\t0\t{root}\tparse\tenv NILES_WORKER_LAUNCH={generation} sh\t@1\t47\n\
         api\tniles\t%8\t0\t{root}\tlost\tenv NILES_WORKER_LAUNCH={joined} sh\t@0\t48"
    );
    let output = env
        .niles(&env.root, &["status", "sessions", "api"])
        .env("TMUX_PANES", panes)
        .env(
            "TMUX_WINDOWS",
            "0\t@0\tniles\n1\t@1\tw\n2\t@2\tshell#{pane_id},#[fg=red]\n3\t@3\tw",
        )
        .output()
        .unwrap();
    assert_command_success("window labels", &output);
    let text = stdout_of(&output);
    assert!(text.contains("0:start#[default] │ "), "{text}");
    assert!(text.contains("1:parse#[default] │ "), "{text}");
    assert!(
        text.contains("2:shell##{pane_id},##[fg=red]#[default]"),
        "{text}"
    );
    assert!(text.contains("3:w#") && !text.contains("lost"), "{text}");
    // The list-panes substitution has a literal newline between its delimiters.
    assert_eq!(env.tmux_log().replace("|\n|", "||").lines().count(), 2);
}

#[test]
fn cached_bar_output_selects_at_tmux_expansion_time() {
    let env = TestEnv::with_tmux("niles-bar-selection", STATUS_TMUX);
    let output = env
        .niles(&env.root, &["status", "sessions", "api"])
        .env("TMUX_WINDOWS", "0\t@0\tfirst\n1\t@1\t#{pane_id},#[fg=red]")
        .output()
        .unwrap();
    assert_command_success("window format", &output);
    let format = stdout_of(&output);
    for name in ["api", "other"] {
        register_project(&env, name, &env.root);
    }
    let projects = env
        .niles(&env.root, &["status", "projects"])
        .env("PROJECT_PATH", &env.root)
        .output()
        .unwrap();
    assert_command_success("project format", &projects);
    let projects = stdout_of(&projects);
    let socket_dir = tempfile::tempdir_in("/tmp").unwrap();
    let socket = socket_dir.path().join("tmux");
    let tmux = |args: &[&str]| {
        let output = Command::new("tmux")
            .arg("-S")
            .arg(&socket)
            .args(args)
            .env("HOME", &env.home)
            .env_remove("TMUX")
            .output()
            .unwrap();
        assert_command_success("isolated tmux", &output);
        stdout_of(&output).trim_end().to_owned()
    };
    tmux(&[
        "-f",
        "/dev/null",
        "new-session",
        "-d",
        "-s",
        "api",
        "-n",
        "first",
        "sleep 300",
    ]);
    tmux(&["new-window", "-d", "-t", "api:1", "sleep 300"]);
    let first = tmux(&["display-message", "-p", "-t", "api:0", &format]);
    let second = tmux(&["display-message", "-p", "-t", "api:1", &format]);
    tmux(&["new-session", "-d", "-s", "other", "sleep 300"]);
    let api = tmux(&["display-message", "-p", "-t", "api:0", &projects]);
    let other = tmux(&["display-message", "-p", "-t", "other:0", &projects]);
    tmux(&["kill-server"]);
    assert!(
        api.starts_with("#[fg=") && api.ends_with("api#[default] │ other#[default]"),
        "{api}"
    );
    assert!(
        other.starts_with("api#[default] │ #[fg=") && other.ends_with("other#[default]"),
        "{other}"
    );
    assert!(first.starts_with("#[fg="), "{first}");
    assert!(first.contains(",bg="), "{first}");
    assert!(
        first.contains(",bold]0:first#[default] │ 1:#{pane_id},##[fg=red]"),
        "{first}"
    );
    assert!(second.starts_with("0:first#[default] │ #[fg="), "{second}");
    assert!(
        second.contains(",bold]1:#{pane_id},##[fg=red]#[default]"),
        "{second}"
    );
}

#[test]
fn projects_use_name_order_and_only_live_matching_membership() {
    let env = TestEnv::with_tmux("niles-project-bar", STATUS_TMUX);
    for name in ["zeta", "wrong", "dead", "alpha", "absent"] {
        register_project(&env, name, &env.root);
    }
    register_project(&env, "missing", &env.root.join("missing"));
    let worker = state_dir(&env.root).join("worker/broken");
    fs::create_dir_all(&worker).unwrap();
    atomic_write(worker.join("meta.json"), "invalid metadata").unwrap();
    let output = env
        .niles(&env.root, &["status", "projects"])
        .env("PROJECT_PATH", &env.root)
        .output()
        .unwrap();
    assert_command_success("project membership without telemetry", &output);
    let text = stdout_of(&output);
    let labels: Vec<_> = text
        .trim()
        .split(" │ ")
        .map(|part| part.rsplit_once('}').unwrap().1)
        .collect();
    assert_eq!(labels, ["alpha#[default]", "zeta#[default]"]);
    assert!(!env.tmux_log().contains("=missing"));
}
