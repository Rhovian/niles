use super::super::{Blocker, ResolvedSession, codex, event::Origin, fixtures, session};
use super::*;
use crate::test_support::{self, array, only};
use crate::{store::atomic_write, watch::Checkin};
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::slice;
use zstd::stream;

fn lines(values: &[Value]) -> String {
    values.iter().map(|value| format!("{value}\n")).collect()
}

fn events(family: Family, body: &str) -> Vec<(usize, super::super::event::Event)> {
    decode::records(family, body)
        .collect::<Result<_>>()
        .unwrap()
}

fn text(family: Family, values: &[Value]) -> Vec<TextTurn> {
    values
        .iter()
        .flat_map(|value| file_turns(family, value.clone()).unwrap())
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
    let items = [
        json!({"type":"response_item","timestamp":"2026-10-20T00:00:01Z","payload":{
            "type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"Testing"}]}}),
        json!({"type":"response_item","timestamp":"2026-10-20T00:00:01Z","payload":{
            "type":"function_call","call_id":"call","name":"Bash","arguments":"{\"command\":\"cargo test\"}"}}),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"call","output":"Process exited with code 0\nOutput:"}}),
    ];
    let records = events(Family::Codex, &lines(&items));
    let [(_, msg), (_, call), (line, result)] = array(&records);
    assert_eq!(msg.refs.message.as_deref(), Some("msg"));
    assert_eq!(only(&call.blocks).origin, Origin::Call(Some("call".into())));
    let outcome = &only(&result.blocks).origin;
    assert_eq!(*outcome, Origin::Result(Some("call".into())));
    assert_eq!(*line, 3);
    let codex = text(Family::Codex, &items);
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
fn unknown_shapes_preserve_status_and_known_text() {
    for content in [
        Value::Null,
        json!({"unknown":true}),
        json!([{"text":"legacy"},
        {"type":"tool_use","name":"Bash"}, {"unknown":true}]),
    ] {
        let user = json!({"type":"user","message":{"content":content}});
        let body = lines(&[assistant(json!([])), user.clone()]);
        session(Family::Claude, &body, &[]).unwrap();
        let turns = file_turns(Family::Claude, user).unwrap();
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
        session(Family::Pi, &lines(slice::from_ref(&message)), &[]).unwrap();
        assert!(file_turns(Family::Pi, message).is_ok());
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
    assert!(
        matches!(&interrupted.content, TextBlock::Text { text } if text == "[Request interrupted by user]")
    );
    let context = "<system-reminder>hook output</system-reminder>";
    let marker = |family, line| {
        let event = decode::record(family, line, None).unwrap();
        assert_eq!(only(&event.blocks).origin, Origin::TextMarker);
        assert_eq!(event.turns().next().unwrap().role, TextRole::Injected);
    };
    for text in [
        context,
        "<task-notification>done</task-notification>",
        "<command-name>/clear</command-name>",
        "<local-command-stdout>output</local-command-stdout>",
        "<local-command-caveat>generated</local-command-caveat>",
    ] {
        marker(
            Family::Claude,
            json!({"type":"user","message":{"content":text}}),
        );
    }
    marker(
        Family::Codex,
        json!({"type":"response_item","payload":{"type":"message","role":"user",
        "content":[{"type":"input_text","text":"<environment_context>cwd</environment_context>"}]}}),
    );
    marker(
        Family::Pi,
        json!({"type":"message","message":{"role":"user","content":"niles: w1 reported (done) — check workers"}}),
    );
    marker(
        Family::Acp,
        json!({"role":"user","content":{"type":"text","text":"niles: no report from w1 — check workers"}}),
    );
    let hook = json!({"type":"user","isMeta":true,"uuid":"row","parentUuid":"root","message":{"id":"m","content":context}});
    let event = decode::record(Family::Claude, hook, None).unwrap();
    assert_eq!(
        only(&event.blocks).origin,
        Origin::Recorded(TextRole::Injected)
    );
    assert_eq!(event.refs.record.as_deref(), Some("row"));
    assert_eq!(event.refs.parent.as_deref(), Some("root"));
    assert_eq!(event.refs.message.as_deref(), Some("m"));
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
fn opening_readers_require_unique_provider_identity() {
    let home = test_support::temp_dir("transcript-open");
    let session_dir = home.join("pi");
    fs::create_dir_all(&session_dir).unwrap();
    let id = uuid::Uuid::new_v4();
    let needle = &Opening::Worker(Some(id), home.to_owned());
    let path = session_dir.join("001.jsonl");
    let extra = session_dir.join("002.jsonl");
    let link = SessionLink::Pi { session_dir };
    let resolve = |opening: &Opening| TranscriptReader::open(&link, &home, opening, Utc::now());
    let open = || resolve(needle);
    let pi_turn = |content: &str| {
        lines(&[json!({"type":"message","message":{"role":"user","content":content}})])
    };
    let worker = pi_turn(&format!("# Niles worker brief\ngeneration: {id}"));
    let dir = home.as_str();
    let lead = pi_turn(&format!("# Niles start session\nsession_dir: {dir}\n"));
    atomic_write(&extra, fixtures::PI).unwrap();
    let open_lead = || resolve(&Opening::Lead(home.to_owned())).unwrap().unwrap();
    test_support::assert_err_contains(open_lead().historical_usage(&home), "ambiguous");
    atomic_write(&extra, &lead).unwrap();
    assert!(open().unwrap().is_none());
    atomic_write(&path, &worker).unwrap();
    let pi = open().unwrap().unwrap();
    File::create(&path)
        .unwrap()
        .write_all(lead.repeat(4).as_bytes())
        .unwrap();
    assert!(pi.capture(|_, _| Ok(())).is_err());

    let fork = json!({"type":"session","parentSession":"original"});
    atomic_write(&path, format!("{fork}\n{lead}")).unwrap();
    assert_eq!(open_lead().path, extra);
    atomic_write(&path, &worker).unwrap();
    atomic_write(&extra, worker).unwrap();
    assert!(open().is_err());
    let link = SessionLink::Acp {
        dir: home.join("live"),
    }
    .archived(&home);
    atomic_write(home.join("acp-state.json"), r#"{"session":"one","assignment_submitted":true,"capabilities":{"cancel":true,"resume":true,"attention":true},"turn":{"state":"Running"}}"#).unwrap();
    let open = || TranscriptReader::open(&link, &home, needle, Utc::now());
    for (session, generation, expected) in [
        ("two", id, false),
        ("one", uuid::Uuid::nil(), false),
        ("one", id, true),
    ] {
        atomic_write(home.join("transcript.jsonl"), lines(&[json!({"role":"user","binding":{ "session":session, "generation":generation },"content":{"type":"text","text":"go"}})])).unwrap();
        assert_eq!(open().unwrap().is_some(), expected);
    }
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
    let duplicate = home.join(".claude/projects/second");
    fs::create_dir(&duplicate).unwrap();
    atomic_write(duplicate.join("session.jsonl"), "{}\n").unwrap();
    let claude = || TranscriptReader::open_in(&home, &link, &home, needle, Utc::now());
    assert!(claude().is_err());
    fs::remove_dir_all(duplicate).unwrap();
    let main = project.join("session.jsonl");
    let body = fs::read_to_string(&main).unwrap();
    let (_, done) = events(Family::Claude, &body).into_iter().nth(10).unwrap();
    assert_eq!(done.refs.task.as_deref(), Some("job"));
    assert_eq!(done.background.unwrap().call, "a");
    atomic_write(&main, body.replacen('{', r#"{"sessionId":"foreign","#, 1)).unwrap();
    test_support::assert_err_contains(claude().map(drop), "source transcript changed");
    atomic_write(&main, body).unwrap();
    let reader = || claude().unwrap().unwrap();
    let history = |capacity| {
        let quoted = reader().handoff("old", "claude", &brief).unwrap();
        quoted.render(capacity).unwrap()
    };
    assert!(history(1024).ends_with("L12 command completed \"lint\"\n\n"));
    assert!(history(16000).ends_with(&format!(
        "L1 request \"{task}\"\nL3 user \"earlier\"\nL5 user \"recent\"\nL6 assistant \"Main\"\nL7 command failed \"check\"\nL9 command completed \"docs\"\nL11 command failed \"make\"\nL12 command completed \"lint\"\n\n"
    )));
}

#[test]
fn codex_compressed_rollouts_share_telemetry_and_transcript_selection() {
    let home = test_support::temp_dir("codex-compressed");
    let created_at = "2026-10-28T05:59:00Z".parse().unwrap();
    // Two distinct rollouts share the same folded wall clock, days after launch.
    let dir = home.join(".codex/sessions/2026/11/01");
    fs::create_dir_all(&dir).unwrap();
    let rollout = |id: &str| dir.join(format!("rollout-2026-11-01T01-30-00-{id}.jsonl"));
    let plain = rollout("x");
    let compressed = plain.with_extension("jsonl.zst");
    let brief = concat!(
        "# Niles worker brief /w/report.md\ngeneration: 00000000-0000-0000-0000-000000000000\n\n## Handoff from Lead (pi)\n",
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
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"4","turn_id":"turn","output":"Process exited with code 2\nOutput:\nprivate"}}),
        json!({"type":"event_msg","timestamp":"2026-10-20T00:00:00Z","payload":{"type":"task_complete"}}),
        json!({"type":"event_msg","timestamp":"2026-10-20T00:00:00Z","payload":{"type":"token_count",
            "info":{"total_token_usage":{"input_tokens":1,"output_tokens":2,"cached_input_tokens":0,"reasoning_output_tokens":0}}}}),
    ]);
    let (_, result) = events(Family::Codex, &body).into_iter().nth(12).unwrap();
    assert_eq!(result.refs.turn.as_deref(), Some("turn"));
    assert_eq!(result.refs.polled_call.as_deref(), Some("1"));
    let (head, tail) = body.as_bytes().split_at(20);
    let encode = |bytes: &[u8]| stream::encode_all(bytes, 0).unwrap();
    let mut frames = encode(head);
    frames.extend(encode(tail));
    let workspace = Utf8Path::new("/w");
    let worker = |id| Opening::Worker(id, home.to_owned());
    let current = &worker(Some(uuid::Uuid::nil()));
    let link = &SessionLink::Codex;
    let resolve =
        |opening: &Opening| TranscriptReader::open_in(&home, link, workspace, opening, created_at);
    let open = || resolve(current).unwrap().unwrap();
    atomic_write(plain.with_extension("jsonl.tmp"), &body).unwrap();
    atomic_write(&plain, "bad\n").unwrap();
    assert!(resolve(current).unwrap().is_none());
    fs::remove_file(&plain).unwrap();
    atomic_write(rollout("corrupt").with_extension("jsonl.zst"), "bad").unwrap();
    test_support::assert_err_contains(resolve(current).map(drop), "corrupt.jsonl.zst");
    let prefix = body.split_inclusive('\n').take(12).collect::<String>();
    atomic_write(&compressed, encode(prefix.as_bytes())).unwrap();
    let west = "2026-11-02T00:05:00Z".parse().unwrap();
    assert!(
        codex::rollouts(&home, west, &mut Local)
            .unwrap()
            .contains(&compressed)
    );
    let stale = rollout("a");
    let generation = format!("generation: {}", uuid::Uuid::nil());
    let previous = body.replace(&generation, "generation: previous");
    let earlier = stale.with_extension("jsonl.zst");
    atomic_write(&earlier, encode(previous.as_bytes())).unwrap();
    let project = |reader: TranscriptReader| {
        let history = reader.handoff("old", "codex", brief).unwrap();
        history.render(16000).unwrap()
    };
    let select = |path: &Utf8Path| {
        TranscriptReader::candidate(path, &SessionLink::Codex, workspace, current)
    };
    let cold = project(open());
    atomic_write(&stale, &previous).unwrap();
    fs::remove_file(&earlier).unwrap();
    assert!(select(&earlier).unwrap().is_none());
    assert!(cold.contains(&format!("{compressed:?}")));
    assert!(cold.ends_with("L12 command completed \"docs\"\n\n"));
    atomic_write(&stale, &body).unwrap();
    assert!(resolve(current).is_err(), "two matching launches");
    fs::remove_file(&stale).unwrap();
    assert!(resolve(&worker(None)).unwrap().is_none());
    let both = open();
    let selected = open();
    let foreign = open();
    atomic_write(&plain, &body).unwrap();
    let materialized = project(both);
    fs::remove_file(&compressed).unwrap();
    assert!(
        cold.contains(&format!("{plain:?} with opening {generation:?}")),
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
    let live = open();
    let handoff = open();
    let mut follower = open();
    util::append_line(&plain,r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"new"}]}}"#).unwrap();
    assert!(live.session(workspace).unwrap().is_some());
    assert!(project(handoff).contains("assistant \"new\""));
    let replaced = open();
    let copy = open().capture(|path, _| atomic_write(path, previous));
    assert!(copy.is_err());
    let turns = follower.read().unwrap();
    assert!(matches!(&turns.last().unwrap().content,TextBlock::Text{text} if text=="new"));
    for stale_reader in [foreign, replaced] {
        assert!(stale_reader.handoff("old", "codex", brief).is_err());
    }
    fs::remove_file(&plain).unwrap();
    let foreign_body =
        |id: uuid::Uuid| body.replace(&uuid::Uuid::nil().to_string(), &id.to_string());
    let other = foreign_body(uuid::Uuid::max());
    atomic_write(&stale, [other.as_bytes(), b"\xff\n"].concat()).unwrap();
    let mut unrelated = encode(foreign_body(uuid::Uuid::from_u128(1)).as_bytes());
    unrelated.extend(encode(b"{}\n"));
    unrelated.pop();
    atomic_write(rollout("b").with_extension("jsonl.zst"), unrelated).unwrap();
    atomic_write(&compressed, &frames).unwrap();
    for expected in [&compressed, &plain] {
        if expected == &plain {
            atomic_write(&plain, [body.as_bytes(), b"{\"text\":\"\xc3"].concat()).unwrap();
            atomic_write(&compressed, "corrupt stale duplicate").unwrap();
        }
        let mut reader = open();
        assert_eq!(&reader.path, expected);
        let record = open().session(workspace).unwrap().unwrap();
        assert_eq!(record.usage.unwrap().output_tokens, 2);
        assert!(matches!(
            record.turn.unwrap().state,
            super::super::TurnState::Idle(super::super::StopReason::EndTurn)
        ));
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
    for id in [uuid::Uuid::max(), uuid::Uuid::from_u128(1)] {
        let reader = resolve(&worker(Some(id))).unwrap().unwrap();
        assert!(reader.session(workspace).is_err());
    }
    let overflow = format!("\"input_tokens\":{}", u64::MAX);
    atomic_write(&plain, body.replace("\"input_tokens\":1", &overflow)).unwrap();
    assert!(open().session(workspace).unwrap().is_none());
    fs::remove_file(rollout("corrupt").with_extension("jsonl.zst")).unwrap();
    atomic_write(&plain, other).unwrap();
    atomic_write(&compressed, frames).unwrap();
    assert!(resolve(current).unwrap().is_none());
    let thread = |id| {
        let id = uuid::Uuid::from_u128(id);
        body.replace(r#""cwd""#, &format!(r#""id":"{id}","cwd""#))
    };
    atomic_write(&plain, thread(11)).unwrap();
    let launch = |generation| {
        let meta = json!({
            "id":"impl","skill":"worker","agent":"codex","created_at":created_at,
            "project":workspace,"window":"demo:impl","brief":home.join("brief.md"),
            "launch":home.join("launch.sh"),"generation":generation,"phase":"active",
        });
        store::write_json(&home.join("meta.json"), &meta).unwrap();
    };
    launch(uuid::Uuid::max());
    assert!(resolve(current).is_err());
    assert!(!codex::Pin::location(current, &home).unwrap().exists());
    launch(uuid::Uuid::nil());
    let busy = Checkin::lock(&home).unwrap();
    assert_eq!(open().path, plain);
    assert!(!codex::Pin::location(current, &home).unwrap().exists());
    drop(busy);
    assert_eq!(open().path, plain);
    atomic_write(&stale, thread(12)).unwrap();
    assert_eq!(open().path, plain);
    atomic_write(&plain, thread(13)).unwrap();
    let failure = ResolvedSession::transcript_failure(resolve(current).map(drop).unwrap_err());
    assert_eq!(
        failure.blocker.unwrap(),
        Some(Blocker::Transcript(TranscriptIssue::Changed))
    );
    fs::remove_file(&plain).unwrap();
    fs::remove_file(&compressed).unwrap();
    test_support::assert_err_contains(
        resolve(current).map(drop),
        "pinned Codex transcript missing",
    );
}
