pub(crate) use crate::common::*;
use std::process::{self, Child};
pub(crate) use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

/// Starts a workspace wait and returns the child.
pub(crate) fn spawn_wait(workspace: &Path, args: &[&str]) -> Child {
    niles_bare(workspace, &niles_home(workspace))
        .arg("wait")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

pub(crate) fn run_wait(workspace: &Path, args: &[&str]) -> Output {
    niles_bare(workspace, &niles_home(workspace))
        .arg("wait")
        .args(args)
        .output()
        .unwrap()
}

pub(crate) fn assert_drained(output: &Output) {
    assert_eq!(output.status.code(), Some(22), "{}", stderr_of(output));
    assert!(stdout_of(output).is_empty());
}

pub(crate) fn wait_once(status: &[u8]) -> (PathBuf, PathBuf, Output) {
    let workspace = temp_workspace("niles-wait-status");
    let dir = worker_with_status(&workspace, "auth-fix", status);
    let output = run_wait(&workspace, &["--interval", "50ms", "--timeout", "0"]);
    (workspace, dir, output)
}

pub(crate) fn worker_with_status(workspace: &Path, id: &str, status: &[u8]) -> PathBuf {
    // Log-only fixtures have no confirmed tmux route; liveness stays unknown.
    write_worker(workspace, id, "unresolved", None, status)
}

pub(crate) fn cursor(worker_dir: &Path) -> String {
    fs::read_to_string(worker_dir.join("status.cursor")).unwrap()
}

/// A private tmux server on its own socket, torn down when the test ends.
///
/// A per-test socket keeps parallel tests isolated from each other and the developer's tmux.
pub(crate) struct TmuxServer {
    pub(crate) socket: PathBuf,
    pub(crate) session: String,
}

impl TmuxServer {
    pub(crate) fn start(workspace: &Path, session: &str) -> Self {
        // Not under the workspace: a unix socket path is capped near 104 bytes on macOS, and the
        // temp workspace names are long enough on their own to blow it.
        //
        // Counter, not timestamp: two tests in the same microsecond shared a socket.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let socket = PathBuf::from(format!("/tmp/nt-{}-{unique}.sock", process::id()));
        let server = Self {
            socket,
            session: session.to_owned(),
        };
        // Keep the session alive independently of its worker windows.
        server.run(&[
            "new-session",
            "-d",
            "-s",
            session,
            "-c",
            &workspace.display().to_string(),
            "sleep 600",
        ]);
        server
    }

    /// The value niles reads from `$TMUX` to find this server.
    pub(crate) fn tmux_env(&self) -> String {
        format!("{},0,0", self.socket.display())
    }

    /// Whatever tmux says about this server right now, for failure messages.
    pub(crate) fn diagnostics(&self) -> String {
        let sessions = self.output(&["list-sessions"]);
        format!(
            "socket={} exists={} sessions={:?}/{:?} windows={:?}",
            self.socket.display(),
            self.socket.exists(),
            stdout_of(&sessions),
            stderr_of(&sessions),
            self.windows()
        )
    }

    pub(crate) fn windows(&self) -> String {
        let output = self.output(&[
            "list-windows",
            "-t",
            &format!("={}", self.session),
            "-F",
            "#{window_name}",
        ]);
        stdout_of(&output)
    }

    pub(crate) fn pane_in_mode(&self, target: &str) -> String {
        let output = self.output(&["display-message", "-p", "-t", target, "#{pane_in_mode}"]);
        assert!(output.status.success(), "{}", self.diagnostics());
        stdout_of(&output).trim().to_owned()
    }

    fn output(&self, args: &[&str]) -> Output {
        Command::new("tmux")
            .args(["-S", &self.socket.display().to_string()])
            .args(args)
            .output()
            .unwrap()
    }

    pub(crate) fn run(&self, args: &[&str]) {
        let output = self.output(args);
        assert!(
            output.status.success(),
            "tmux {args:?} failed: {}",
            stderr_of(&output)
        );
    }
}

pub(crate) struct Lab {
    pub(crate) workspace: PathBuf,
    pub(crate) server: TmuxServer,
    bin: PathBuf,
}

impl Lab {
    pub(crate) fn start(prefix: &str) -> Self {
        let workspace = temp_workspace(prefix);
        let bin = workspace.join("bin");
        fs::create_dir_all(&bin).unwrap();
        write_executable(&bin.join("codex"), "#!/bin/sh\nsleep 30\n");
        let server = TmuxServer::start(&workspace, "niles");
        Self {
            workspace,
            server,
            bin,
        }
    }

    pub(crate) fn niles(&self, args: &[&str]) -> Command {
        let mut command = niles_bare(&self.workspace, &niles_home(&self.workspace));
        command
            .args(args)
            .env("PATH", path_with_bin(&self.bin))
            .env("TMUX", self.server.tmux_env());
        command
    }

    pub(crate) fn wait_now(&self) -> Output {
        self.niles(&["wait", "--timeout", "0"]).output().unwrap()
    }

    pub(crate) fn worker(&self, id: &str, task_label: Option<&str>, status: &[u8]) -> PathBuf {
        let window = format!("{}:niles-{id}", self.server.session);
        let dir = launch::worker(&self.workspace, id, &window, task_label, status);
        edit_json(dir.join("meta.json"), |meta| {
            launch::socket(meta, &self.server.socket)
        });
        dir
    }

    pub(crate) fn worker_window(&self, id: &str, status: &[u8], command: &str) -> PathBuf {
        let dir = self.worker(id, None, status);
        let meta = read_json(dir.join("meta.json"));
        let generation = json_field(&meta, "/generation").as_str().unwrap();
        let target = format!("{}:10", self.server.session);
        self.server.run(&[
            "new-window",
            "-d",
            "-t",
            &target,
            "-n",
            &format!("niles-{id}"),
            "env",
            &format!("NILES_WORKER_LAUNCH={generation}"),
            "sh",
            "-c",
            command,
        ]);
        for (key, value) in [
            ("@niles-project", self.workspace.to_str().unwrap()),
            ("@niles-worker-id", id),
        ] {
            self.server
                .run(&["set-option", "-p", "-t", &target, key, value]);
        }
        dir
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if !thread::panicking() {
            fs::remove_dir_all(&self.workspace).unwrap();
        }
    }
}

#[expect(
    clippy::let_underscore_must_use,
    reason = "cleanup also runs after a panic or a server that already exited"
)]
impl Drop for TmuxServer {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .args(["-S", &self.socket.display().to_string(), "kill-server"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_file(&self.socket);
    }
}

/// Blocks until `path` exists, or fails the test saying it never appeared.
pub(crate) fn wait_for_file(path: &Path) {
    let deadline = Instant::now().checked_add(Duration::from_secs(10)).unwrap();
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(path.exists(), "{} never appeared", path.display());
}
