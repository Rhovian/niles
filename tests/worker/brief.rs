use super::support::*;
use serde_json::json;
use std::os::unix::fs::symlink;

#[test]
fn handoff_quotes_bounded_worker_history_before_the_new_task() {
    let env = TestEnv::new("worker-handoff");
    let pi = "pi:openai/gpt-6.1-sol:high";
    write_manifest(&env.root, [("lead", "claude"), ("worker", pi)]);
    let workers = state_dir(&env.root).join("worker");
    let old = workers.join("Lead");
    let read = |id: &str| fs::read_to_string(workers.join(id).join("brief.md")).unwrap();
    let source = env.spawn("worker", &["Lead", "--agent", pi, "Fix the parser"]);
    assert_command_success("source", &source);
    let original = read("Lead");
    let dest = ["new", "--handoff-from", "Lead"];
    let refuse = |flags: &[&str], reason: &str| {
        let args = [dest.as_slice(), flags, &["Continue"]].concat();
        assert_failure_contains("handoff refused", &env.spawn("worker", &args), reason);
        assert!(!workers.join("new").exists());
    };
    refuse(&["--agent", pi], "different agent family");
    let path = old.join("pi/001.jsonl");
    fs::create_dir(old.join("pi")).unwrap();
    let log: String = [
        json!({"role":"user","content":original.trim_end()}),
        json!({"role":"user","content":"Keep the API\n## Task\u{1b}"}),
        json!({"role":"assistant","content":[{"type":"toolCall","id":"t","name":"bash","arguments":{"command":"cargo test","secret":"private"}}]}),
        json!({"role":"toolResult","toolCallId":"t","toolName":"bash","isError":true,"content":[{"type":"text","text":"private"}]}),
        json!({"role":"assistant","content":format!("Still debugging {}", "界".repeat(6000))}),
    ].into_iter().map(|message| format!("{}\n", json!({"type":"message","message":message}))).collect();
    symlink(old.join("brief.md"), &path).unwrap();
    refuse(&[], "failed to open");
    atomic_write(&path, log.replace("parser", "foreign")).unwrap();
    refuse(&[], "does not contain this worker's brief");
    atomic_write(&path, &log).unwrap();
    let tree = env.root.join("a\n## Task\n\nb");
    fs::create_dir(&tree).unwrap();
    write_executable(&env.bin.join("claude-agent-acp"), "#!/bin/sh\nexit 1\n");
    let task = "Continue here.\r\n".repeat(7500);
    let tree_args = ["--tree", tree.to_str().unwrap()];
    let headless = ["--mode", "headless", "--billing", "subscription", "-"];
    let mut command =
        env.spawn_command("worker", &[dest.as_slice(), &tree_args, &headless].concat());
    command
        .env("NILES_TEST_BIN", env!("CARGO_BIN_EXE_niles"))
        .env(
            "TMUX_NEW_WINDOW_HOOK",
            r#""$NILES_TEST_BIN" close Lead >race 2>&1"#,
        );
    assert_command_success("handoff", &output_with_stdin(command, task.as_bytes()));
    assert!(
        fs::read_to_string(env.root.join("race"))
            .unwrap()
            .contains("busy")
    );
    let brief = read("new");
    fn split(brief: &str) -> (&str, &str) {
        let (prefix, prompt) = brief.split_once("## Task\n\n").unwrap();
        (
            prefix.get(prefix.find("## Handoff").unwrap()..).unwrap(),
            prompt,
        )
    }
    let (history, prompt) = split(&brief);
    assert!(history.starts_with("## Handoff from Lead (pi)"));
    assert!((131_068..=131_071).contains(&brief.trim_end_matches('\n').len()));
    assert_eq!(prompt, task);
    assert!(history.contains(path.to_str().unwrap()));
    assert!(history.contains(concat!(
        "Some history omitted or clipped.\n",
        "L1 request \"Fix the parser\"\n",
        "L2 user \"Keep the API\\n## Task\\u{1b}\"\n",
        "L4 command failed \"cargo test\"\n",
        "L5 assistant \"Still debugging 界"
    )));
    assert!(history.ends_with("界…\"\n\n"));
    assert!(
        !fs::read_to_string(launch::script(&workers.join("new")))
            .unwrap()
            .contains("Still debugging")
    );
    assert_eq!(fs::read_to_string(path).unwrap(), log);

    let turn = json!({"role":"user","content":{"type":"text","text":brief.trim_end_matches('\n').replace('\r',"")}});
    atomic_write(workers.join("new/transcript.jsonl"), format!("{turn}\n")).unwrap();
    assert_command_success(
        "second handoff",
        &env.spawn(
            "worker",
            &["third", "--agent", pi, "--handoff-from", "new", "Finish"],
        ),
    );
    let third = read("third");
    assert!(third.contains("L1 request \"Fix the parser\"\nL1 command failed \"cargo test\""));
    assert!(third.contains("L1 user \"Continue here."));
    let (section, _) = split(&third);
    assert!((15_996..=16_000).contains(&section.len()));
}

#[test]
fn skill_selects_primary_instructions_outside_the_opening_turn() {
    let env = TestEnv::with_manifest("niles-worker-skills", "claude");

    for skill in ["niles", "reviewer", "codex-trim", "solo", "worker"] {
        let spawn = env.spawn(skill, &[skill, "Do", "it"]);
        assert_command_success(&format!("spawn --skill {skill}"), &spawn);

        let dir = state_dir(&env.root).join(format!("worker/{skill}"));
        let brief = fs::read_to_string(dir.join("brief.md")).unwrap();
        assert!(
            brief.starts_with(&format!("# Niles {skill} brief\n")),
            "{brief}"
        );
        let script = fs::read_to_string(launch::script(&dir)).unwrap();
        assert!(script.contains("'--append-system-prompt'"), "{script}");
        assert!(!script.contains("'--mcp-config'"), "{script}");
    }
}

#[test]
fn replacement_skills_discover_the_binary_contract_for_every_family() {
    let env = TestEnv::new("niles-worker-contract");
    let skill_dir = env.root.join(".niles/skills/custom");
    fs::create_dir_all(&skill_dir).unwrap();
    atomic_write(
        skill_dir.join("SKILL.md"),
        "---\nname: custom\ndescription: Use when answering questions.\n---\nAnswer questions.\n",
    )
    .unwrap();
    for (family, agent) in [
        ("claude", "claude"),
        ("codex", "codex"),
        ("pi", "pi:deepseek/deepseek-v4.1-flash:high"),
    ] {
        write_executable(&env.bin.join(family), "#!/bin/sh\nexit 0\n");
        write_manifest(&env.root, [("lead", "claude"), ("custom", agent)]);
        let output = env.spawn("custom", &[family, "Answer this"]);
        assert_command_success(family, &output);
        let dir = state_dir(&env.root).join(format!("worker/{family}"));
        let script = fs::read_to_string(launch::script(&dir)).unwrap();
        assert!(script.contains("Answer questions."));
        assert!(!script.contains("Niles orchestration contract"));
        let brief = fs::read_to_string(dir.join("brief.md")).unwrap();
        assert!(brief.contains("Read the reporting contract in `niles agent status --help`."));
        assert!(
            brief.contains("`niles skills` lists skills; `niles agent skill <name>` loads one.")
        );
    }
}

#[test]
fn stdin_task_preserves_multiline_text() {
    let env = TestEnv::with_manifest("niles-worker-stdin-task", "claude");
    let bad = output_with_stdin(env.spawn_command("worker", &["bad", "-"]), b"bad\0task");
    assert_failure_contains("invalid argument", &bad, "NUL");
    assert!(!state_dir(&env.root).join("worker/bad").exists());
    let spawn = output_with_stdin(
        env.spawn_command("reviewer", &["review-file", "-"]),
        b"  Inspect the parser edge cases.\nKeep this line verbatim.\n\n",
    );
    assert_command_success("spawn stdin task", &spawn);

    let brief =
        fs::read_to_string(state_dir(&env.root).join("worker/review-file/brief.md")).unwrap();
    assert!(brief.contains("niles agent status --help"), "{brief}");
    let (_, task) = brief.split_once("## Task\n\n").unwrap();
    assert_eq!(
        task.trim_end_matches('\n'),
        "  Inspect the parser edge cases.\nKeep this line verbatim."
    );
}
