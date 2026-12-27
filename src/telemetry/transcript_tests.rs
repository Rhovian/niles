use super::super::{claude, codex, pi};
use super::*;
use crate::store::atomic_write;
use crate::test_support::{self, array, only};
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::slice;
use zstd::stream;

fn lines(values: &[Value]) -> String {
    values.iter().map(|value| format!("{value}\n")).collect()
}

fn text(family: Family, values: &[Value]) -> Vec<TextTurn> {
    values
        .iter()
        .flat_map(|value| file_turns(family, value.clone(), None).unwrap())
        .collect()
}

fn assistant(content: Value) -> Value {
    json!({"type":"assistant", "timestamp":"2026-10-20T00:00:01Z", "message":{
        "id":"a", "content":content,"stop_reason":"end_turn",
        "usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}
    }})
}

#[test]
fn all_families_emit_one_visible_block_per_item() {
    let blocks = json!([{"type":"thinking","thinking":"private"},
        {"type":"text","text":"Testing"},
        {"type":"tool_use","name":"Bash","input":{"command":"cargo test"}},
        {"type":"image","data":"secret"}, {"type":"tool_result","content":"huge"}]);
    let claude = text(Family::Claude, &[assistant(blocks)]);
    let pi = text(
        Family::Pi,
        &[json!({"type":"message","timestamp":"2026-10-20T00:00:01Z",
        "message":{"role":"assistant","content":[{"type":"text","text":"Testing"},
            {"type":"toolCall","name":"Bash","arguments":{"command":"cargo test"}}]}})],
    );
    let codex = text(
        Family::Codex,
        &[
            json!({"type":"response_item","timestamp":"2026-10-20T00:00:01Z","payload":{
            "type":"message","role":"assistant","content":[{"type":"output_text","text":"Testing"}]}}),
            json!({"type":"response_item","timestamp":"2026-10-20T00:00:01Z","payload":{
            "type":"function_call","name":"Bash","arguments":"{\"command\":\"cargo test\"}"}}),
        ],
    );
    let [_, tool] = array(&claude);
    assert_eq!(claude, pi);
    assert_eq!(claude, codex);
    assert_eq!(
        serde_json::to_value(tool).unwrap(),
        json!({"role":"assistant",
        "timestamp":"2026-10-20T00:00:01Z","content":{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}})
    );
}

#[test]
fn codex_omits_developer_system_reasoning_and_event_mirrors() {
    let mut values = Vec::new();
    for role in ["developer", "system", "user", "assistant"] {
        values.push(
            json!({"type":"response_item","payload":{"type":"message","role":role,
            "content":[{"type":"input_text","text":role}]}}),
        );
    }
    values.extend([
        json!({"type":"response_item","payload":{"type":"reasoning","text":"private"}}),
        json!({"type":"event_msg","payload":{"type":"user_message","message":"user"}}),
    ]);
    let turns = text(Family::Codex, &values);
    assert_eq!(turns.len(), 2);
    assert_eq!(
        turns.iter().map(|turn| turn.role).collect::<Vec<_>>(),
        [TextRole::User, TextRole::Assistant]
    );
}

#[test]
fn unknown_shapes_preserve_status_and_known_text() {
    for content in [
        Value::Null,
        json!({"unknown":true}),
        json!([{"text":"legacy"},
        {"type":"tool_use","name":"Bash"}, {"unknown":true}]),
    ] {
        let user = json!({"type":"user","message":{"content":content}});
        assert!(
            claude::claude_session(&lines(&[assistant(json!([])), user.clone()]), &[]).is_some()
        );
        let turns = file_turns(Family::Claude, user, None).unwrap();
        if content.is_array() {
            let [_, tool] = array(&turns);
            assert_eq!(
                tool.content,
                TextBlock::ToolUse {
                    name: "Bash".into(),
                    input: Value::Null
                }
            );
        } else {
            assert!(turns.is_empty());
        }
        let message = json!({"type":"message","timestamp":"2026-10-20T00:00:00Z",
            "message":{"role":"user","content":content}});
        assert!(pi::pi_session(&lines(slice::from_ref(&message))).is_some());
        assert!(file_turns(Family::Pi, message, None).is_ok());
    }
}

#[test]
fn interrupted_user_text_is_preserved_and_repeated_blocks_are_not_deduplicated() {
    let repeated =
        assistant(json!([{"type":"text","text":"Again"},{"type":"text","text":"Again"}]));
    let user = json!({"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}});
    let turns = text(Family::Claude, &[repeated.clone(), repeated, user]);
    let [first, _, _, fourth, interrupted] = array(&turns);
    assert_eq!(first, fourth);
    assert_eq!(interrupted.role, TextRole::Injected);
    assert_eq!(
        interrupted.content,
        TextBlock::Text {
            text: "[Request interrupted by user]".into()
        }
    );
    for text in [
        "niles: w1 reported (done) — check workers",
        "niles: no report from w1 — check workers",
        "<environment_context>cwd</environment_context>",
        "<command-name>/clear</command-name>",
        "<local-command-stdout>output</local-command-stdout>",
        "<local-command-caveat>generated</local-command-caveat>",
        "<system-reminder>hook output</system-reminder>",
    ] {
        for (family, line) in [
            (
                Family::Claude,
                json!({"type":"user","message":{"content":text}}),
            ),
            (
                Family::Codex,
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}}),
            ),
            (
                Family::Pi,
                json!({"type":"message","message":{"role":"user","content":text}}),
            ),
        ] {
            assert_eq!(
                only(&file_turns(family, line, None).unwrap()).role,
                TextRole::Injected
            );
        }
    }
    let hook = json!({"type":"user","isMeta":true,"message":{"content":"hook output"}});
    assert_eq!(
        only(&file_turns(Family::Claude, hook, None).unwrap()).role,
        TextRole::Injected
    );
}

#[test]
fn jsonl_cursor_waits_for_complete_utf8_records_and_does_not_replay() {
    let dir = test_support::temp_dir("transcript-tail");
    let path = dir.join("001.jsonl");
    let bytes = lines(&[assistant(json!([{"type":"text","text":"é"}]))]).into_bytes();
    let split = bytes.iter().position(|byte| *byte == 0xc3).unwrap() + 1;
    let (head, tail) = bytes.split_at(split);
    atomic_write(&path, head).unwrap();
    let mut file = BufReader::new(File::open(&path).unwrap());
    let unexpected = |_| anyhow::bail!("unexpected turn");
    read_jsonl(&mut file, unexpected).unwrap();
    let mut append = OpenOptions::new().append(true).open(&path).unwrap();
    append.write_all(tail).unwrap();
    let mut lines = Vec::new();
    read_jsonl(&mut file, |line| {
        lines.push(line);
        Ok(())
    })
    .unwrap();
    assert_eq!(lines.len(), 1);
    read_jsonl(&mut file, unexpected).unwrap();
    append.write_all(b"bad\n").unwrap();
    let before = file.stream_position().unwrap();
    assert!(read_jsonl(&mut file, |_| Ok(())).is_err());
    assert_eq!(file.stream_position().unwrap(), before);
}

#[test]
fn opening_readers_uses_latest_pi_and_only_main_claude_file() {
    let home = test_support::temp_dir("transcript-open");
    let session_dir = home.join("pi");
    fs::create_dir_all(&session_dir).unwrap();
    atomic_write(session_dir.join("001.jsonl"), "bad\n").unwrap();
    atomic_write(
        session_dir.join("002.jsonl"),
        lines(&[json!({"type":"message","timestamp":null,
        "message":{"role":"user","content":"Hi"}})]),
    )
    .unwrap();
    let needle = Opening::Path(&home);
    let mut pi =
        TranscriptReader::open(&SessionLink::Pi { session_dir }, &home, needle, Utc::now())
            .unwrap()
            .unwrap();
    assert_eq!(pi.read().unwrap().len(), 1);
    let task = "Build".repeat(2400);
    let brief = format!("brief\n## Task\n\n{task}");
    let project = home.join(".claude/projects/test");
    let sub = project.join("session/subagents");
    fs::create_dir_all(&sub).unwrap();
    atomic_write(sub.join("sub.jsonl"), "bad\n").unwrap();
    atomic_write(
        project.join("session.jsonl"),
        lines(&[
            json!({"type":"user","message":{"content":brief}}),
            assistant(json!(vec![json!({"type":"text","text":"old".repeat(6000)}); 6])),
            json!({"type":"user","message":{"content":"earlier"}}),
            json!({"type":"user","message":{"content":"<system-reminder>hidden</system-reminder>"}}),
            json!({"type":"user","message":{"content":"recent"}}),
            assistant(json!([{"type":"text","text":"Main"},
              {"type":"tool_use","id":"a","name":"Bash","input":{"command":"make"}},
              {"type":"tool_use","id":"b","name":"Bash","input":{"command":"lint"}},
              {"type":"tool_use","id":"c","name":"Bash","input":{"command":"check"}},
              {"type":"tool_use","id":"d","name":"Bash","input":{"command":"docs"}}])),
            json!({"type":"queue-operation","operation":"enqueue","content":"<task-notification><task-id>early</task-id><status>failed</status></task-notification>"}),
            json!({"type":"queue-operation","operation":"remove","reason":"absorbed_mid_turn"}),
            json!({"type":"queue-operation","operation":"enqueue","content":"<task-notification><task-id>fast</task-id><status>completed</status></task-notification>"}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","is_error":false}]},"toolUseResult":{"backgroundTaskId":"job"}}),
            json!({"type":"queue-operation","operation":"enqueue","content":"<task-notification><task-id>job</task-id><status>failed</status></task-notification>"}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":false,"content":"private"}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c","is_error":false}]},"toolUseResult":{"backgroundTaskId":"early"}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"d","is_error":false}]},"toolUseResult":{"backgroundTaskId":"fast"}}),
        ]),
    )
    .unwrap();
    let link = SessionLink::Claude {
        session_id: "session".into(),
    };
    let history = |capacity| {
        TranscriptReader::open_in(&home, &link, &home, needle, Utc::now())
            .unwrap()
            .unwrap()
            .handoff("old", "claude", &brief)
            .unwrap()
            .render(capacity)
            .unwrap()
    };
    assert!(history(1024).ends_with("L12 command completed \"lint\"\n\n"));
    assert!(history(16000).ends_with(&format!(
        "L1 request \"{task}\"\nL3 user \"earlier\"\nL5 user \"recent\"\nL6 assistant \"Main\"\nL7 command failed \"check\"\nL9 command completed \"docs\"\nL11 command failed \"make\"\nL12 command completed \"lint\"\n\n"
    )));
}

#[test]
fn codex_compressed_rollouts_share_telemetry_and_transcript_selection() {
    let home = test_support::temp_dir("codex-compressed");
    let created_at = Utc::now();
    let local = created_at.with_timezone(&chrono::Local);
    let dir = home.join(format!(".codex/sessions/{}", local.format("%Y/%m/%d")));
    fs::create_dir_all(&dir).unwrap();
    let stamp = local.format("%Y-%m-%dT%H-%M-%S");
    let rollout = |id: &str| dir.join(format!("rollout-{stamp}-{id}.jsonl"));
    let plain = rollout("x");
    let compressed = plain.with_extension("jsonl.zst");
    let brief = concat!(
        "# Niles worker brief /w/report.md\ngeneration: current\n\n## Handoff from Lead (pi)\n",
        "L6 request \"Test\"\nL8 command failed \"make\"\n\n## Task\n\nContinue\ngeneration: example"
    );
    let body = lines(&[
        json!({"type":"session_meta","payload":{"cwd":"/w"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user",
            "content":[{"text":brief}]}}),
        json!({"type":"response_item","payload":{"type":"function_call","name":"Bash","arguments":"{bad"}}),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"1","name":"exec_command","arguments":"{\"cmd\":\"check\"}"}}),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"2","name":"exec_command","arguments":{"cmd":"build"}}}),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"5","name":"exec_command","arguments":{"cmd":"docs"}}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"2","output":"Process exited with code 0\nOutput:\nprivate"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"1","output":"Process running with session ID 42\nOutput:\nProcess exited with code 0"}}),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"3","name":"write_stdin","arguments":{"session_id":42}}}),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"4","name":"write_stdin","arguments":{"session_id":42}}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"3","output":"Process running with session ID 42\nOutput:\n"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"5","output":"Process exited with code 0\nOutput:\n"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"4","output":"Process exited with code 2\nOutput:\nprivate"}}),
        json!({"type":"event_msg","timestamp":"2026-10-20T00:00:00Z","payload":{"type":"task_complete"}}),
        json!({"type":"event_msg","timestamp":"2026-10-20T00:00:00Z","payload":{"type":"token_count",
            "info":{"total_token_usage":{"input_tokens":1,"output_tokens":2,"cached_input_tokens":0,"reasoning_output_tokens":0}}}}),
    ]);
    let (head, tail) = body.as_bytes().split_at(20);
    let encode = |bytes: &[u8]| stream::encode_all(bytes, 0).unwrap();
    let mut frames = encode(head);
    frames.extend(encode(tail));
    let (workspace, needle) = (Utf8Path::new("/w"), Utf8Path::new("/w/report.md"));
    let read = |path| codex::read_codex_source(&home, workspace, Opening::Path(path), created_at);
    atomic_write(plain.with_extension("jsonl.tmp"), &body).unwrap();
    atomic_write(&plain, "bad\n").unwrap();
    assert!(read(needle).unwrap().is_none());
    fs::remove_file(&plain).unwrap();
    let prefix = body.split_inclusive('\n').take(12).collect::<String>();
    atomic_write(&compressed, encode(prefix.as_bytes())).unwrap();
    let stale = rollout("a");
    let previous = body.replace("generation: current", "generation: previous");
    let earlier = stale.with_extension("jsonl.zst");
    atomic_write(&earlier, encode(previous.as_bytes())).unwrap();
    let current = Opening::Brief(brief);
    let open = || {
        TranscriptReader::open_in(&home, &SessionLink::Codex, workspace, current, created_at)
            .unwrap()
            .unwrap()
    };
    let project = |reader: TranscriptReader| {
        let history = reader.handoff("old", "codex", brief).unwrap();
        history.render(16000).unwrap()
    };
    let select = |path: &Utf8Path| TranscriptReader::open_codex(path, workspace, current);
    let first = codex::find_rollout(&home, created_at, |path| {
        if path == earlier {
            atomic_write(&stale, &previous)?;
            fs::remove_file(path)?;
        }
        select(path)
    });
    let cold = project(first.unwrap().unwrap());
    assert!(cold.contains(&format!("{compressed:?}")));
    assert!(cold.ends_with("L12 command completed \"docs\"\n\n"));
    let both = open();
    let selected = open();
    let foreign = open();
    atomic_write(&plain, &body).unwrap();
    let materialized = project(both);
    fs::remove_file(&compressed).unwrap();
    assert!(
        cold.contains(&format!("{plain:?} with opening \"generation: current\"")),
        "{cold}"
    );
    let history = project(selected);
    assert_eq!(materialized, history);
    assert_eq!(project(select(&compressed).unwrap().unwrap()), history);
    fs::create_dir(&compressed).unwrap();
    assert!(select(&compressed).is_err());
    fs::remove_dir(&compressed).unwrap();
    symlink(&plain, &compressed).unwrap();
    assert!(codex::open_rollout(&compressed).is_err());
    fs::remove_file(&compressed).unwrap();
    assert!(
        history.ends_with(
            "L2 request \"Test\"\nL2 command failed \"make\"\nL2 user \"Continue\\ngeneration: example\"\nL7 command completed \"build\"\nL12 command completed \"docs\"\nL13 command failed \"check\"\n\n"
        ),
        "{history}"
    );
    assert!(
        history.contains(&format!("Full transcript by line: {plain:?}\n")),
        "{history}"
    );
    let replaced = open();
    atomic_write(&plain, previous).unwrap();
    for stale_reader in [foreign, replaced] {
        assert!(stale_reader.handoff("old", "codex", brief).is_err());
    }
    fs::remove_file(&plain).unwrap();
    let other = body.replace("report.md", "other.md");
    atomic_write(&stale, [other.as_bytes(), b"\xff\n"].concat()).unwrap();
    let mut unrelated = encode(body.replace("report.md", "broken.md").as_bytes());
    unrelated.extend(encode(b"{}\n"));
    unrelated.pop();
    atomic_write(rollout("b").with_extension("jsonl.zst"), unrelated).unwrap();
    atomic_write(&compressed, &frames).unwrap();
    for expected in [&compressed, &plain] {
        if expected == &plain {
            atomic_write(&plain, [body.as_bytes(), b"{\"text\":\"\xc3"].concat()).unwrap();
            atomic_write(&compressed, "corrupt stale duplicate").unwrap();
        }
        let (path, parsed) = read(needle).unwrap().unwrap();
        assert_eq!(&path, expected);
        assert_eq!(parsed.len(), body.lines().count());
        let usage = codex::codex_usage(&parsed).unwrap().unwrap();
        assert_eq!(usage.output_tokens, 2);
        assert!(matches!(
            codex::codex_activity(&parsed).unwrap().state,
            super::super::TurnState::Idle(super::super::StopReason::EndTurn)
        ));
        let mut reader = open();
        let turns = reader.read().unwrap();
        let [_, tool, _, _, _, _, _] = array(&turns);
        assert_eq!(
            tool.content,
            TextBlock::ToolUse {
                name: "Bash".into(),
                input: json!("{bad")
            }
        );
        assert!(!matches!(reader.file, TranscriptFile::Cold(Some(_))));
        assert!(reader.read().unwrap().is_empty());
    }
    for malformed in ["/w/other.md", "/w/broken.md"] {
        assert!(read(Utf8Path::new(malformed)).is_err());
    }
    atomic_write(
        &plain,
        body.replace(
            "\"input_tokens\":1",
            &format!("\"input_tokens\":{}", u64::MAX),
        ),
    )
    .unwrap();
    assert!(
        codex::read_codex(&home, workspace, Opening::Path(needle), created_at)
            .unwrap()
            .is_none()
    );
    atomic_write(&plain, other).unwrap();
    atomic_write(&compressed, frames).unwrap();
    assert!(read(needle).unwrap().is_none());
}

#[test]
fn compressed_transcript_errors_include_the_path() {
    let dir = test_support::temp_dir("compressed-transcript-errors");
    let path = dir.join("rollout.jsonl.zst");
    let mut valid = stream::encode_all(b"{}\n".as_slice(), 0).unwrap();
    valid.pop();
    for bytes in [
        b"not zstd".to_vec(),
        valid,
        stream::encode_all(b"\xff\n".as_slice(), 0).unwrap(),
    ] {
        atomic_write(&path, bytes).unwrap();
        let error = super::super::read_transcript(&path).unwrap_err();
        assert!(error.to_string().contains(path.as_str()));
    }
}
