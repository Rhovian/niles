use super::support::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write, pipe};
use std::net::Shutdown;
use std::os::unix::{fs::PermissionsExt, net::UnixStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

mod lead;

pub(super) const PEER: &str = include_str!("acp.py");
struct Running(Child);
impl Running {
    fn spawn(command: &mut Command) -> Self {
        command.stdin(Stdio::piped()).stdout(Stdio::null());
        Self(command.spawn().unwrap())
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.0.wait().unwrap();
    }
}

pub(super) fn rejected_restart(env: &TestEnv, dir: &Path) {
    let restart = env.run(&["acp", dir.to_str().unwrap(), "resume"]);
    assert_failure_contains("stale route", &restart, "gateway route changed");
}

pub(super) fn gateway_turn(env: &TestEnv, dir: &Path) {
    let mut child = Running::spawn(
        env.niles(&env.root, &["acp", dir.to_str().unwrap(), "go"])
            .env("PEER_AUTH", "api_key")
            .env("NILES_TEST_KEY", "secret-value"),
    );
    observed(dir, |s| {
        s.get("assignment_submitted") == Some(&json!(true))
            && s.pointer("/turn/state/Idle") == Some(&json!("EndTurn"))
    });
    assert!(child.0.wait().unwrap().success());
}

pub(super) fn assert_job_tokens(env: &TestEnv, counts: [u64; 4]) {
    let tokens = env.run(&["usage"]);
    assert_command_success("headless usage", &tokens);
    let data: Value = serde_json::from_slice(&tokens.stdout).unwrap();
    let sessions = json_field(&data, "/sessions").as_array().unwrap();
    let job = sessions
        .iter()
        .find(|s| json_field(s, "/id") == "job")
        .unwrap();
    let fields = ["input", "output", "cache_read", "cache_write"];
    for (field, count) in fields.into_iter().zip(counts) {
        assert_eq!(json_field(job, &format!("/usage/{field}_tokens")), count);
    }
}

fn wait_until<T>(path: &Path, ready: impl Fn() -> Option<T>) -> T {
    let until = Instant::now().checked_add(Duration::from_secs(30)).unwrap();
    loop {
        if let Some(result) = ready() {
            return result;
        }
        assert!(Instant::now() < until, "timed out at {path:?}");
        thread::sleep(Duration::from_millis(10));
    }
}
fn observed(dir: &Path, predicate: impl Fn(&Value) -> bool) {
    let path = dir.join("acp-state.json");
    wait_until(&path, || {
        (path.exists() && predicate(&read_json(&path))).then_some(())
    });
}
fn wait_for_turn(dir: &Path, expected: Value) {
    observed(dir, |s| s.pointer("/turn/state") == Some(&expected));
}
fn fixture(label: &str, family: &str, route: Option<&str>) -> (TestEnv, PathBuf) {
    let spec = if family == "pi" {
        "pi:openai/gpt-6.1-sol:high"
    } else {
        family
    };
    let env = TestEnv::with_manifest(label, spec);
    write_executable(
        &env.bin.join(if family == "codex" {
            "codex-acp"
        } else if family == "pi" {
            "pi-acp"
        } else {
            "claude-agent-acp"
        }),
        PEER,
    );
    if family == "pi" {
        write_executable(
            &env.bin.join("pi"),
            r#"#!/usr/bin/env python3
import json,os,pathlib,sys
failure=os.environ.get('PEER_AUTH')
if failure=='command-failed':sys.stderr.write('native readiness failed');sys.exit(2)
if failure=='malformed':print('not JSON');sys.exit(0)
p=pathlib.Path(os.environ['HOME'])/'.pi/agent/auth.json'
a=json.loads(p.read_text()).get('openai',{}) if p.exists() else {}
print(json.dumps(dict(status='ready' if a else 'not_ready',authType=a.get('type'))))
"#,
        );
    } else {
        fs::remove_file(env.bin.join(family)).unwrap();
    }
    if let Some(config) = route {
        env.routes(config);
    }
    headless_by_default(&env);
    assert_command_success("headless spawn", &env.spawn("solo", &["job", "Task"]));
    let dir = state_dir(&env.root).join("worker/job");
    (env, dir)
}
fn refused_send_preserves_wakes(env: &TestEnv, dir: &Path) {
    let log = fs::read(dir.join("status.log")).unwrap();
    let cursor_path = dir.join("status.cursor");
    let cursor = cursor_path
        .try_exists()
        .unwrap()
        .then(|| fs::read(&cursor_path).unwrap());
    assert!(
        !env.run(&["send", "job", "--checkin", "off", "not sent"])
            .status
            .success()
    );
    assert_eq!(fs::read(dir.join("status.log")).unwrap(), log);
    assert_eq!(
        cursor_path
            .try_exists()
            .unwrap()
            .then(|| fs::read(&cursor_path).unwrap()),
        cursor
    );
}
#[test]
fn headless_permissions_queue_cancel_resume_and_errors_share_the_harness() {
    let via = gateway::models(r#"{"data":[{"id":"sonnet"}]}"#);
    let original = format!("claude:sonnet: {{via: {via}, key_env: NILES_TEST_KEY}}");
    let (env, dir) = fixture("headless-contract", "claude", Some(&original));
    let stale = env
        .niles(&env.root, &["acp", dir.to_str().unwrap(), "late"])
        .env("NILES_AGENT_GENERATION", uuid::Uuid::new_v4().to_string())
        .output()
        .unwrap();
    assert_failure_contains("stale runner", &stale, "ACP worker generation changed");
    assert!(!dir.join("acp.lock").exists());
    let path = dir.join("meta.json");
    let mut meta = read_json(&path);
    edit_json(&path, |value| {
        value.as_object_mut().unwrap().remove("execution").unwrap();
    });
    for command in ["resume", "quiet", "close"] {
        let denied = env.run(&[command, "job"]);
        assert_failure_contains(command, &denied, "lacks resolved execution");
    }
    let restart = env.run(&["acp", dir.to_str().unwrap(), "late"]);
    assert_failure_contains("unrecorded ACP", &restart, "requires a headless launch");
    meta.as_object_mut()
        .unwrap()
        .remove("session_link")
        .unwrap();
    let mut earlier = meta.clone();
    *earlier.pointer_mut("/execution/capabilities").unwrap() =
        json!({"cancel":false,"resume":"unavailable","attention":false});
    atomic_write(&path, earlier.to_string()).unwrap();
    assert_no_controls(&env, "job");
    atomic_write(path, meta.to_string()).unwrap();
    refused_send_preserves_wakes(&env, &dir);
    let socket_dir = PathBuf::from(format!(
        "/tmp/niles-acp-{}",
        hex::encode(Sha256::digest(dir.to_str().unwrap().as_bytes()))
    ));
    assert!(
        !socket_dir.exists(),
        "failed clients must not create socket directories"
    );
    fs::create_dir(&socket_dir).unwrap();
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let failed = env
        .niles(&env.root, &["acp", dir.to_str().unwrap(), "approval"])
        .env("NILES_TEST_KEY", "first")
        .output()
        .unwrap();
    assert_failure_contains("unsafe socket", &failed, "unsafe ACP socket directory");
    assert!(
        !fs::read_to_string(env.root.join("peer.log"))
            .unwrap()
            .contains("session/new")
    );
    fs::set_permissions(&socket_dir, fs::Permissions::from_mode(0o700)).unwrap();
    // An unsubmitted conversation may not be durable; retry the launch and its
    // assignment, rather than loading it as an already dispatched conversation.
    edit_json(dir.join("acp-state.json"), |state| {
        *state.get_mut("session").unwrap() = json!("conversation-533");
        *state.get_mut("assignment_submitted").unwrap() = json!(false);
    });

    atomic_write(dir.join("transcript.jsonl"), concat!(r#"{"role":"user","binding":{"session":"conversation-533"},"content":{"type":"text","text":"interrupted"}}"#, "\n")).unwrap();
    let mut child = Running::spawn(
        env.niles(&env.root, &["acp", dir.to_str().unwrap(), "approval"])
            .env("NILES_TEST_KEY", "first")
            .env("ANTHROPIC_API_KEY", "must-not-reach-adapter"),
    );
    wait_for_turn(&dir, json!("RequiresAction"));
    // The state is visible before the wake is appended. An answer from the runner
    // confirms it finished handling the request, and a bad option leaves it pending.
    assert_failure_contains(
        "bad option",
        &env.run(&["approve", "job", "100", "wrong"]),
        "unknown permission option",
    );
    let journal = dir.join("usage.jsonl");
    atomic_write(&journal, "malformed\n").unwrap();
    assert!(stdout_of(&env.run(&["workers"])).contains("needs_attention"));
    fs::remove_file(&journal).unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("status.log"))
            .unwrap()
            .matches("attention:")
            .count(),
        1
    );
    let _partial_client = UnixStream::connect(socket_dir.join("rpc")).unwrap();
    let mut stalled = UnixStream::connect(socket_dir.join("rpc")).unwrap();
    stalled.write_all(br#"{"method":"permissions"}"#).unwrap();
    stalled.shutdown(Shutdown::Write).unwrap();
    stalled
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stalled.read_exact(&mut [0]).unwrap();
    let approval_started = Instant::now();
    assert_command_success("approval", &env.run(&["approve", "job", "100", "yes"]));
    observed(&dir, |state| {
        state.pointer("/turn/state/Idle") == Some(&json!("EndTurn"))
            && fs::read_to_string(env.root.join("peer.log"))
                .unwrap()
                .lines()
                .any(|line| {
                    let message: Value = serde_json::from_str(line).unwrap();
                    message.get("id") == Some(&json!(102))
                        && message.pointer("/result/outcome/outcome") == Some(&json!("cancelled"))
                })
    });
    assert!(
        approval_started.elapsed() < Duration::from_secs(5),
        "a partial socket client stalled approval"
    );
    drop(stalled);
    fs::OpenOptions::new()
        .append(true)
        .open(journal)
        .unwrap()
        .write_all(b"[\"partial")
        .unwrap();
    let turns: Vec<_> = fs::read_to_string(dir.join("transcript.jsonl"))
        .unwrap()
        .lines()
        .map(|line| {
            let turn: Value = serde_json::from_str(line).unwrap();
            json!([json_field(&turn, "/role"), json_field(&turn, "/content")])
        })
        .collect();
    assert_eq!(
        turns,
        [
            json!(["user",{"type":"text","text":"approval"}]),
            json!(["assistant",{"type":"tool_use","name":"Shell","input":null}]),
            json!(["assistant",{"type":"tool_use","name":"make","input":null}]),
            json!(["assistant",{"type":"tool_use","name":"lint","input":null}]),
            json!(["assistant",{"type":"command_outcome","title":"make","failed":false}]),
            json!(["assistant",{"type":"command_outcome","title":"cargo test","failed":true}]),
            json!(["assistant",{"type":"command_outcome","title":"lint","failed":false}]),
            json!(["assistant",{"type":"text","text":"~~~\nhidden\n~~~\nAPPROVED"}]),
        ]
    );
    for answer in [true, false] {
        assert_command_success(
            "question",
            &env.run(&["send", "job", "--checkin", "off", "question"]),
        );
        wait_for_turn(&dir, json!("RequiresAction"));
        if answer {
            writeln!(
                child.0.stdin.as_mut().unwrap(),
                ":answer 103 {{\"action\":\"accept\",\"content\":{{\"color\":\"Blue\"}}}}"
            )
            .unwrap();
            wait_for_turn(&dir, json!({"Idle": "EndTurn"}));
            assert!(stdout_of(&env.run(&["peek", "job"])).contains("BLUE"));
        } else {
            assert_command_success("cancel question", &env.run(&["cancel", "job"]));
            wait_for_turn(&dir, json!({"Idle": "Cancelled"}));
        }
    }
    assert_job_tokens(&env, [9, 5, 3, 2]);
    assert_command_success(
        "pending turn",
        &env.run(&["send", "job", "--checkin", "off", "approval"]),
    );
    wait_for_turn(&dir, json!("RequiresAction"));
    assert_command_success("cancel permission", &env.run(&["cancel", "job"]));
    wait_for_turn(&dir, json!({"Idle": "Cancelled"}));
    assert_command_success(
        "send",
        &env.run(&["send", "job", "--checkin", "off", "hold"]),
    );
    wait_for_turn(&dir, json!("Running"));
    let queued = env.run(&["send", "job", "--checkin", "off", "queued"]);
    assert_command_success("queue", &queued);
    assert!(stderr_of(&queued).contains("queued:"));
    // Once queued, the check-in must survive failure to print the confirmation.
    let (_, writer) = pipe().unwrap();
    let mut send = env.niles(&env.root, &["send", "job", "queued"]);
    assert!(!send.stderr(writer).status().unwrap().success());
    assert!(dir.join("checkin").exists());
    assert_command_success("cancel", &env.run(&["cancel", "job"]));
    wait_for_turn(&dir, json!({"Idle": "Cancelled"}));
    assert_command_success("resume", &env.run(&["resume", "job"]));
    let peek = env.run(&["peek", "job", "--lines", "0"]);
    assert_command_success("peek", &peek);
    assert_eq!(
        stdout_of(&peek).matches("APPROVED").count(),
        1,
        "resume must not duplicate replayed history"
    );
    assert_command_success(
        "error turn",
        &env.run(&["send", "job", "--checkin", "off", "error"]),
    );
    observed(&dir, |s| {
        s.pointer("/turn/state/Idle/Error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains("peer failed"))
    });
    drop(child);
    env.routes("claude:sonnet: {via: http://127.0.0.1:0, key_env: NILES_TEST_KEY}");
    rejected_restart(&env, &dir);
    env.routes(&original);
    let _resumed = Running::spawn(
        env.niles(
            &env.root,
            &["acp", dir.to_str().unwrap(), "must-not-repeat-original"],
        )
        .env("NILES_TEST_KEY", "rotated")
        .env("EXPECT_GATEWAY", &via),
    );
    wait_for_turn(&dir, json!({"Idle": "EndTurn"}));
    let calls = fs::read_to_string(env.root.join("peer.log")).unwrap();
    assert_eq!(calls.matches("session/new").count(), 1);
    assert_eq!(calls.matches("session/load").count(), 2);
    assert!(
        !calls.contains("\"text\": \"queued\""),
        "cancel must discard queued input before submitting it"
    );
    assert!(
        !calls.contains("must-not-repeat-original"),
        "restart must load without resubmitting the initial assignment"
    );
    atomic_write(env.root.join("hold-load"), "").unwrap();
    let mut resume = env
        .niles(&env.root, &["resume", "job"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now().checked_add(Duration::from_secs(30)).unwrap();
    while resume.try_wait().unwrap().is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    atomic_write(env.root.join("release-load"), "").unwrap();
    assert_failure_contains(
        "unanswered load is bounded",
        &resume.wait_with_output().unwrap(),
        "reply not confirmed (10s deadline); operation may still be pending",
    );
    assert_command_success(
        "request-scoped form",
        &env.run(&["send", "job", "--checkin", "off", "request-scoped"]),
    );
    observed(&dir, |s| {
        s.pointer("/turn/state/Idle/Error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| {
                message.contains("request-scoped form elicitation is not supported")
            })
    });
}
#[test]
fn headless_rejects_an_authentication_identity_that_disagrees_with_billing() {
    for (family, identity) in [
        ("codex", "api_key"),
        ("claude", "account_then_api"),
        ("pi", "missing"),
        ("pi", "api_key"),
        ("pi", "command-failed"),
        ("pi", "malformed"),
        ("pi", "binary-missing"),
    ] {
        let (env, dir) = fixture("headless-billing", family, None);
        if family == "codex" {
            edit_json(dir.join("acp.json"), |config| {
                config.as_object_mut().unwrap().remove("billing").unwrap();
            });
        }
        if family == "pi" && identity == "api_key" {
            let auth = env.home.join(".pi/agent/auth.json");
            fs::create_dir_all(auth.parent().unwrap()).unwrap();
            atomic_write(auth, r#"{"openai":{"type":"api_key","key":"fixture"}}"#).unwrap();
        }
        if identity == "binary-missing" {
            fs::remove_file(env.bin.join("pi")).unwrap();
        }
        let mut child = env
            .niles(&env.root, &["acp", dir.to_str().unwrap(), "must not run"])
            .env("PEER_AUTH", identity)
            .env(
                "PATH",
                if identity == "binary-missing" {
                    format!("{}:/usr/bin:/bin", env.bin.display())
                } else {
                    path_with_bin(&env.bin)
                },
            )
            .env("CODEX_API_KEY", "must-not-reach-codex")
            .env("OPENAI_API_KEY", "must-not-reach-codex")
            .env("ANTHROPIC_API_KEY", "must-not-reach-claude")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _input = child.stdin.take();
        let output = child.wait_with_output().unwrap();
        let error = if family == "pi" {
            "pi requires its own openai ChatGPT login"
        } else {
            "not the declared subscription"
        };
        assert_failure_contains("auth mismatch", &output, error);
        if identity == "command-failed" {
            assert_failure_contains("native stderr", &output, "native readiness failed");
        }
        if identity == "account_then_api" {
            assert!(
                fs::read_to_string(dir.join("transcript.jsonl"))
                    .unwrap()
                    .contains("AUTH_PARTIAL")
            );
        }
        if family == "codex" {
            assert!(
                !fs::read_to_string(env.root.join("peer.log"))
                    .unwrap()
                    .contains("session/new")
            );
        }
    }
}
