use super::{environment, manifest, support};
use crate::common::{atomic_write, *};
use std::{fs, process::Command, sync::LazyLock};

static FIXTURE: LazyLock<serde_json::Value> =
    LazyLock::new(|| serde_saphyr::from_str(setup_manifest_body()).unwrap());
static TIERS: LazyLock<String> =
    LazyLock::new(|| serde_saphyr::to_string(&json_field(&FIXTURE, "/tiers")).unwrap());
pub(super) fn args() -> Vec<&'static str> {
    vec![
        "setup",
        "--entry-skill",
        "solo",
        "--entry-agent",
        json_field(&FIXTURE, "/entry_agent").as_str().unwrap(),
        "--tiers",
        &TIERS,
        "--start",
        "installed",
    ]
}

fn set_arg(args: &mut Vec<&'static str>, flag: &'static str, value: &'static str) {
    if let Some([_, target]) = args
        .split_first_mut()
        .unwrap()
        .1
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .find(|pair| pair.first() == Some(&flag))
    {
        *target = value;
    } else {
        args.extend([flag, value]);
    }
}

fn fetch_fixture(env: &TestEnv, name: &str) {
    let dir = env.home.join(".niles/skills").join(name);
    let body = fs::read_to_string(dir.join("SKILL.md")).unwrap();
    fs::remove_dir_all(dir).unwrap();
    support::import_fixture(env, name, &body);
}

#[test]
fn explicit_setup_fetches_missing_skills_preserves_choices_and_starts_detached() {
    let env = environment();
    fetch_fixture(&env, "lead");
    fs::rename(
        env.home.join(".niles/skills/hub-spoke"),
        env.home.join("import-skills/hub-spoke"),
    )
    .unwrap();
    let mut args = args();
    set_arg(&mut args, "--entry-skill", "lead");
    args.extend(["--starter-skills", "solo,cost-analysis"]);
    let output = env.run(&args);
    assert_success_contains("explicit setup", &output, "entry session: installed");
    let body = fs::read_to_string(manifest(&env)).unwrap();
    let value: serde_json::Value = serde_saphyr::from_str(&body).unwrap();
    assert_eq!(json_field(&value, "/entry"), "lead");
    assert_eq!(
        json_field(&value, "/entry_agent"),
        json_field(&FIXTURE, "/entry_agent")
    );
    assert_eq!(json_field(&value, "/tiers"), json_field(&FIXTURE, "/tiers"));
    assert!(env.home.join(".niles/skills/hub-spoke/SKILL.ref").exists());
    assert_eq!(
        fs::read_link(env.home.join(".niles/projects/installed")).unwrap(),
        env.root
    );
    assert!(env.tmux_log().contains("new-session -d -s installed"));
    assert!(env.tmux_log().contains("start --keep-skills"));
    fs::remove_file(env.home.join("git.log")).unwrap();
    fs::remove_dir_all(env.home.join(".niles/skills/hub-spoke")).unwrap();
    let output = env.run(&args);
    assert_failure_contains("overwrite", &output, "manifest already exists");
    assert!(!env.home.join("git.log").exists());
}

#[test]
fn explicit_setup_rejects_invalid_input_before_writes_or_fetching() {
    let env = environment();
    fetch_fixture(&env, "reviewer");
    for (flag, value, message) in [
        ("--entry-skill", "sloo", "unknown skill sloo"),
        ("--starter-skills", "reviewer,workre", "fetchable:"),
        ("--entry-agent", "claude:opus:medium", "not listed"),
        ("--tiers", "{}", "missing field `standard`"),
        ("--start", "../bad", "project name must use"),
    ] {
        let mut args = args();
        args.extend(["--starter-skills", "reviewer"]);
        set_arg(&mut args, flag, value);
        assert_failure_contains(flag, &env.run(&args), message);
        assert!(!manifest(&env).exists());
    }
    assert!(!env.home.join("git.log").exists());
    for (missing, selection, message, tiers) in [
        (None, Some("other"), "does not accept", TIERS.as_str()),
        (
            Some("tmux"),
            None,
            "CLI not found on PATH: tmux",
            TIERS.as_str(),
        ),
        (
            Some("codex"),
            None,
            "CLI not found on PATH: codex",
            "standard: {primary: claude:opus:high, secondaries: [codex:gpt-6.2-sol]}",
        ),
    ] {
        let env = environment();
        if let Some(binary) = missing {
            fs::remove_file(env.bin.join(binary)).unwrap();
        }
        let mut args = args();
        set_arg(&mut args, "--tiers", tiers);
        let output = env
            .niles(&env.root, &args)
            .env("PATH", &env.bin)
            .envs(selection.map(|value| ("NILES_SETUP", value)))
            .output()
            .unwrap();
        assert_failure_contains("environment", &output, message);
        assert!(!manifest(&env).exists());
    }
}

#[test]
fn explicit_setup_respects_registration_by_name_and_directory() {
    for (existing_name, same_directory, expected) in [
        ("installed", true, None),
        ("old", true, Some("directory is already registered as old")),
        (
            "installed",
            false,
            Some("name is already registered elsewhere"),
        ),
    ] {
        let env = environment();
        let other = env.root.join("other");
        fs::create_dir(&other).unwrap();
        register_project(
            &env,
            existing_name,
            if same_directory { &env.root } else { &other },
        );
        let output = env.run(&args());
        if let Some(message) = expected {
            assert_failure_contains("registration conflict", &output, message);
            assert!(!manifest(&env).exists());
        } else {
            assert_success_contains("existing registration", &output, "entry session: installed");
        }
    }
}

#[test]
fn explicit_setup_refuses_concurrent_changes_during_skill_fetch() {
    let publish = r#"cp "$HOME/winner.yaml" "$MANIFEST""#;
    let replace = r#"ln -sfn "$PROJECT" "$HOME/.niles/projects/installed""#;
    for (hook, message) in [
        (publish, "manifest already exists"),
        (replace, "registration changed"),
    ] {
        let env = environment();
        register_project(&env, "installed", &env.root);
        fetch_fixture(&env, "solo");
        let git = env.bin.join("git");
        let original = fs::read_to_string(&git).unwrap();
        let script = original.replacen("checkout)", &format!("checkout) {hook} || exit 1;"), 1);
        write_executable(&git, &script);
        fs::create_dir_all(manifest(&env).parent().unwrap()).unwrap();
        atomic_write(env.home.join("winner.yaml"), setup_manifest_body()).unwrap();
        let mut setup = env.niles(&env.root, &args());
        setup.env("PROJECT", &env.root);
        setup.env("MANIFEST", manifest(&env));
        assert_failure_contains("concurrent setup", &setup.output().unwrap(), message);
        assert!(!env.tmux_log.exists() || !env.tmux_log().contains("new-session"));
    }
}

#[test]
#[ignore = "requires Herdr 0.9.5 on PATH"]
fn herdr_preserves_indented_scrollback_after_the_worker_exits() {
    let env = TestEnv::new("herdr");
    atomic_write(env.home.join(".niles/config.yaml"), "backend: herdr\n").unwrap();
    let cli = env.bin.join("claude");
    let original = env.bin.join("catalogue");
    fs::create_dir(&original).unwrap();
    fs::rename(&cli, original.join("claude")).unwrap();
    write_executable(
        &cli,
        r#"#!/bin/sh
if [ "$1" = -p ]; then exec "${0%/*}/catalogue/claude" "$@"; fi
if [ -z "$NILES_AGENT_DIR" ]; then
    "$TEST_NILES" spawn --skill worker --agent claude:sonnet:high long task || exit 1
    exec cat
fi
awk 'BEGIN { for (i = 1; i <= 1500; i++) print " row", i }'
"#,
    );
    let run = |args: &[&str]| {
        env.niles(&env.root, args)
            .env_remove("TMUX")
            .env("TEST_NILES", env!("CARGO_BIN_EXE_niles"))
            .env("XDG_CONFIG_HOME", &env.home)
            .env("XDG_STATE_HOME", &env.home)
            .output()
            .unwrap()
    };
    let start = run(&args());
    let wake = run(&["wait", "--timeout", "15s"]);
    let peek = run(&["peek", "long", "--lines", "0"]);
    let stop = Command::new("herdr")
        .env("HERDR_SOCKET_PATH", env.home.join(".niles/herdr.sock"))
        .args(["server", "stop"])
        .output()
        .unwrap();
    assert_command_success("start", &start);
    assert_success_contains("wait", &wake, "long gone:");
    assert_command_success("peek", &peek);
    assert_command_success("stop", &stop);
    assert!(
        stdout_of(&peek)
            .lines()
            .eq((1..=1500).map(|i| format!(" row {i}")))
    );
    assert!(!env.tmux_log.exists());
}

#[test]
fn herdr_keeps_the_worker_addressable_across_a_lost_reply_and_view_changes() {
    let env = TestEnv::new("herdr");
    write_executable(&env.bin.join("herdr"), "#!/bin/sh\nexit 1\n");
    let output = Command::new("python3")
        .args(["-c", include_str!("herdr.py"), env!("CARGO_BIN_EXE_niles")])
        .args(args())
        .current_dir(&env.root)
        .env_clear()
        .env("PATH", path_with_bin(&env.bin))
        .env("HOME", &env.home)
        .output()
        .unwrap();
    assert_command_success("Herdr socket", &output);
}

#[test]
#[ignore = "requires real Herdr 0.9.5 on PATH and a short TMPDIR, such as /tmp"]
fn herdr_keeps_one_explorer_tab_with_live_background_workers() {
    let env = TestEnv::new("herdr-home");
    let output = Command::new("python3")
        .args([
            "-c",
            include_str!("herdr_home.py"),
            env!("CARGO_BIN_EXE_niles"),
        ])
        .args(args())
        .current_dir(&env.root)
        .env_clear()
        .env("PATH", path_with_bin(&env.bin))
        .env("HOME", &env.home)
        .output()
        .unwrap();
    assert_command_success("managed Herdr layout", &output);
    print!("{}", stdout_of(&output));
}
