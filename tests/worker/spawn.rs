use super::support::*;

#[test]
fn manifest_tiers_bound_spawn_before_worker_state() {
    let env = TestEnv::with_manifest("niles-worker-groups", "claude");
    let path = state_dir(&env.root).join("manifest.yaml");
    let haiku = "claude:claude-haiku-4-5-20251001";
    let body = format!(
        "entry: lead\nentry_agent: codex:gpt-6-sol:medium\ntiers:\n  standard: {{primary: codex:gpt-6-sol:medium, secondaries: [{haiku}]}}\n  economy: {{primary: {haiku}, secondaries: []}}\n"
    );
    atomic_write(&path, body).unwrap();
    for (id, flags, agent) in [
        ("default", &[][..], "codex:gpt-6-sol:medium"),
        ("economy", &["--tier", "economy"], haiku),
        ("listed", &["--agent", haiku], haiku),
    ] {
        let result = env
            .spawn_command("solo", &[id])
            .args(flags)
            .arg("Task")
            .output()
            .unwrap();
        assert_command_success(id, &result);
        let meta = fs::read_to_string(state_dir(&env.root).join(format!("worker/{id}/meta.json")))
            .unwrap();
        assert!(meta.contains(&format!("\"agent\": \"{agent}\"")), "{meta}");
        assert!(!meta.contains("\"setup\""));
    }
    let launch = env.spawn(
        "niles",
        &[
            "any-skill",
            "--tier",
            "economy",
            "--with",
            "codex-trim",
            "Task",
        ],
    );
    assert_command_success("unbound skill with shared tier", &launch);
    assert_failure_contains(
        "unconfigured tier",
        &env.spawn("niles", &["tier", "--tier", "frontier", "Task"]),
        "does not list tier frontier",
    );
    for (id, agent) in [
        ("unlisted", "codex:gpt-6-luna:medium"),
        ("effort", "codex:gpt-6-sol:low"),
        ("missing", "codex:gpt-6-sol"),
    ] {
        let result = env.spawn("solo", &[id, "--agent", agent, "Task"]);
        assert_failure_contains(id, &result, "allowed agents");
        assert!(!state_dir(&env.root).join("worker").join(id).exists());
    }
}

#[test]
fn spawn_in_another_tree_keeps_worker_state_in_workspace() {
    let env = TestEnv::with_manifest("niles-worker-tree", "claude");
    let tree = env.root.join("other-tree");
    fs::create_dir(&tree).unwrap();
    let tree_arg = tree.to_str().unwrap();
    let spawn = env.spawn("solo", &["other", "--tree", tree_arg, "Fix"]);
    assert_command_success("spawn in another tree", &spawn);
    assert!(env.tmux_log().contains(&format!("-c {tree_arg} ")));
    let workers = env.run(&["workers"]);
    assert_command_success("workers with tree", &workers);
    let listing: serde_json::Value = serde_json::from_slice(&workers.stdout).unwrap();
    assert_eq!(json_field(&listing, "/workers/0/tree"), tree_arg);
}

#[test]
fn spawn_requires_a_reachable_session_on_the_selected_backend() {
    let env = TestEnv::with_manifest("niles-worker-no-tmux", "claude");

    let spawn = env
        .spawn_command("solo", &["auth-fix", "Fix"])
        .env_remove("TMUX")
        .output()
        .unwrap();

    assert_failure_contains("spawn outside tmux", &spawn, "must run inside tmux");
    let stderr = stderr_of(&spawn);
    assert!(stderr.contains("bare `niles`"), "{stderr}");
    let disconnected = env
        .spawn_command("solo", &["auth-fix", "Fix"])
        .env("NILES_BACKEND", "herdr")
        .env("HERDR_SOCKET_PATH", env.root.join("missing.sock"))
        .env("HERDR_PANE_ID", "w1:p1")
        .output()
        .unwrap();
    assert_failure_contains("disconnected Herdr", &disconnected, "missing.sock");
    // Refusing is the point: no window, no session, no worker directory left behind.
    assert!(!state_dir(&env.root).join("worker/auth-fix").exists());
    assert!(!env.tmux_log.exists());
}

#[test]
fn spawn_maps_model_effort_specs_into_worker_launches_and_metadata() {
    let env = TestEnv::with_manifest("niles-worker-tier-test", "codex:gpt-6.2-sol:xhigh");
    headless_by_default(&env);

    let codex_spawn = env
        .spawn_command(
            "solo",
            &[
                "codex-hi",
                "--mode",
                "native-tui",
                "--agent",
                "codex:gpt-6.2-sol:xhigh",
                "Fix",
                "auth",
            ],
        )
        .output()
        .unwrap();
    assert_command_success("codex tiered spawn", &codex_spawn);
    let codex_stdout = stdout_of(&codex_spawn);
    assert!(codex_stdout.contains("agent: codex:gpt-6.2-sol:xhigh"));
    assert!(codex_stdout.contains("agent_family: codex"));
    assert!(codex_stdout.contains("model: gpt-6.2-sol"));
    assert!(codex_stdout.contains("effort: xhigh"));

    let codex_meta =
        fs::read_to_string(state_dir(&env.root).join("worker/codex-hi/meta.json")).unwrap();
    let codex_meta_json: serde_json::Value = serde_json::from_str(&codex_meta).unwrap();
    assert!(codex_meta.contains(r#""agent": "codex:gpt-6.2-sol:xhigh""#));
    assert!(codex_meta.contains(r#""skill": "solo""#));
    chrono::DateTime::parse_from_rfc3339(
        codex_meta_json
            .pointer("/created_at")
            .unwrap()
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(codex_meta.contains(r#""agent_family": "codex""#));
    assert!(codex_meta.contains(r#""model": "gpt-6.2-sol""#));
    assert!(codex_meta.contains(r#""effort": "xhigh""#));

    let codex_launch =
        fs::read_to_string(state_dir(&env.root).join("worker/codex-hi/launch.sh")).unwrap();
    assert!(codex_launch.contains("'--dangerously-bypass-approvals-and-sandbox'"));
    assert!(codex_launch.contains("'--model' 'gpt-6.2-sol'"));
    assert!(codex_launch.contains("'--config' 'model_reasoning_effort=\"xhigh\"'"));
    assert!(!codex_launch.contains("mcp_servers.niles"));
}

#[test]
fn spawn_rejects_invalid_input_before_writing_a_worker() {
    let env = TestEnv::with_manifest("niles-worker-invalid-input", "claude");
    let missing = env.root.join("missing");
    for (id, skill, flags, error, bare) in [
        (
            "escape",
            "solo",
            &["--handoff-from", "../other"][..],
            "worker id may only contain",
            true,
        ),
        (
            "billing",
            "solo",
            &["--mode", "headless"][..],
            "requires --billing subscription",
            true,
        ),
        (
            "adapter",
            "solo",
            &["--mode", "headless", "--billing", "subscription"][..],
            "ACP adapter claude-agent-acp not found on PATH",
            false,
        ),
        (
            "archive",
            "solo",
            &[][..],
            "worker id 'archive' is reserved",
            true,
        ),
        (
            "auth-fix",
            "solo",
            &["--task", "archive"],
            "task label 'archive' is reserved",
            true,
        ),
        (
            "bad-worker",
            "solo",
            &["--agent", "claude:opus:turbo"],
            "not listed in the manifest tiers",
            true,
        ),
        (
            "future-worker",
            "solo",
            &["--agent", "codex:gpt-5.7:xhigh"],
            "not listed in the manifest tiers",
            true,
        ),
        (
            "job",
            "lead",
            &["--agent", "claude:sonnet:high"],
            "entry skill",
            false,
        ),
        (
            "job",
            "unbound",
            &["--agent", "claude:sonnet:high"],
            "skill `unbound` has no SKILL.md or SKILL.ref",
            false,
        ),
        (
            "other",
            "solo",
            &["--tree", missing.to_str().unwrap()],
            "failed to resolve tree",
            false,
        ),
    ] {
        let mut command = env.spawn_command(skill, &[id]);
        command.args(flags).arg("Task");
        if bare {
            command.env_remove("TMUX");
        }
        if id == "adapter" {
            command.env("PATH", &env.bin);
        }
        let output = command.output().unwrap();
        assert_failure_contains(id, &output, error);
        assert!(!state_dir(&env.root).join("worker").join(id).exists());
    }

    write_spawn_manifest(&env.root, "pi:anthropic/claude-sonnet:high");
    headless_by_default(&env);
    write_executable(&env.bin.join("pi-acp"), "#!/bin/sh\nexit 1\n");
    for (id, args, error) in [
        (
            "api",
            &["api", "--billing", "api-key", "Task"][..],
            "API-key adapters are not qualified",
        ),
        (
            "provider",
            &["provider", "Task"][..],
            "headless pi requires an explicit openai/<model>",
        ),
    ] {
        assert_failure_contains(id, &env.spawn("solo", args), error);
        assert!(!state_dir(&env.root).join("worker").join(id).exists());
    }
}

#[test]
fn a_manifest_is_required_even_with_an_agent_override() {
    let env = TestEnv::new("spawn-missing-manifest");
    for args in [&["job", "task"][..], &["job", "--agent", "claude", "task"]] {
        assert_failure_contains(
            "missing manifest",
            &env.spawn("worker", args),
            "does not exist",
        );
    }
    assert!(!state_dir(&env.root).join("worker/job").exists());
}
