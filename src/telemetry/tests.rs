use super::event::Family;
use super::*;

#[test]
fn buckets_sum_to_the_total_for_every_family() {
    let max = u64::MAX.to_string();
    for (family, body, field, value) in [
        (Family::Claude, fixtures::CLAUDE_MAIN, "input_tokens", 5),
        (Family::Pi, fixtures::PI, "input", 20),
    ] {
        let overflow = body.replace(&format!("{field}\":{value}"), &format!("{field}\":{max}"));
        assert!(session(family, &overflow, &[]).is_err());
    }
    for usage in [fixtures::claude(), fixtures::codex(), fixtures::pi()] {
        assert_eq!(
            usage.buckets.iter().map(|(_, tokens)| tokens).sum::<u64>(),
            usage.total_tokens().unwrap()
        );
        assert!(
            usage
                .buckets
                .iter()
                .all(|(start, _)| start.timestamp() % 900 == 0)
        );
    }
    let claude = fixtures::claude();
    assert_eq!(
        claude
            .buckets
            .iter()
            .map(|(start, _)| start.to_rfc3339())
            .collect::<Vec<_>>(),
        ["2026-10-01T09:00:00+00:00", "2026-10-01T11:30:00+00:00"]
    );
    // The subagent's turn is spent, but the prompt is the main transcript's latest one.
    assert_eq!(claude.prompt_tokens, Some(5 + 600 + 9));
    assert_eq!(claude.context_window, None);

    let codex = fixtures::codex();
    assert_eq!(
        codex
            .buckets
            .iter()
            .map(|(_, tokens)| tokens)
            .collect::<Vec<_>>(),
        [110, 1090 - 110]
    );
    assert_eq!(codex.prompt_tokens, Some(900 + 50));
    assert_eq!(codex.context_window, Some(1000));
    assert_eq!(fixtures::pi().prompt_tokens, Some(20 + 40 + 50));
}

fn state(record: Result<SessionRecord>) -> TurnState {
    record.unwrap().turn.unwrap().state
}

#[test]
fn claude_deduplicates_usage() {
    let main = concat!(
        r#"{"type":"assistant","timestamp":"2026-10-01T00:00:00Z","message":{"id":"a","usage":{"input_tokens":2,"output_tokens":3,"cache_read_input_tokens":4,"cache_creation_input_tokens":5}}}"#,
        "\n"
    );
    let final_frame = main
        .replace("00:00:00", "00:15:00")
        .replace(r#""output_tokens":3"#, r#""output_tokens":7"#)
        .replace(r#""usage""#, r#""stop_reason":"end_turn","usage""#);
    let stream = format!("{main}{final_frame}{main}");
    let record = session(Family::Claude, &stream, &[]).unwrap();
    assert_eq!(
        record.turn.unwrap().state,
        TurnState::Idle(StopReason::EndTurn)
    );
    let usage = record.usage.unwrap();
    assert_eq!(usage.output_tokens, 7);
    assert_eq!(
        usage.buckets.iter().collect::<Vec<_>>(),
        [("2026-10-01T00:15:00Z".parse().unwrap(), 18)]
    );
    let sub = main.replace("\"id\":\"a\"", "\"id\":\"b\"");
    let usage = session(Family::Claude, &format!("{main}{main}"), &[sub])
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(usage.input_tokens, 4);
    assert_eq!(usage.output_tokens, 6);
    assert_eq!(usage.cache_read_tokens, 8);
    assert_eq!(usage.cache_write_tokens, Some(10));
    assert!(session(Family::Claude, "bad\n", &[]).is_err());
    let torn = session(Family::Claude, &format!("{main}partial"), &[]).unwrap();
    assert_eq!(torn.usage.unwrap().input_tokens, 2);
}

#[test]
fn codex_first_user_and_last_total() {
    let meta =
        r#"{"type":"session_meta","timestamp":"2026-10-01T00:00:00Z","payload":{"cwd":"/w"}}"#;
    let user = r##"{"type":"response_item","timestamp":"2026-10-01T00:00:00Z","payload":{"type":"message","role":"user","content":[{"text":"# Niles worker brief\nreport_file: /w/report.md"}]}}"##;
    let injected = user.replace("# Niles worker brief", "# AGENTS.md instructions");

    let workspace = Utf8Path::new("/w");
    let matches = |body: &str, opening: &Opening| {
        transcript::matches_opening(body.as_bytes(), &SessionLink::Codex, workspace, opening)
            .unwrap()
            .is_some()
    };
    let count = |n, write| {
        format!(
            r#"{{"type":"event_msg","timestamp":"2026-10-01T00:00:00Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{n},"output_tokens":2,"cached_input_tokens":3,"cache_write_input_tokens":{write},"reasoning_output_tokens":4}}}}}}}}"#
        )
    };
    let body = format!(
        "{meta}\n{injected}\n{user}\n{}\n{}\n",
        count(4, 0),
        count(9, 0)
    );

    let id = uuid::Uuid::new_v4();
    let launch = &Opening::Worker(Some(id), workspace.to_owned());
    let current = body.replace("report_file:", &format!("generation: {id}\\nreport_file:"));
    assert!(matches(&current, launch));
    assert!(!matches(
        &current.replace(r#""cwd""#, r#""forked_from_id":"parent","cwd""#),
        launch
    ));
    assert!(!matches(&body, launch));
    for first in [user.to_owned(), user.replace("# Niles worker brief", "hi")] {
        assert!(!matches(&format!("{meta}\n{first}\n{current}"), launch));
    }
    let lead = current
        .replace("worker brief", "start session")
        .replace(&format!("generation: {id}"), "session_dir: /w");
    assert!(matches(&lead, &Opening::Lead("/w".into())));
    assert!(!matches(&lead, &Opening::Lead("/".into())));
    let replay = count(9, 0).replace("00:00:00", "01:00:00");
    let replayed = format!("{body}{replay}\n");
    let usage = session(Family::Codex, &replayed, &[])
        .unwrap()
        .usage
        .unwrap();
    assert_eq!(usage.input_tokens, 6);
    assert_eq!(usage.buckets.iter().count(), 1);
    let initial = "2026-10-01T00:00:00Z".parse().unwrap();
    assert_eq!(usage.last_turn_at, Some(initial));
    for body in [
        count(2, 0),
        format!("{}\n{}", count(9, 0), count(4, 0)),
        count(u64::MAX, 0),
        count(u64::MAX, 1),
    ] {
        assert!(
            session(Family::Codex, &format!("{body}\n"), &[]).is_err(),
            "{body}"
        );
    }
}

#[test]
fn claude_main_lines_classify_both_states() {
    let assistant = r#"{"type":"assistant","timestamp":"2026-10-01T00:00:00Z","message":{"id":"a","model":"opus","stop_reason":"end_turn","usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#;
    let user = r#"{"type":"user","timestamp":"2026-10-01T00:01:00Z","message":{"role":"user","content":"next"}}"#;
    let tool_result = user.replace(r#""next""#, r#"[{"type":"tool_result"}]"#);
    let error = assistant.replace("end_turn", "stop_sequence");
    let observed = session(Family::Claude, &format!("{assistant}\n"), &[]).unwrap();
    assert_eq!(observed.usage.unwrap().buckets.iter().next().unwrap().1, 0);
    assert_eq!(
        observed.turn.unwrap().state,
        TurnState::Idle(StopReason::EndTurn)
    );
    let read = |body: &str| state(session(Family::Claude, body, &[]));
    for (body, expected) in [
        (format!("{assistant}\n{user}\n"), TurnState::Running),
        (format!("{error}\n"), TurnState::Idle(StopReason::EndTurn)),
        (format!("{assistant}\n{tool_result}\n"), TurnState::Running),
    ] {
        assert_eq!(read(&body), expected, "{body}");
    }
}

#[test]
fn pi_message_lines_classify_both_states() {
    let assistant = r#"{"type":"message","timestamp":"2026-10-01T00:00:00Z","message":{"role":"assistant","stopReason":"stop","usage":{"input":2,"output":3,"cacheRead":4,"cacheWrite":5}}}"#;
    let read = |body: &str| session(Family::Pi, body, &[]);
    let injected = r#"{"type":"message","timestamp":"2026-10-01T00:01:00Z","message":{"role":"user","content":"<system-reminder>hook</system-reminder>"}}"#;
    let next = assistant.replace("00:00:00", "00:01:00");
    let identified = assistant.replace(r#""type":"message""#, r#""type":"message","id":"first""#);
    let body = format!("{identified}\n{next}\n{identified}\n{injected}\n");
    let waiting = read(&body).unwrap();
    assert_eq!(
        waiting.turn.unwrap().state,
        TurnState::Idle(StopReason::EndTurn)
    );
    let waiting = waiting.usage.unwrap();
    assert_eq!(waiting.input_tokens, 4);
    assert_eq!(waiting.output_tokens, 6);
    assert_eq!(waiting.cache_read_tokens, 8);
    assert_eq!(waiting.cache_write_tokens, Some(10));
    let latest = "2026-10-01T00:01:00Z".parse().unwrap();
    assert_eq!(waiting.last_turn_at, Some(latest));
    assert!(waiting.reasoning_tokens.is_none());
    assert!(waiting.estimated_cost_usd.is_none());
    for role in ["user", "toolResult"] {
        let message = format!(
            r#"{{"type":"message","timestamp":"2026-10-01T00:02:00Z","message":{{"role":"{role}"}}}}"#
        );
        let working = read(&format!("{body}{message}\n")).unwrap();
        assert_eq!(working.turn.unwrap().state, TurnState::Running);
        assert_eq!(working.usage.unwrap().last_turn_at, waiting.last_turn_at);
        assert!(read(&format!("{message}\n")).unwrap().usage.is_none());
    }
    let failure = r#"{"type":"message","timestamp":"2026-10-01T00:02:00Z","message":{"role":"assistant","stopReason":"error","errorMessage":"Provider failed"}}"#;
    let failed = read(&format!("{body}{failure}\n")).unwrap();
    assert_eq!(failed.usage.unwrap().prompt_tokens, Some(11));
    assert!(
        matches!(failed.turn.unwrap().state, TurnState::Idle(StopReason::Error(failure)) if failure.message == "Provider failed")
    );
    let custom =
        r#"{"type":"message","timestamp":"2026-10-01T00:02:00Z","message":{"role":"custom"}}"#;
    for (record, expected) in [
        (
            format!("{body}{custom}\n"),
            TurnState::Idle(StopReason::EndTurn),
        ),
        (
            body.replace(r#""stop""#, r#""toolUse""#),
            TurnState::Running,
        ),
        (
            format!("{body}{{\"type\":\"model_change\"}}\npartial"),
            TurnState::Idle(StopReason::EndTurn),
        ),
    ] {
        assert_eq!(state(read(&record)), expected, "{record}");
    }
    assert!(read("bad\n").is_err());
}

#[test]
fn codex_events_classify_both_states() {
    let count = r#"{"type":"event_msg","timestamp":"2026-10-01T00:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":0,"output_tokens":0,"cached_input_tokens":0,"reasoning_output_tokens":0}}}}"#;
    let started = r#"{"type":"event_msg","timestamp":"2026-10-01T00:01:00Z","payload":{"type":"task_started"}}"#;
    let complete = r#"{"type":"event_msg","timestamp":"2026-10-01T00:02:00Z","payload":{"type":"task_complete"}}"#;
    let running = format!("{count}\n{started}\n");
    let measured = session(Family::Codex, &running, &[]).unwrap();
    assert_eq!(measured.usage.unwrap().buckets.iter().next().unwrap().1, 0);
    assert_eq!(measured.turn.unwrap().state, TurnState::Running);
    let finished = session(Family::Codex, &format!("{running}{complete}\n"), &[])
        .unwrap()
        .turn
        .unwrap();
    assert_eq!(
        finished.started_at.unwrap().to_rfc3339(),
        "2026-10-01T00:01:00+00:00"
    );
    assert_eq!(finished.state, TurnState::Idle(StopReason::EndTurn));
}

#[test]
fn compressed_transcript_errors_include_the_path() {
    use crate::{store::atomic_write, test_support};
    use zstd::stream;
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
        let error = read_transcript(&path).unwrap_err();
        assert!(error.to_string().contains(path.as_str()));
    }
}
