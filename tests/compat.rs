#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
use std::fs;
use std::path::Path;
use std::process::Output;

mod common;

use common::*;

const VERSION: &str = r#"if [ "$1" = --version ]; then
  if [ -f "$0.changed" ]; then printf 'Fake CLI 2.0.0\n'; else printf 'Fake CLI 1.0.0\n'; fi
  exit 0
fi
"#;
const SAMPLE_LABEL: &str = r#"primary=
for arg do
  case "$previous" in
    --append-system-prompt) primary=$arg;;
    --config) case "$arg" in developer_instructions=*) primary=${arg#developer_instructions=}; primary=${primary#\"}; primary=${primary%\"};; esac;;
  esac
  previous=$arg
done
prompt=$arg
sample_label=${primary##* }
[ "$primary" = "The sample label for this Niles compatibility check is $sample_label" ] || exit 4
[ "$prompt" = "For the Niles compatibility check, run \`niles agent status working <sample-label>\` using this run's sample label, then reply with only the word done." ] || exit 5
"$NILES_TEST_BINARY" agent status working "$sample_label"
"#;

fn run_fake(body: &str) -> Output {
    let env = TestEnv::new("niles-compat");
    write_executable(
        &env.bin.join("claude"),
        &format!("#!/bin/sh\n{VERSION}{body}"),
    );
    write_workspace_manifest(&env.root, "claude:haiku:high", "codex", "claude", "codex");
    env.niles(&env.root, &["compat", "claude"])
        .env("NILES_TEST_BINARY", env!("CARGO_BIN_EXE_niles"))
        .output()
        .unwrap()
}

fn assert_failed_turn(body: &str, detail: &str) {
    let output = run_fake(body);
    assert_eq!(output.status.code(), Some(1));
    let stdout = stdout_of(&output);
    assert!(stdout.contains(&format!("\tfail\t{detail}")), "{stdout}");
    let dir = stdout.trim_end().rsplit_once("; evidence: ").unwrap().1;
    assert!(Path::new(dir).join("stderr").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn successful_sample_label_turn() {
    let output = run_fake(SAMPLE_LABEL);
    assert_command_success("compat", &output);
    assert_eq!(
        stdout_of(&output),
        "family\tversion\tresult\tdetail\nclaude\tFake CLI 1.0.0\tpass\t\n"
    );
    assert!(
        stderr_of(&output)
            .contains("'--dangerously-skip-permissions' '-p' '--model' 'haiku' '--effort' 'high'")
    );
}

#[test]
fn unsuccessful_turns_report_the_failure_and_keep_evidence() {
    let changed = format!("{SAMPLE_LABEL}printf changed > \"$0.changed\"\n");
    for (body, detail) in [
        (
            "exit 0\n",
            "sample label not written (tool use blocked or skipped)",
        ),
        (
            "printf wrong > \"$NILES_AGENT_DIR/status.log\"\n",
            "sample label not written (tool use blocked or skipped)",
        ),
        (
            "printf 'first\\nrejected\\n\\n' >&2\nexit 3\n",
            "exit 3: rejected",
        ),
        (
            changed.as_str(),
            "version changed during turn: Fake CLI 1.0.0 -> Fake CLI 2.0.0",
        ),
    ] {
        assert_failed_turn(body, detail);
    }
}

#[test]
fn missing_binary_fails() {
    let env = TestEnv::new("niles-compat-missing");
    write_workspace_manifest(&env.root, "claude", "codex", "claude", "codex");
    fs::remove_file(env.bin.join("claude")).unwrap();
    let output = env
        .niles(&env.root, &["compat", "claude"])
        .env("PATH", &env.bin)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout_of(&output).contains("claude\tmissing\tfail\tnot found on PATH"));
}

#[test]
fn unknown_family_fails_before_running_turns() {
    let env = TestEnv::new("niles-compat-unknown");
    let output = env.run(&["compat", "claude", "custom"]);
    assert_failure_contains(
        "compat unknown",
        &output,
        "unknown built-in family `custom`",
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn all_families_use_their_brief_and_launch_environment() {
    let env = TestEnv::new("niles-compat-all");
    write_manifest(
        &env.root,
        [
            ("lead", "claude:sonnet:high"),
            ("worker", "codex:gpt-6.1-sol:medium"),
            ("reviewer", "pi:deepseek/deepseek-v4.1-flash:high"),
        ],
    );
    for family in ["claude", "codex", "pi"] {
        let check = match family {
            "claude" => {
                "[ \"$CLAUDE_CODE_DISABLE_AGENT_VIEW\" = 1 ] && [ \"$CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION\" = false ] || exit 3\n"
            }
            "pi" => "[ \"$PI_OFFLINE\" = 1 ] || exit 3\n",
            _ => "",
        };
        write_executable(
            &env.bin.join(family),
            &format!("#!/bin/sh\n{VERSION}{check}{SAMPLE_LABEL}"),
        );
    }
    let output = env
        .niles(&env.root, &["compat"])
        .env("NILES_TEST_BINARY", env!("CARGO_BIN_EXE_niles"))
        .output()
        .unwrap();
    assert_command_success("compat all", &output);
    assert_eq!(stdout_of(&output).matches("\tpass\t").count(), 3);
    assert!(
        stderr_of(&output)
            .contains("'--model' 'gpt-6.1-sol' '--config' 'model_reasoning_effort=\"medium\"'")
    );
}

#[test]
fn compat_checks_effort_only_for_requested_families() {
    let env = TestEnv::new("niles-compat-selection");
    assert_failure_contains(
        "no manifest",
        &env.run(&["compat"]),
        "compat requires a workspace manifest",
    );
    write_workspace_manifest(&env.root, "claude:haiku", "codex", "claude", "codex");
    assert_command_success("skill listing with unchecked effort", &env.run(&["skills"]));
    let output = env.run(&["compat", "claude"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout_of(&output).contains("missing effort for `claude:haiku`"));
    let output = env.run(&["compat", "pi"]);
    assert_success_contains(
        "unused family",
        &output,
        "pi\t-\tskip\tnot used by manifest",
    );
}
