use super::support::*;
use sha2::{Digest, Sha256};
use std::os::unix::fs::symlink;
use std::process::{Command, Output};

mod retained;

struct Repo {
    env: TestEnv,
    workspace: PathBuf,
    tree: PathBuf,
}

impl Repo {
    fn new(prefix: &str) -> Self {
        let mut env = TestEnv::new(prefix);
        let workspace = env.root.join("workspace");
        git(&env.root, &["init", "--bare", "-b", "main", "remote.git"]);
        git(&env.root, &["clone", "remote.git", "workspace"]);
        atomic_write(workspace.join("file"), "base\n").unwrap();
        git(&workspace, &["add", "file"]);
        git(&workspace, &["commit", "-m", "base"]);
        git(&workspace, &["push", "origin", "main"]);
        write_spawn_manifest(&workspace, "claude");
        let tree = env
            .home
            .join(".niles/checkouts")
            .join(hex::encode(Sha256::digest(
                workspace.as_os_str().as_encoded_bytes(),
            )))
            .join("active")
            .join(hex::encode(Sha256::digest("fix/x")));
        let alias = env.root.join("home-alias");
        symlink(&env.home, &alias).unwrap();
        env.home = alias;
        Self {
            env,
            workspace,
            tree,
        }
    }

    fn retired(&self) -> PathBuf {
        self.tree.ancestors().nth(2).unwrap().join("retired")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.env.niles(&self.workspace, args);
        command.envs(GIT_ENV);
        command
    }

    fn spawn_command(&self, id: &str, args: &[&str]) -> Command {
        let mut command = self.command(&["spawn", "--skill", "worker", id]);
        command.args(args);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn configure(&self, worktree: &str) {
        write_spawn_manifest(&self.workspace, "claude");
        let path = state_dir(&self.workspace).join("manifest.yaml");
        let body = fs::read_to_string(&path).unwrap();
        atomic_write(path, format!("{body}worktree:\n{worktree}\n")).unwrap();
    }

    fn worktree_spawn(&self, id: &str, base: bool) -> Command {
        let mut command = self.spawn_command(id, &["--worktree", "fix/x"]);
        if base {
            command.args(["--base", "origin/main"]);
        }
        command.arg("Fix");
        command
    }

    fn spawn(&self, id: &str, base: bool) {
        assert_command_success(
            "managed spawn",
            &self.worktree_spawn(id, base).output().unwrap(),
        );
    }
}

#[test]
fn worktree_git_ignores_inherited_repository_routing() {
    let repo = Repo::new("niles-managed-git-env");
    let caller = Repo::new("niles-caller-git-env");
    let niles = repo.env.home.join(".niles");
    let storage = repo.env.root.join("storage");
    fs::rename(&niles, &storage).unwrap();
    symlink(&storage, &niles).unwrap();
    for mut command in [
        repo.worktree_spawn("worker", true),
        repo.command(&["close", "worker"]),
    ] {
        command
            .env("GIT_DIR", caller.workspace.join(".git"))
            .env("GIT_WORK_TREE", &caller.workspace)
            .env("GIT_COMMON_DIR", caller.workspace.join(".git"))
            .env(
                "GIT_OBJECT_DIRECTORY",
                caller.workspace.join(".git/objects"),
            );
        assert_command_success(
            "worktree with inherited Git environment",
            &command.output().unwrap(),
        );
    }
    assert!(!repo.tree.exists());
    assert!(git(&repo.workspace, &["branch", "--list", "fix/x"]).contains("fix/x"));
    assert!(git(&caller.workspace, &["branch", "--list", "fix/x"]).is_empty());
    assert!(!caller.tree.exists());
}

#[test]
fn create_join_and_retire_managed_tree() {
    let repo = Repo::new("niles-managed-é\ncreate");
    repo.spawn("first", true);
    let format = "--format=%(HEAD) %(refname:short) %(upstream)";
    let branch = git(&repo.tree, &["branch", format, "--list", "fix/x"]);
    assert_eq!(branch, "* fix/x \n");
    let races = repo.env.root.join("races");
    let hook = r#"TMUX_NEW_WINDOW_HOOK= "$NILES_TEST_BIN" close first > "$RACES" 2>&1;
TMUX_NEW_WINDOW_HOOK= "$NILES_TEST_BIN" spawn --skill worker second Fix >> "$RACES" 2>&1"#;
    let joined = repo
        .spawn_command("second", &["--tree", repo.tree.to_str().unwrap(), "Fix"])
        .env("NILES_TEST_BIN", env!("CARGO_BIN_EXE_niles"))
        .env("RACES", &races)
        .env("TMUX_NEW_WINDOW_HOOK", hook)
        .output()
        .unwrap();
    assert_command_success("join during close and replace", &joined);
    let races = fs::read_to_string(races).unwrap();
    assert!(
        races.contains("Tree(") && races.contains("second") && races.matches("busy").count() == 2,
        "{races}"
    );
    assert!(repo.tree.exists());
    let workers = repo.run(&["workers"]);
    assert_command_success("workers", &workers);
    assert!(stdout_of(&workers).contains(&repo.tree.to_str().unwrap().replace('\n', "\\n")));
    let first = repo.run(&["close", "first"]);
    assert_command_success("close first", &first);
    assert!(stdout_of(&first).contains("tree: kept: in use by second"));
    assert_command_success("close explicit", &repo.run(&["close", "second"]));
    assert!(repo.tree.exists());
    repo.spawn("managed", false);
    let stale = repo.env.root.join("stale");
    let stale = stale.to_str().unwrap();
    git(&repo.workspace, &["worktree", "add", "--detach", stale]);
    fs::remove_dir_all(stale).unwrap();
    atomic_write(repo.workspace.join(".git/info/exclude"), "/target/\n").unwrap();
    fs::create_dir(repo.tree.join("target")).unwrap();
    atomic_write(repo.tree.join("target/artifact"), "ignored").unwrap();
    write_executable(
        &repo.env.bin.join("git"),
        r#"#!/bin/sh
export PATH="${PATH#*:}"
git "$@" || exit $?
if [ "$*" = "submodule status" ]; then printf 'late save\n' > file; fi
"#,
    );
    let close = repo.run(&["close", "managed"]);
    assert_command_success("close managed", &close);
    assert!(!repo.tree.exists());
    let registered = git(&repo.workspace, &["worktree", "list", "--porcelain", "-z"]);
    assert!(registered.contains(&format!("worktree {stale}\0")));
    assert!(!registered.contains(&format!("worktree {}\0", repo.tree.display())));
    repo.spawn("reused", false);
    register_project(&repo.env, "live", &repo.workspace);
    let prune = repo.run(&["prune", "--apply", "--older-than", "0"]);
    assert_command_success("prune", &prune);
    let mut entries = repo.retired().read_dir().unwrap();
    let retained = entries.next().unwrap().unwrap().path();
    assert!(entries.next().is_none());
    let origin = read_json(retained.join("origin"));
    let files = retained.join("files");
    let probe = Command::new("git")
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(&files)
        .output()
        .unwrap();
    assert!(!probe.status.success(), "{}", stdout_of(&probe));
    let saved = fs::read_to_string(files.join("file")).unwrap();
    assert_eq!(saved, "late save\n");
    assert!(files.join("target/artifact").exists());
    assert!(stdout_of(&close).contains(&format!("tree: retained: {}", retained.display())));

    let id = json_field(&origin, "/id").as_str().unwrap();
    let token = repo.preview_token(id);
    repo.spawn("shared", false);
    let slot = state_dir(&repo.workspace).join("worker/shared/meta.json");
    atomic_write(slot, "{").unwrap();
    assert_command_success("quarantine", &repo.run(&["quarantine", "shared"]));
    let close = repo.run(&["close", "reused"]);
    assert_success_contains("shared quarantine", &close, "kept: a quarantined worker");
    assert!(repo.tree.join("file").exists());
    let blocked = repo.run(&["checkouts", "dispose", id, "--apply", &token]);
    assert_failure_contains("quarantine", &blocked, "quarantined worker");
    assert!(files.join("file").exists());
}

#[test]
fn close_keeps_replaced_locked_dirty_unpushed_and_detached_trees() {
    let repo = Repo::new("niles-managed-keep");
    let kept = |id: &str, reason: &str| {
        let close = repo.run(&["close", id]);
        assert_command_success(id, &close);
        assert!(repo.tree.exists(), "close {id} removed the checkout");
        let expected = format!("tree: kept: {reason}");
        assert!(stdout_of(&close).contains(&expected), "{id}");
    };
    repo.spawn("replaced", true);
    let tree = repo.tree.to_str().unwrap();
    git(&repo.workspace, &["worktree", "remove", tree]);
    git(&repo.workspace, &["worktree", "add", tree, "fix/x"]);
    kept("replaced", "cannot verify");
    git(&repo.workspace, &["worktree", "remove", tree]);
    repo.spawn("locked", false);
    git(&repo.workspace, &["worktree", "lock", tree]);
    let close = repo.run(&["close", "locked"]);
    assert!(!close.status.success());
    assert!(stderr_of(&close).contains("git worktree remove"));
    assert!(repo.retired().read_dir().unwrap().next().is_none());
    assert_eq!(
        fs::read_to_string(repo.tree.join("file")).unwrap(),
        "base\n"
    );
    git(&repo.workspace, &["worktree", "unlock", tree]);
    repo.spawn("dirty", false);
    atomic_write(repo.tree.join("untracked"), "change").unwrap();
    kept("dirty", "1 uncommitted files");
    fs::remove_file(repo.tree.join("untracked")).unwrap();
    atomic_write(repo.tree.join("file"), "next\n").unwrap();
    git(&repo.tree, &["add", "file"]);
    git(&repo.tree, &["commit", "-m", "unpublished"]);
    repo.spawn("unpushed", false);
    kept("unpushed", "1 commits not on any remote");
    repo.spawn("detached", false);
    git(&repo.tree, &["switch", "--detach", "origin/main"]);
    kept("detached", "cannot verify");
}

#[test]
fn initialized_submodule_blocks_retirement() {
    let repo = Repo::new("niles-managed-submodule");
    repo.spawn("worker", true);
    let url = git(&repo.tree, &["remote", "get-url", "origin"]);
    let mut add = vec!["-c", "protocol.file.allow=always", "submodule", "add"];
    add.extend([url.trim(), "nested"]);
    git(&repo.tree, &add);
    git(&repo.tree, &["commit", "-m", "add submodule"]);
    git(&repo.tree, &["push", "origin", "fix/x"]);
    let close = repo.run(&["close", "worker"]);
    let stderr = stderr_of(&close);
    assert!(repo.tree.join("nested/file").is_file());
    assert!(!close.status.success());
    assert!(stderr.contains("containing submodules"), "{stderr}");
}

#[test]
fn group_close_keeps_tree_result_inside_the_table() {
    for (fail, expected) in [
        ("0", "retained:"),
        ("1", "kept: worker window may still be running"),
    ] {
        let repo = Repo::new("niles-managed-group");
        repo.spawn("group", true);
        let close = repo
            .command(&["close", "--all"])
            .env("TMUX_WINDOWS", "niles-group\t0")
            .env("TMUX_FAIL_KILL_WINDOW", fail)
            .output()
            .unwrap();
        assert_command_success("close all", &close);
        let output = stdout_of(&close);
        let tree_row = format!("  group,tree,{expected}");
        assert!(output.contains(&tree_row), "{output}");
        assert_eq!(repo.tree.exists(), fail == "1");
    }
}

#[test]
fn worktree_hook_runs_once_with_env_and_exports_literal_values_to_worker() {
    let repo = Repo::new("niles-worktree-hook");
    let cache = repo.workspace.join("target");
    fs::create_dir_all(&cache).unwrap();
    atomic_write(cache.join("warm"), "dependency").unwrap();
    repo.configure(&format!(
        "  env:\n    CARGO_TARGET_DIR: '{}'\n    LITERAL: '$(touch injected); spaces'\n    NILES_AGENT_DIR: /wrong-worker\n  setup: |\n    test -f \"$CARGO_TARGET_DIR/warm\"\n    printf '%s' \"$LITERAL\" >> setup-runs\n    pwd > setup-cwd",
        cache.display()
    ));
    repo.spawn("first", true);
    repo.spawn("second", false);
    assert_eq!(
        fs::read_to_string(repo.tree.join("setup-runs")).unwrap(),
        "$(touch injected); spaces"
    );
    assert_eq!(
        fs::read_to_string(repo.tree.join("setup-cwd"))
            .unwrap()
            .trim(),
        repo.tree.to_str().unwrap()
    );
    assert!(!repo.tree.join("injected").exists());
    assert!(!repo.tree.join("target").exists());
    let launch = launch::script(&state_dir(&repo.workspace).join("worker/second"));
    let agent = repo.env.bin.join("claude");
    write_executable(
        &agent,
        "#!/bin/sh\nprintf '%s' \"$CARGO_TARGET_DIR\" > worker-cache\nprintf '%s' \"$LITERAL\" > worker-literal\nprintf '%s' \"$NILES_AGENT_DIR\" > worker-agent-dir\n",
    );
    let output = Command::new("sh")
        .arg(launch)
        .current_dir(&repo.tree)
        .env("PATH", path_with_bin(&repo.env.bin))
        .output()
        .unwrap();
    assert_command_success("launch worker", &output);
    assert_eq!(
        fs::read_to_string(repo.tree.join("worker-cache")).unwrap(),
        cache.to_str().unwrap()
    );
    assert_eq!(
        fs::read_to_string(repo.tree.join("worker-literal")).unwrap(),
        "$(touch injected); spaces"
    );
    let agent_dir = fs::read_to_string(repo.tree.join("worker-agent-dir")).unwrap();
    assert_eq!(
        fs::canonicalize(agent_dir).unwrap(),
        state_dir(&repo.workspace).join("worker/second")
    );
    assert!(!repo.tree.join("injected").exists());
}

#[test]
fn failing_worktree_setup_aborts_spawn_and_removes_new_tree() {
    let repo = Repo::new("niles-worktree-hook-failure");
    repo.configure("  setup: 'touch partial; echo setup-failed >&2; exit 7'");
    let output = repo.worktree_spawn("failed", true).output().unwrap();
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("setup-failed")
            && stderr.contains("worktree setup")
            && stderr.contains("exit status: 7"),
        "{stderr}"
    );
    assert!(!repo.tree.exists());
    assert!(!state_dir(&repo.workspace).join("worker/failed").exists());
    assert!(!repo.env.tmux_log().contains("new-window"));
    repo.configure("  setup: 'touch ready'");
    repo.spawn("retry", false);
    assert!(repo.tree.join("ready").exists());
}

#[test]
fn worktree_configuration_does_not_apply_to_plain_or_explicit_tree_spawns() {
    let repo = Repo::new("niles-worktree-hook-scope");
    repo.configure("  env: {HOOK_ONLY: configured}\n  setup: 'exit 99'");
    for (id, tree) in [("plain", false), ("explicit", true)] {
        let mut args = vec!["spawn", "--skill", "solo", id, "Fix"];
        if tree {
            args.extend(["--tree", repo.workspace.to_str().unwrap()]);
        }
        assert_command_success(id, &repo.run(&args));
        let launch = fs::read_to_string(launch::script(
            &state_dir(&repo.workspace).join("worker").join(id),
        ))
        .unwrap();
        assert!(!launch.contains("HOOK_ONLY"));
    }
}

#[test]
fn worktree_setup_uses_eof_stdin_and_keeps_spawn_stdout_clean() {
    let repo = Repo::new("niles-hook-io");
    repo.configure(
        "  setup: 'if read value; then exit 99; fi; echo setup-out; echo setup-err >&2'",
    );
    let command = repo.spawn_command(
        "worker",
        &["--worktree", "fix/x", "--base", "origin/main", "-"],
    );
    let rejected = output_with_stdin(command, &vec![b'x'; 131_071]);
    assert_failure_contains("oversized brief", &rejected, "argument");
    assert!(!stderr_of(&rejected).contains("setup-err") && !repo.tree.exists());
    assert!(git(&repo.workspace, &["branch", "--list", "fix/x"]).is_empty());
    let input = repo.env.root.join("input");
    atomic_write(&input, "unexpected input\n").unwrap();
    let output = repo
        .worktree_spawn("worker", true)
        .stdin(fs::File::open(input).unwrap())
        .output()
        .unwrap();
    assert_command_success("setup stdin/output", &output);
    assert!(stdout_of(&output).contains("spawned: worker"));
    assert!(!stdout_of(&output).contains("setup-out"));
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("setup-out") && stderr.contains("setup-err"),
        "{stderr}"
    );
}

#[test]
fn worktree_setup_cleanup_failure_retains_error_and_blocks_reuse() {
    let repo = Repo::new("niles-hook-cleanup");
    repo.configure("  setup: 'git worktree lock \"$PWD\"; exit 7'");
    let output = repo.worktree_spawn("failed", true).output().unwrap();
    assert!(!output.status.success());
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("exit status: 7")
            && stderr.contains("also failed to remove new tree")
            && stderr.contains("locked"),
        "{stderr}"
    );
    assert!(repo.tree.exists());
    let retry = repo.worktree_spawn("retry", false).output().unwrap();
    assert_failure_contains("retry", &retry, "creation/setup is incomplete");
    assert!(!repo.env.tmux_log().contains("new-window"));
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "write through the existing FIFO to release the blocked setup process; renaming would unlink the pipe"
)]
fn worktree_setup_blocks_concurrent_join_and_reuse_after_interruption() {
    let repo = Repo::new("niles-hook-interrupted");
    let ready = repo.env.root.join("ready");
    let release = repo.env.root.join("release");
    let finished = repo.env.root.join("finished");
    assert!(
        Command::new("mkfifo")
            .args([&ready, &release, &finished])
            .status()
            .unwrap()
            .success()
    );
    repo.configure(&format!(
        "  setup: |\n    echo ready > '{}'\n    read value < '{}'\n    echo finished > '{}'",
        ready.display(),
        release.display(),
        finished.display()
    ));
    let mut creator = repo.worktree_spawn("creator", true).spawn().unwrap();
    // FIFOs synchronize with the real setup process without timing-dependent polling.
    assert_eq!(fs::read_to_string(&ready).unwrap(), "ready\n");
    let join = repo.worktree_spawn("joiner", false).output().unwrap();
    assert_failure_contains("concurrent join", &join, "is busy");
    assert!(!repo.env.tmux_log().contains("new-window"));
    creator.kill().unwrap();
    fs::write(&release, "continue\n").unwrap();
    assert_eq!(fs::read_to_string(&finished).unwrap(), "finished\n");
    assert!(!creator.wait().unwrap().success());
    let retry = repo.worktree_spawn("retry", false).output().unwrap();
    assert_failure_contains("retry", &retry, "creation/setup is incomplete");
    assert!(repo.tree.exists());
    assert!(!repo.env.tmux_log().contains("new-window"));
}
