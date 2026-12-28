#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod common;
#[expect(dead_code, reason = "shared fixture also exposes targeting helpers")]
#[path = "common/herdr.rs"]
mod herdr;
#[expect(
    dead_code,
    reason = "the long-running explorer exits through the PTY fixture destructor"
)]
#[path = "common/pty.rs"]
mod pty;

use common::{TestEnv, assert_command_success, atomic_write, json_field, register_project};
use pty::Pty;
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

fn rendered(terminal: &mut Pty, ready: impl Fn(&str) -> bool) {
    let deadline = Instant::now().checked_add(Duration::from_secs(12)).unwrap();
    assert!(
        terminal.until(deadline, ready),
        "explorer exited: {:?}",
        terminal.output
    );
    assert!(
        !terminal.output.contains('\n')
            && !terminal.output.contains("private-backend-token")
            && !terminal.output.contains("test child"),
        "output outside the renderer: {:?}",
        terminal.output
    );
}

struct Tmux<'a> {
    binary: &'a str,
    home: &'a Path,
    socket: &'a Path,
}

impl Tmux<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new(self.binary);
        command
            .env_clear()
            .env("HOME", self.home)
            .env("PATH", "/usr/bin:/bin")
            .args(["-f", "/dev/null", "-S"])
            .arg(self.socket);
        command
    }

    fn run(&self, args: &[&str]) -> String {
        let result = self.command().args(args).output().unwrap();
        assert_command_success(&args.join(" "), &result);
        common::stdout_of(&result).trim().to_owned()
    }
}

impl Drop for Tmux<'_> {
    fn drop(&mut self) {
        drop(self.command().arg("kill-server").output());
    }
}

fn project(env: &TestEnv, tmux: &Tmux, name: &str) -> PathBuf {
    let path = env.root.join(name);
    fs::create_dir(&path).unwrap();
    register_project(env, name, &path);
    tmux.run(&["new-session", "-d", "-s", name, "-n", "niles", "sleep 120"]);
    tmux.run(&[
        "set-option",
        "-t",
        name,
        "@niles-project",
        path.to_str().unwrap(),
    ]);
    path
}

fn records(path: &Path) -> Vec<serde_json::Value> {
    let source = fs::read_to_string(path);
    if matches!(&source, Err(error) if error.kind() == ErrorKind::NotFound) {
        return Vec::new();
    }
    let source = source.unwrap();
    source
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn shared_pty_keeps_one_project_warning_and_recovers_on_refresh() {
    let env = TestEnv::with_tmux(
        "explorer-diagnostics",
        r#"#!/bin/sh
[ "$1" != -u ] || shift
[ "$1" != -S ] || shift 2
printf '%s\n' "$*" >> "$TMUX_LOG"
case "$1 $2 $3" in
    'list-windows -t =conflict:')
        if [ "$TMUX_PANE" = %7 ]; then echo 'other view probed conflict' >> "$TMUX_LOG"; fi
        if [ "$TMUX_PANE" = %0 ] && [ -f "$HOME/broken" ]; then
        printf 'private-backend-token\n' >&2
        exit 1
    fi ;;
    'list-panes -t %0') printf '1\t%%999\t/dev/fixture\n'; exit 0 ;;
    'switch-client -c /dev/fixture')
        printf 'test child stdout\n'
        printf 'test child stderr\n' >&2
        exit 0 ;;
    'select-pane -t %999') exit 0 ;;
esac
exec "$TMUX_REAL" -u -S "$TMUX_SOCKET" "$@"
"#,
    );
    let invalid = env
        .niles(&env.root, &["explorer"])
        .env("NILES_LOG", "invalid")
        .output()
        .unwrap();
    common::assert_failure_contains(
        "invalid diagnostics level",
        &invalid,
        "NILES_LOG must be info, warn, or off",
    );

    let socket = tempfile::Builder::new()
        .prefix("niles-pty-")
        .tempdir_in("/tmp")
        .unwrap();
    let tmux_socket = socket.path().join("t");
    let herdr_socket = socket.path().join("h");
    let mut find_tmux = Command::new("which");
    let found = find_tmux.arg("tmux").output().unwrap();
    assert_command_success("find tmux", &found);
    let binary = String::from_utf8(found.stdout).unwrap();
    let tmux = Tmux {
        binary: binary.trim(),
        home: &env.home,
        socket: &tmux_socket,
    };
    let conflict = project(&env, &tmux, "conflict");
    project(&env, &tmux, "healthy");
    let switches = |name| {
        let pane = tmux.run(&[
            "display",
            "-p",
            "-t",
            &format!("={name}:=niles"),
            "#{pane_id}",
        ]);
        format!("switch-client -c /dev/fixture -t {pane}")
    };
    let healthy_switch = switches("healthy");
    let conflict_switch = switches("conflict");
    // Both backends have a live lead. There is no saved lead that could verify either one.
    atomic_write(
        env.home.join(".niles/config.yaml"),
        format!("herdr: {{sockets: [{}]}}\n", herdr_socket.display()),
    )
    .unwrap();
    let herdr = herdr::HerdrFixture::new(herdr_socket.clone());
    herdr.add_lead("conflict", &conflict);
    herdr.add_lead("healthy", &conflict);
    herdr.add_worker("healthy", "mistagged", &env.root, None);

    let start = |pane| {
        let mut command = env.niles(&env.root, &["explorer"]);
        command
            .env_clear()
            .env("HOME", &env.home)
            .env("PATH", common::path_with_bin(&env.bin))
            .env("TMUX_LOG", &env.tmux_log)
            .env("TMUX_REAL", binary.trim())
            .env("TMUX_SOCKET", &tmux_socket)
            .env("NILES_TMUX_SOCKET", &tmux_socket)
            .env("NILES_BACKEND", "tmux")
            .env("TMUX_PANE", pane)
            .env("TERM", "xterm-256color")
            .env("NILES_LOG", "info");
        Pty::start(command, 30, 110, true)
    };
    let log_dir = env.home.join(".niles/logs");
    let log = log_dir.join("diagnostics.jsonl");
    let mut explorer = start("%0");
    const WARNING: &str = "ambiguous session ownership";
    rendered(&mut explorer, |output| output.contains(WARNING));
    rendered(&mut explorer, |_| {
        env.tmux_log().matches("has-session -t =conflict").count() >= 4
    });
    assert_eq!(explorer.output.matches(WARNING).count(), 1);
    let failure = records(&log);
    assert_eq!(failure.len(), 1, "{failure:?}");
    let conflict_event = failure.first().unwrap();
    assert_eq!(json_field(conflict_event, "/component"), "explorer");
    assert_eq!(json_field(conflict_event, "/operation"), "project_status");
    assert_eq!(json_field(conflict_event, "/level"), "warn");
    assert_eq!(json_field(conflict_event, "/cause"), "ambiguous_ownership");
    let timestamp = json_field(conflict_event, "/timestamp").as_str().unwrap();
    timestamp.parse::<chrono::DateTime<chrono::Utc>>().unwrap();
    let project_id = json_field(conflict_event, "/project");
    let conflict_events = || {
        records(&log)
            .into_iter()
            .filter(|event| event.get("project") == Some(project_id))
            .collect::<Vec<_>>()
    };
    let choose_tmux = |view: &mut Pty, target: &str| {
        view.output.clear();
        view.send(b"\x1b[B\r");
        rendered(view, |text| {
            text.contains("tmux ") && text.contains("herdr ")
        });
        view.send(b"\x1b[B\r");
        rendered(view, |_| env.tmux_log().contains(target));
    };

    // Resolve the ambiguity while the row is still unselected, then restore it for the menu.
    explorer.output.clear();
    tmux.run(&["rename-session", "-t", "conflict", "detached"]);
    let erased = " ".repeat(WARNING.len());
    rendered(&mut explorer, |output| {
        output.contains(&erased) && conflict_events().len() == 2
    });
    let recovery = conflict_events();
    assert_eq!(json_field(recovery.last().unwrap(), "/event"), "recovered");
    tmux.run(&["rename-session", "-t", "detached", "conflict"]);
    explorer.output.clear();
    rendered(&mut explorer, |output| output.contains(WARNING));
    choose_tmux(&mut explorer, &conflict_switch);
    rendered(&mut explorer, |_| conflict_events().len() == 4);

    let extra_path = project(&env, &tmux, "extra");
    herdr.add_lead("extra", &extra_path);
    let extra_switch = switches("extra");
    explorer.output.clear();
    rendered(&mut explorer, |text| {
        text.contains("extra") && text.contains(WARNING)
    });
    choose_tmux(&mut explorer, &extra_switch);
    explorer.send(b"]");
    rendered(&mut explorer, |_| env.tmux_log().contains(&healthy_switch));
    explorer.send(b"[[");
    rendered(&mut explorer, |_| {
        env.tmux_log().matches(&conflict_switch).count() == 2
    });

    // Withdrawing the selected claim restores normal actions for the surviving lead.
    explorer.output.clear();
    tmux.run(&["rename-session", "-t", "conflict", "detached"]);
    let witness = "refresh-witness";
    register_project(&env, witness, &env.root.join("missing"));
    rendered(&mut explorer, |output| output.contains(witness));
    explorer.output.clear();
    explorer.send(b"\r");
    rendered(&mut explorer, |output| output.contains("deregister"));
    explorer.send(b"\x1b");
    for name in ["extra", witness] {
        fs::remove_file(env.home.join(".niles/projects").join(name)).unwrap();
    }
    tmux.run(&["has-session", "-t", "=detached"]);
    assert!(herdr.closed().is_empty());

    // Reuse the tmux lead for a transient windows-probe failure alongside the healthy project.
    drop(herdr);
    let broken = env.home.join("broken");
    atomic_write(&broken, "").unwrap();
    explorer.output.clear();
    tmux.run(&["rename-session", "-t", "detached", "conflict"]);
    rendered(&mut explorer, |output| {
        output.contains("status unavailable")
    });
    let mut other = start("%7");
    rendered(&mut other, |output| output.contains("conflict"));
    rendered(&mut other, |_| {
        env.tmux_log().matches("other view probed conflict").count() >= 2
    });
    assert_eq!(
        conflict_events().len(),
        5,
        "healthy view cannot recover another view's failure"
    );
    drop(other);
    let registration = env.home.join(".niles/projects/conflict");
    fs::remove_file(&registration).unwrap();
    rendered(&mut explorer, |_| conflict_events().len() == 6);
    assert_eq!(
        conflict_events()
            .iter()
            .map(|row| json_field(row, "/event").as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "failed",
            "recovered",
            "failed",
            "recovered",
            "failed",
            "recovered"
        ]
    );
    let history = fs::read_to_string(&log).unwrap();
    assert!(
        !history.contains("private-backend-token") && !history.contains(conflict.to_str().unwrap())
    );
    assert_eq!(
        fs::metadata(&log_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
    drop(explorer);

    // A directory in place of the file fails even when the test runs as root.
    fs::remove_file(&log).unwrap();
    fs::create_dir(&log).unwrap();
    register_project(&env, "conflict", &conflict);
    let mut explorer = start("%0");
    rendered(&mut explorer, |output| {
        output.contains("status unavailable")
    });
    let switches = env.tmux_log().matches(&healthy_switch).count();
    explorer.send(b"]");
    rendered(&mut explorer, |_| {
        env.tmux_log().matches(&healthy_switch).count() > switches
    });
    fs::remove_file(&broken).unwrap();
    explorer.output.clear();
    rendered(&mut explorer, |output| {
        output.contains(&" ".repeat("status unavailable".len()))
    });
}
