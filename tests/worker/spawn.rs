use super::headless;
use super::support::*;
use uuid::Uuid;

#[test]
fn manifest_tiers_bound_spawn_before_worker_state() {
    let env = TestEnv::with_manifest("niles-worker-groups", "claude");
    let path = state_dir(&env.root).join("manifest.yaml");
    let haiku = "claude:claude-haiku-4-5-20251001";
    let standard = "codex:gpt-6-sol:medium";
    let body = format!(
        "entry: lead\nentry_agent: {standard}\ntiers:\n  standard: {{primary: {standard}, secondaries: [{haiku}]}}\n  economy: {{primary: {haiku}, secondaries: []}}\n"
    );
    atomic_write(&path, body).unwrap();
    env.routes(&format!(
        "claude:*: {{via: http://127.0.0.1:3424}}, {haiku}: {{via: http://127.0.0.1:3425}}, codex:gpt-6-luna: {{via: http://127.0.0.1:3426}}"
    ));
    use serde_json::json;
    let explicit = json!("explicit_agent");
    let economy = json!({"tier":"economy"});
    for (id, flags, agent, selection) in [
        ("default", &[][..], standard, json!("default_standard")),
        ("economy", &["--tier", "economy"], haiku, economy),
        ("listed", &["--agent", haiku], haiku, explicit),
    ] {
        let result = env.spawn("solo", &[&[id][..], flags, &["Task"]].concat());
        assert_command_success(id, &result);
        let dir = state_dir(&env.root).join(format!("worker/{id}"));
        let meta = read_json(dir.join("meta.json"));
        assert_eq!(json_field(&meta, "/agent"), agent);
        assert_eq!(json_field(&meta, "/provenance/selection"), &selection);
        assert!(meta.get("setup").is_none());
        let script = fs::read_to_string(launch::script(&dir)).unwrap();
        for var in [
            "ANTHROPIC_BASE_URL='http://127.0.0.1:3425'",
            "ANTHROPIC_MODEL=claude-haiku-4-5-20251001",
        ] {
            assert_eq!(script.contains(var), agent == haiku, "{script}");
        }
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
    let spec = "codex:gpt-6.2-sol:xhigh";
    let env = TestEnv::with_manifest("niles-worker-tier-fixtures", spec);
    headless_by_default(&env);
    env.routes("codex:gpt-6.2-sol: {via: https://example.test/api/v1/, billing: api-key, key_env: NILES_TEST_KEY}");
    let args = [
        "codex-hi",
        "--mode",
        "native-tui",
        "--agent",
        spec,
        "Fix",
        "auth",
    ];
    let codex_spawn = env.spawn("solo", &args);
    assert_command_success("codex tiered spawn", &codex_spawn);
    let dir = state_dir(&env.root).join("worker/codex-hi");
    let meta = read_json(dir.join("meta.json"));
    assert_eq!(json_field(&meta, "/execution/mode"), "native-tui");
    assert_eq!(json_field(&meta, "/execution/billing/gateway"), "api-key");
    assert_eq!(json_field(&meta, "/execution/capabilities/cancel"), false);
    let stdout = stdout_of(&codex_spawn);
    for (field, expected) in [
        ("agent", spec),
        ("agent_family", "codex"),
        ("model", "gpt-6.2-sol"),
        ("effort", "xhigh"),
    ] {
        assert!(stdout.contains(&format!("{field}: {expected}")));
        assert_eq!(json_field(&meta, &format!("/{field}")), expected);
    }
    assert_eq!(json_field(&meta, "/skill"), "solo");
    let created = json_field(&meta, "/created_at").as_str().unwrap();
    chrono::DateTime::parse_from_rfc3339(created).unwrap();

    let codex_launch = fs::read_to_string(launch::script(&dir)).unwrap();
    assert!(!codex_launch.contains("mcp_servers.niles"));
    for flag in [
        "'--dangerously-bypass-approvals-and-sandbox'",
        "'--model' 'gpt-6.2-sol'",
        "'--config' 'model_reasoning_effort=\"xhigh\"'",
        r#"model_provider="niles""#,
        r#"model_providers.niles.base_url="https://example.test/api/v1""#,
        r#"model_providers.niles.wire_api="responses""#,
        r#"model_providers.niles.env_key="NILES_TEST_KEY""#,
    ] {
        assert!(codex_launch.contains(flag), "{codex_launch}");
    }
    write_executable(&env.bin.join("codex-acp"), headless::PEER);
    assert_failure_contains(
        "wrong billing",
        &env.spawn("solo", &["mismatch", "Fix"]),
        "disagrees with the configured route",
    );
    let key = Uuid::new_v4().to_string();
    let mut spawn = env.spawn_command("solo", &["routed", "--billing", "api-key", "Fix"]);
    let output = spawn.env("NILES_TEST_KEY", &key).output().unwrap();
    assert_command_success("gateway ACP", &output);
    let dir = state_dir(&env.root).join("worker/routed");
    let meta = read_json(dir.join("meta.json"));
    assert!(!meta.to_string().contains(&key));
    assert_eq!(json_field(&meta, "/execution/mode"), "headless");
    assert_eq!(json_field(&meta, "/execution/billing/gateway"), "api-key");
    assert_eq!(
        json_field(&meta, "/execution/capabilities/resume"),
        "negotiated"
    );
    let session = fs::read_to_string(dir.join("acp.json")).unwrap();
    assert!(!session.contains(&key) && !session.contains("forced_login_method"));
    for (file, field, wrong) in [
        ("acp.json", "/family", "claude"),
        ("acp.json", "/billing", "Subscription"),
        ("meta.json", "/execution/billing/gateway", "subscription"),
    ] {
        let path = dir.join(file);
        let saved = fs::read(&path).unwrap();
        edit_json(&path, |value| {
            *value.pointer_mut(field).unwrap() = wrong.into()
        });
        let attempt = env.run(&["acp", dir.to_str().unwrap(), "go"]);
        assert_failure_contains(field, &attempt, "disagrees with launch");
        atomic_write(path, saved).unwrap();
    }
    headless::gateway_turn(&env, &dir);
    let config = read_json(env.root.join("provider.json"));
    assert_eq!(json_field(&config, "/model_provider"), "niles");
    let provider = json_field(&config, "/model_providers/niles");
    for (key, expected) in [
        ("/env_key", "NILES_TEST_KEY"),
        ("/base_url", "https://example.test/api/v1"),
        ("/wire_api", "responses"),
    ] {
        assert_eq!(json_field(provider, key), expected);
    }
    env.routes("");
    headless::rejected_restart(&env, &dir);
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
            "ArCHive",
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

#[test]
fn pi_launch_registers_gateway_limits_and_reports_acp_usage_without_login() {
    use serde_json::json;
    use std::process::Command;
    let listed = r#"{"data":[{"id":"moon/kimi","context_window":8192,"max_tokens":1024,"reasoning":true,"supported_effort_levels":["off","xhigh","max"]}]}"#;
    let reasoning =
        r#"{"data":[{"id":"moon/kimi","context_window":8192,"max_tokens":1024,"reasoning":true}]}"#;
    let excluded = r#"{"data":[{"id":"moon/kimi","supported_effort_levels":null,"capabilities":{"effort":{"low":{"supported":true},"xhigh":{"supported":null},"max":{"supported":false}}}}]}"#;
    let page = |body| ("/v1/models", 200, body);
    let via = gateway::pages(&[
        ("/v1/models", 503, ""),
        page(listed),
        page(excluded),
        page(reasoning),
        page(listed),
    ]);
    let env = TestEnv::with_manifest("pi-route", "pi:moon/kimi:off");
    env.routes(&format!(
        "pi:moon/kimi: {{via: {via}, key_env: NILES_TEST_KEY}}"
    ));
    write_executable(&env.bin.join("pi-acp"), headless::PEER);
    write_executable(
        &env.bin.join("pi"),
        r#"#!/usr/bin/env node
const fs = require('node:fs'), arg=k=>process.argv[process.argv.indexOf(k)+1];
import(require('node:url').pathToFileURL(arg('--extension'))).then(({default:install})=>install({
  registerProvider(name,p) {
    const [m]=p.models;
    fs.writeFileSync('pi.json',JSON.stringify({
      selected:arg('--provider'),name,api:p.api,url:p.baseUrl,key:p.apiKey,id:m.id,
      context:m.contextWindow,output:m.maxTokens,reasoning:m.reasoning,
      high:m.thinkingLevelMap?.high,xhigh:m.thinkingLevelMap?.xhigh,max:m.thinkingLevelMap?.max}));
  },
  on(event,cb) { if(event==='message_end') cb({message:{role:'assistant',usage:{input:5,output:3,cacheRead:2,cacheWrite:1}}}); }
}));
"#,
    );
    let worker = state_dir(&env.root).join("worker");
    let log = env.home.join(".niles/logs/diagnostics.jsonl");
    let check = |context, output, reasoning, high, max| {
        let path = env.root.join("pi.json");
        assert_eq!(
            read_json(&path),
            json!({
                "selected":"niles", "name":"niles", "api":"openai-responses", "url":format!("{via}/v1"),
                "key":"$NILES_TEST_KEY", "id":"moon/kimi", "context":context, "output":output,
                "reasoning":reasoning, "high":high, "xhigh":"xhigh", "max":max
            })
        );
        fs::remove_file(path).unwrap();
    };
    for (id, context, output, reasoning, high, max) in [
        ("offline", 128000, 16384, None, Some("high"), Some("max")),
        ("native", 8192, 1024, Some(true), None, Some("max")),
        ("excluded", 128000, 16384, Some(true), Some("high"), None),
    ] {
        let launch = env
            .spawn_command("solo", &[id, "Task"])
            .env("NILES_LOG", "info")
            .output()
            .unwrap();
        assert_command_success(id, &launch);
        assert_eq!(stderr_of(&launch), "", "{id}");
        let history = fs::read_to_string(&log).unwrap();
        assert_eq!(
            history.matches(r#""operation":"gateway_metadata""#).count(),
            1
        );
        let result = Command::new("sh")
            .env_clear()
            .env("HOME", &env.home)
            .env("NILES_TEST_KEY", "fixture")
            .arg(launch::script(&worker.join(id)))
            .current_dir(&env.root)
            .env("PATH", path_with_bin(&env.bin))
            .output()
            .unwrap();
        assert_command_success(id, &result);
        check(context, output, reasoning, high, max);
    }
    headless_by_default(&env);
    assert_command_success("ACP", &env.spawn("solo", &["job", "Task"]));
    let dir = worker.join("job");
    atomic_write(dir.join("usage.jsonl"), "[\"torn").unwrap();
    headless::gateway_turn(&env, &dir);
    check(8192, 1024, Some(true), Some("high"), Some("max"));
    headless::assert_job_tokens(&env, [5, 3, 2, 1]);
}
