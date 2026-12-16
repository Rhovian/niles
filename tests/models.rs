#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]

mod common;

use common::*;
use std::fs;
use std::os::unix::fs::symlink;

const DEPLOYMENTS: (&str, u16, &str) = (
    "/model/info",
    200,
    r#"{"data":[
    {"model_name":"chat","model_info":{"id":"a","supported_effort_levels":["low","high"],"max_input_tokens":32,"input_cost_per_token":1,"output_cost_per_token":3}},
    {"model_name":"chat","model_info":{"id":"b","supported_effort_levels":["high","low"],"max_input_tokens":32,"input_cost_per_token":2,"output_cost_per_token":3}},
    {"model_name":"sibling","model_info":{"context_window":99,"supported_effort_levels":["low"]}},
    {"model_name":"sibling","model_info":{"context_window":99,"supported_effort_levels":["high"]}},
    {"model_name":"fixed","model_info":{"reasoning":true,"capabilities":{"effort":{"supported":false}}}},
    {"model_name":"partial","model_info":{"reasoning":true,"supported_effort_levels":["low","high","xhigh"]}},
    {"model_name":"partial","model_info":{"reasoning":true,"capabilities":{"effort":{"max":{"supported":false},"xhigh":{"supported":false}}}}},
    {"model_name":"strings","model_info":{"reasoning_levels":["low","medium","high","max"]}},
    {"model_name":"objects","model_info":{"supported_reasoning_levels":[{"effort":"off"},{"effort":"high"}]}},
    {"model_name":"combined","model_info":{"reasoning_levels":["low","medium","high"],"supported_reasoning_levels":[{"effort":"high"},{"effort":"medium"},{"effort":"low"}]}}
]}"#,
);

#[test]
fn models_prints_cli_catalogues() {
    let env = TestEnv::new("niles-models-test");
    atomic_write(
        env.root.join(".catalogue-repo-marker"),
        "must not load repository configuration",
    )
    .unwrap();
    fs::create_dir_all(state_dir(&env.root)).unwrap();
    atomic_write(state_dir(&env.root).join("manifest.yaml"), "invalid: [").unwrap();
    fs::rename(env.bin.join("codex"), env.bin.join("catalogue-dispatch")).unwrap();
    symlink("catalogue-dispatch", env.bin.join("codex")).unwrap();
    let output = env
        .niles(&env.root, &["models", "--setup", "invalid:selection"])
        .env("PATH", "bin:/usr/bin:/bin")
        .output()
        .unwrap();
    assert_command_success("models", &output);
    let stdout = stdout_of(&output);
    assert!(
        stdout.starts_with("models[11]{family,model,effort,context_window}:\n"),
        "{stdout}"
    );
    assert_eq!(
        stdout.lines().skip(1).map(str::trim).collect::<Vec<_>>(),
        [
            "codex,gpt-6.2-sol,medium,500000",
            "codex,gpt-6.2-sol,high,500000",
            "claude,haiku,high,unknown",
            "pi,provider/fallback,off,789",
            "pi,provider/fallback,minimal,789",
            "pi,provider/fallback,low,789",
            "pi,provider/fallback,medium,789",
            "pi,provider/fallback,high,789",
            "pi,provider/future,low,456",
            "pi,provider/future,high,456",
            "pi,provider/plain,off,100",
        ]
    );
    let url = gateway::models(
        r#"{"data":[{"id":"haiku","max_input_tokens":12,"max_tokens":7},{"id":"other","context_length":400},{"id":"new","context_window":200}]}"#,
    );
    let anthropic = gateway::pages(&[
        (
            "/v1/models",
            200,
            r#"{"data":[{"id":"skip"}],"last_id":"x/y","has_more":true}"#,
        ),
        (
            "/v1/models?after_id=x%2Fy",
            200,
            r#"{"data":[{"id":"new","supported_effort_levels":null,"capabilities":{"effort":{"low":{"supported":true},"high":{"supported":false}}}}]}"#,
        ),
    ]);
    let lite = gateway::pages(&[DEPLOYMENTS]);
    env.routes(&format!("claude:haiku: {{via: {url}}}, codex:other: {{via: {url}}}, pi:*: {{via: {url}}},
        pi:new: {{via: {anthropic}, catalogue: anthropic, key_env: NILES_TEST_KEY}}, codex:chat: {{via: {lite}, catalogue: litellm}},
        codex:sibling: {{via: {lite}, catalogue: litellm}}, pi:partial: {{via: {lite}, catalogue: litellm}}"));
    let routed = env.run(&["models"]);
    assert_command_success("routed models", &routed);
    let listed = stdout_of(&routed);
    for row in [
        "claude,haiku,,unknown",
        "codex,other,,400",
        "claude,haiku,unknown,12,7,unknown",
        "pi,new,low,unknown",
        "pi,new,unknown,unknown,unknown,true,",
        "pi,partial,,unknown",
        "codex,chat,unknown,32,unknown,true,unknown,3,",
        "codex,chat,low,unknown",
        "codex,chat,high,unknown",
        "codex,sibling,,99",
    ] {
        assert!(listed.contains(row), "missing {row} in {listed}");
    }
    for row in [
        "claude,haiku,high",
        "claude,other,",
        "pi,new,high",
        "codex,chat,minimal",
        "pi,provider/",
    ] {
        assert!(!listed.contains(row), "unexpected {row} in {listed}");
    }
    env.routes("");
    fs::remove_file(env.bin.join("codex")).unwrap();
    for (script, cause) in [
        (
            "#!/bin/sh\necho catalogue-denied >&2\nexit 9\n",
            "catalogue-denied",
        ),
        (
            "#!/bin/sh\nprintf '%s' '{\"private_payload\":\"do-not-dump-response\"}'\n",
            "missing field `models`",
        ),
    ] {
        write_executable(&env.bin.join("codex"), script);
        let output = env.run(&["models"]);
        assert_failure_contains("catalogue failure", &output, cause);
        assert!(!stderr_of(&output).contains("do-not-dump-response"));
        let available = stdout_of(&output);
        assert!(available.starts_with("models[9]"), "{available}");
        assert!(
            available.contains("claude,haiku,high") && available.contains("pi,provider/future,low")
        );
        assert!(!available.contains("codex,gpt-6.2-sol"));
    }
}

#[test]
fn check_reports_saved_fields_even_when_startup_or_catalogues_fail() {
    let env = TestEnv::new("niles-model-audit");
    let via = gateway::pages(&[DEPLOYMENTS; 2]);
    let r = format!("{{via: {via}, catalogue: litellm}}");
    env.routes(&format!("pi:partial: {r}, pi:sibling: {r}, pi:fixed: {r}, pi:objects: {r}, codex:strings: {r}, codex:combined: {r}"));
    let body = "entry: lead
entry_agent: codex
tiers:
  standard:
    primary: codex
    secondaries: [codex:gpt-6.2-sol, codex:gpt-6.2-sol:low, codex:gone:high, pi:provider/plain:off, claude:haiku:high, codex:gpt-6.1-sol:high]
  economy:
    primary: codex:hidden-model
    secondaries: [pi:partial:max, pi:partial:high, pi:partial:xhigh, pi:sibling:xhigh, pi:fixed:max, codex:strings:xhigh, pi:objects:xhigh, codex:combined:xhigh, pi:objects:off, codex:strings:high, codex:strings:max, codex:combined:high]
";
    let manifest = state_dir(&env.root).join("manifest.yaml");
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    atomic_write(&manifest, body).unwrap();
    let mut codex: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/catalogues/codex.json")).unwrap();
    codex
        .get_mut("models")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "slug": "gpt-6.1-sol", "visibility": "list",
            "supported_reasoning_levels": [{"effort": "high"}]
        }));
    write_executable(
        &env.bin.join("codex"),
        &format!("#!/bin/sh\nprintf '%s' '{codex}'\n"),
    );
    fs::remove_file(env.bin.join("claude")).unwrap();
    write_executable(
        &env.bin.join("pi"),
        "#!/bin/sh\necho access-denied >&2\nexit 9\n",
    );
    let registry = env.home.join(".niles/projects");
    fs::create_dir_all(&registry).unwrap();
    symlink(&env.root, registry.join("legacy")).unwrap();
    symlink(env.root.join("other"), registry.join("other")).unwrap();

    for (args, project) in [
        (&["models", "check"][..], env.root.to_str().unwrap()),
        (&["models", "check", "--all"][..], "legacy"),
    ] {
        let output = env
            .niles(&env.root, args)
            .env("PATH", "bin:/usr/bin:/bin")
            .output()
            .unwrap();
        assert_command_success("models check", &output);
        let stdout = stdout_of(&output);
        for (field, detail) in [
            ("entry_agent", "\"codex\" — malformed spec"),
            ("tiers.standard.primary", "\"codex\" — malformed spec"),
            (
                "tiers.standard.secondaries[0]",
                "\"codex:gpt-6.2-sol\" — missing effort",
            ),
            (
                "tiers.standard.secondaries[1]",
                "effort \"low\" is not supported",
            ),
            (
                "tiers.standard.secondaries[2]",
                "\"codex:gone:high\" — model ID is unlisted",
            ),
            ("tiers.standard.secondaries[3]", "pi catalogue unknown"),
            (
                "tiers.standard.secondaries[4]",
                "claude catalogue unknown: CLI not installed",
            ),
            ("tiers.economy.primary", "successor codex:gpt-6.2-sol"),
            ("tiers.economy.primary", "2026-12-23T20:00:00Z"),
        ] {
            let prefix = format!("{project:?} {field} ");
            assert!(
                stdout
                    .lines()
                    .any(|line| line.starts_with(&prefix) && line.contains(detail)),
                "{prefix} {detail}\n{stdout}"
            );
        }
        for (model, level, choices) in [
            ("pi:partial", "max", ""),
            ("pi:sibling", "xhigh", ""),
            ("pi:fixed", "max", ""),
            ("codex:strings", "xhigh", " (available: low, medium, high)"),
            ("codex:strings", "max", " (available: low, medium, high)"),
            ("pi:objects", "xhigh", " (available: off, high)"),
            ("codex:combined", "xhigh", " (available: low, medium, high)"),
        ] {
            let rejected =
                format!(r#""{model}:{level}" — effort "{level}" is not supported{choices}"#);
            let found = stdout.lines().any(|row| row.ends_with(&rejected));
            assert!(found, "missing {rejected} in {stdout}");
        }
        for allowed in [
            "pi:partial:high",
            "pi:partial:xhigh",
            "pi:objects:off",
            "codex:strings:high",
            "codex:combined:high",
            "tiers.standard.secondaries[5]",
        ] {
            assert!(!stdout.contains(allowed), "{stdout}");
        }
        assert_eq!(
            stdout.contains("\"other\" — manifest unknown"),
            args.contains(&"--all")
        );
    }
    assert_eq!(fs::read_to_string(manifest).unwrap(), body);
    assert!(!env.tmux_log.exists());
}
