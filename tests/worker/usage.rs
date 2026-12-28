use super::support::*;

#[test]
fn usage_reads_worker_and_live_lead_from_claude_store() {
    let agent = "claude:kimi:high";
    let env = TestEnv::with_manifest("niles-usage", agent);
    let prices = r#"{"data":[{"id":"kimi","pricing":{"prompt":"0.5","completion":"2","input_cache_read":"0.25","input_cache_write":"3"}}]}"#;
    let url = gateway::pages(&[
        prices,
        r#"{"data":[{"id":"kimi","pricing":{"prompt":1,"completion":1,"input_cache_read":1}}]}"#,
        r#"{"data":[{"id":"kimi","pricing":{"prompt":-1,"completion":1,"input_cache_read":1,"input_cache_write":1}}]}"#,
        r#"{"data":[{"id":"kimi","pricing":{"prompt":0,"completion":0,"input_cache_read":0,"input_cache_write":0}}]}"#,
        r#"{"data":[{"id":"kimi","pricing":{"prompt":"private-fixture-value"}}]}"#,
    ].map(|body|("/v1/models",200,body)));
    env.routes(&format!("claude:kimi: {{via: {url}}}"));
    assert_command_success("spawn", &env.spawn("solo", &["impl", "Task"]));
    let path = state_dir(&env.root).join("worker/impl/meta.json");
    edit_json(&path, |meta| {
        meta.as_object_mut().unwrap().remove("execution").unwrap();
    });
    let meta = read_json(path);
    write_executable(&env.bin.join("claude"), "#!/bin/sh\nexit 0\n");
    let in_lead = |args: &[&str]| {
        let mut cmd = env.niles(&env.root, args);
        cmd.env("TMUX_PANE", "%9").env("NILES_LOG", "info");
        cmd
    };
    let start = in_lead(&["start", "--keep-skills"]).output().unwrap();
    assert_command_success("lead", &start);
    let mut sessions = fs::read_dir(state_dir(&env.root).join("sessions")).unwrap();
    let dir = sessions.next().unwrap().unwrap().path();
    // The stub has exited. Model a still-running lead for the pane probes below.
    edit_json(dir.join("session.json"), |meta| {
        meta.as_object_mut().unwrap().remove("ended_at").unwrap();
        *meta.pointer_mut("/execution/capabilities/cancel").unwrap() = true.into();
    });
    let lead_meta = read_json(dir.join("session.json"));
    let store = env.home.join(".claude/projects/project");
    fs::create_dir_all(&store).unwrap();
    for (record, tokens) in [(&meta, 7), (&lead_meta, 11)] {
        let id = json_field(record, "/session_link/session_id")
            .as_str()
            .unwrap();
        atomic_write(store.join(format!("{id}.jsonl")), format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-01-02T04:00:00Z\",\"message\":{{\"id\":\"{id}\",\"model\":\"opus\",\"usage\":{{\"input_tokens\":{tokens},\"output_tokens\":2,\"cache_read_input_tokens\":3,\"cache_creation_input_tokens\":4}}}}}}\n"
        )).unwrap();
    }
    let output = in_lead(&["usage"]).output().unwrap();
    assert_command_success("usage", &output);
    assert_eq!(stderr_of(&output), "");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = json.get("sessions").unwrap().as_array().unwrap();
    let [worker, lead] = array(rows);
    assert!(json_field(worker, "/execution").is_null());
    assert_eq!(json_field(worker, "/state"), "unknown");
    assert_eq!(json_field(lead, "/execution/mode"), "native-tui");
    assert_eq!(json_field(lead, "/execution/capabilities/cancel"), true);
    assert_eq!(json_field(worker, "/usage/estimated_cost_usd"), 20.25);
    assert_eq!(json_field(lead, "/usage/estimated_cost_usd"), 22.25);
    let paths = ["/id", "/skill", "/entry", "/agent", "/usage/input_tokens"];
    assert_eq!(
        serde_json::json!(
            rows.iter()
                .map(|row| paths.map(|path| row.pointer(path).unwrap()))
                .collect::<Vec<_>>()
        ),
        serde_json::json!([
            ["impl", "solo", false, agent, 7],
            [json_field(&lead_meta, "/id"), "lead", true, agent, 11]
        ])
    );
    assert_eq!(lead.get("state"), Some(&serde_json::json!("working")));
    assert!(lead.pointer("/usage/state").is_none());
    for (flag, cost, warning) in [
        ("TMUX_PANE_MISSING", None, ""),
        ("TMUX_PANE_EMPTY", None, ""),
        ("TMUX_PANE_UNCERTAIN", Some(0.0), ""),
        ("TMUX_PANE_MISSING", None, "warning: cost unknown\n"),
        ("TMUX_PANE_DEAD", None, ""),
    ] {
        if flag == "TMUX_PANE_DEAD" {
            let replacement = gateway::models(prices);
            env.routes(&format!("claude:kimi: {{via: {replacement}}}"));
        }
        let output = in_lead(&["usage"]).env(flag, "1").output().unwrap();
        assert_command_success("usage with unavailable lead", &output);
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            json_field(&json, "/sessions/0/usage/estimated_cost_usd"),
            &serde_json::json!(cost)
        );
        assert_eq!(stderr_of(&output), warning);
        assert_eq!(json_field(&json, "/sessions/1/state"), "waiting");
        assert_eq!(json_field(&json, "/sessions/1/usage/input_tokens"), 11);
    }
    let log = fs::read_to_string(env.home.join(".niles/logs/diagnostics.jsonl")).unwrap();
    assert!(log.contains("\"operation\":\"worker_cost\""));
}
