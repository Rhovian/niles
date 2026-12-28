use super::aggregate::dashboard;
use super::collect::{Event, EventKind, Live, Project, Session, project};
use super::*;
use crate::agents::{ModelCatalogue, recorded_model, session_link};
use crate::projects::registry::Entry;
use crate::store;
use crate::telemetry::{SessionLink, Usage, fixtures, historical_buckets, transcript::Opening};
use crate::test_support::telemetry::{archive, lead, pi_link, write};
use crate::test_support::{self, temp_test_path};
use crate::theme::{StyleKey, StyleRender};
use crate::wake::WakeKind;
use chrono::{NaiveDate, TimeZone};
use std::cmp::Reverse;
use std::fs;

fn local(day: u32, hour: u32) -> DateTime<Local> {
    let time = NaiveDate::from_ymd_opt(2026, 10, day)
        .unwrap()
        .and_hms_opt(hour, 0, 0)
        .unwrap();
    Local.from_local_datetime(&time).unwrap()
}

fn utc(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

#[test]
fn today_starts_at_local_midnight_and_bins_cover_each_window_exactly() {
    let now = local(9, 15);
    for range in Range::ALL {
        let window = Window::new(range, now).unwrap();
        let end = window.bin_start(window.count).unwrap();
        let mut bucket = window.start;
        let mut bins = Vec::new();
        while bucket < end {
            bins.push(window.bin_of(bucket).unwrap());
            bucket = bucket.checked_add_signed(BUCKET).unwrap();
        }
        let per_bin = usize::try_from(window.bin.num_seconds() / BUCKET.num_seconds()).unwrap();
        assert_eq!(
            bins,
            (0..usize::try_from(window.count).unwrap())
                .flat_map(|bin| [bin].repeat(per_bin))
                .collect::<Vec<_>>()
        );
    }
}

fn totals(project: &Project) -> Vec<(&str, &str, u64)> {
    project
        .sessions
        .iter()
        .map(|session| {
            let tokens = session.buckets.iter().map(|(_, tokens)| tokens).sum();
            (session.id.as_str(), session.skill.as_str(), tokens)
        })
        .collect()
}

const ACP_USAGE: &str =
    "[\"2026-10-01T08:00:00Z\",{\"input\":7,\"output\":2,\"cacheRead\":3,\"cacheWrite\":1},null]\n";

#[test]
fn reused_worker_directory_cannot_supply_an_earlier_snapshot() {
    use crate::test_support::write_worker_meta;
    use crate::worker::{usage::collect_snapshots, worker_snapshot};
    use std::os::unix::fs::symlink;
    let workspace = temp_test_path("worker-reuse");
    let dir = store::workers_dir(&workspace).unwrap().join("impl");
    let spawn = |when, link| write_worker_meta(&workspace, "impl", "demo:impl", utc(when), link);
    let pi = dir.join("pi");
    spawn("2026-10-01T06:00:00Z", session_link("pi", &dir));
    fs::create_dir(&pi).unwrap();
    // A dangling entry reproduces selecting a transcript just before close moves it.
    symlink("gone", pi.join("session.jsonl")).unwrap();
    let snapshot = || worker_snapshot(&workspace).unwrap();
    let sessions = collect_snapshots(snapshot(), None, None).unwrap();
    let error = test_support::only(&sessions)
        .transcript_error
        .as_deref()
        .unwrap();
    assert!(
        error.contains("session.jsonl") && error.contains("os error"),
        "{error}"
    );
    let mut old = snapshot();
    let acp = Some(SessionLink::Acp { dir: dir.clone() });
    spawn("2026-10-01T07:00:00Z", acp.clone());
    old.extend(snapshot());
    assert_eq!(old.len(), 2);
    spawn("2026-10-01T08:00:00Z", acp);
    write(
        &dir.join("acp-state.json"),
        r#"{"assignment_submitted":true,"capabilities":{"cancel":true,"resume":true,"attention":true},"turn":{"state":"Running"}}"#,
    );
    write(&dir.join("usage.jsonl"), ACP_USAGE);
    assert!(collect_snapshots(old, None, None).unwrap().is_empty());
    test_support::remove_workspace(&workspace).unwrap();
}

#[test]
fn closed_sessions_are_read_once_and_the_latest_lead_never_cached() {
    let root = temp_test_path("telemetry-collect");
    let entry = Entry::fixture("demo", root.join("demo"));
    let transcripts = root.join("transcripts");
    let closed = archive(
        &entry.path,
        "impl",
        "2026-10-01T07:00:00Z",
        "2026-10-01T17:00:00Z",
        Some(serde_json::json!({"family":"acp","dir":transcripts.join("impl")})),
    );
    let stale = archive(
        &entry.path,
        "old",
        "2026-08-31T07:00:00Z",
        "2026-09-01T00:00:00Z",
        Some(pi_link(&transcripts.join("old"))),
    );
    let superseded = lead(
        &entry.path,
        "2026-10-01T06:00:00Z",
        Some("2026-10-01T13:00:00Z"),
        pi_link(&transcripts.join("lead1")),
    );
    write(
        &superseded.join("watch.log"),
        "2026-10-01T12:00:00Z nudged impl: niles: impl reported (done) — check workers\n\
         2026-10-01T12:01:00Z check-in disarmed: impl answered it\n",
    );
    let latest = lead(
        &entry.path,
        "2026-10-01T15:00:00Z",
        None,
        pi_link(&transcripts.join("lead2")),
    );
    fs::create_dir(latest.with_file_name("20261001T070000000000000Z")).unwrap();
    let since = utc("2026-10-01T12:00:00Z");
    let pi_total = fixtures::pi().total_tokens().unwrap();

    let expected = |live, worker, older| {
        [
            (latest.file_name().unwrap(), "coordinator", live),
            ("impl", "worker", worker),
            (superseded.file_name().unwrap(), "coordinator", older),
        ]
    };
    let journal = closed.join("usage.jsonl");
    let collect = |since| project(&entry, false, since, &ModelCatalogue::fixture()).unwrap();
    let duplicate = transcripts.join("lead1/other.jsonl");
    write(&journal, ACP_USAGE);
    assert_eq!(totals(&collect(since)), expected(pi_total, 0, 0));
    let brief = format!("# Niles start session\nsession_dir: {superseded}\n");
    let bound = test_support::telemetry::pi_transcript(&brief);
    write(&transcripts.join("lead1/session.jsonl"), &bound);
    write(&duplicate, &bound);
    write(
        &closed.join("acp-state.json"),
        r#"{"session":"s","assignment_submitted":true,"capabilities":{"cancel":true,"resume":true,"attention":true},"turn":{"state":"Running"}}"#,
    );
    write(
        &closed.join("transcript.jsonl"),
        "{\"role\":\"user\",\"binding\":{\"session\":\"s\"}}\n",
    );
    write(&journal, "malformed\n");
    assert_eq!(totals(&collect(since)), expected(pi_total, 0, 0));
    fs::remove_file(duplicate).unwrap();
    write(&journal, ACP_USAGE);
    let first = collect(since);
    assert_eq!(totals(&first), expected(pi_total, 13, pi_total));
    let [lead, worker, _] = expected(pi_total, 13, pi_total);
    assert_eq!(
        totals(&collect(utc("2026-10-01T14:00:00Z"))),
        [lead, worker]
    );
    assert!(first.sessions.iter().all(|session| session.live.is_none()));
    let mut events = first
        .events
        .iter()
        .map(|event| (event.at, event.id.as_str(), event.kind))
        .collect::<Vec<_>>();
    events.sort_by_key(|event| event.0);
    assert_eq!(
        events,
        [
            (utc("2026-10-01T07:00:00Z"), "impl", EventKind::Spawned),
            (
                utc("2026-10-01T12:00:00Z"),
                "impl",
                EventKind::Reported(WakeKind::Done)
            ),
            (utc("2026-10-01T17:00:00Z"), "impl", EventKind::Closed),
        ]
    );
    for (dir, cached) in [
        (&closed, true),
        (&superseded, true),
        (&latest, false),
        (&stale, false),
    ] {
        assert_eq!(dir.join("usage-v2.json").exists(), cached, "{dir}");
    }

    // Unreadable pins must back off just like inactive misses.
    let retry = stale.join("codex-retry.json");
    let future = DateTime::<Utc>::MAX_UTC;
    let expired = DateTime::<Utc>::MIN_UTC;
    for (at, opening) in [
        (future, Opening::Lead(stale.clone())),
        (expired, Opening::Worker(None, stale.clone())),
        (expired, Opening::Lead(stale.clone())),
    ] {
        write(&stale.join("codex-thread.json"), "{");
        store::write_json(&retry, &at).unwrap();
        historical_buckets(&stale, SessionLink::Codex, &entry.path, &opening, since).unwrap();
        let next = store::read_optional_json::<DateTime<Utc>>(&retry)
            .unwrap()
            .unwrap();
        assert_eq!(next == at, at == future);
    }
    fs::remove_file(journal).unwrap();
    fs::remove_dir_all(&transcripts).unwrap();
    let second = project(&entry, true, since, &ModelCatalogue::fixture()).unwrap();
    assert_eq!(totals(&second), expected(0, 13, pi_total));
    let live = second.sessions.first().unwrap().live.as_ref().unwrap();
    assert_eq!(
        (live.prompt_tokens, live.context_window),
        (None, Some(262_144))
    );
    let failed = project(
        &entry,
        true,
        since,
        &ModelCatalogue::fixture().with_error("pi"),
    )
    .unwrap();
    assert_eq!(totals(&failed), totals(&second));
    assert_eq!(failed.catalogue_errors.len(), 1);
    let projects = [failed];
    let board = dashboard(&projects, Window::new(Range::Month, local(2, 12)).unwrap()).unwrap();
    let rendered = render::dashboard(&board, &Theme::parse(None).unwrap(), 80).unwrap();
    assert!(rendered.contains("pi model catalogue: fixture failure"));
    assert!(rendered.contains("TOKENS") && rendered.contains("BY MODEL"));
    assert!(!latest.join("usage-v2.json").exists());
    // Each turn fits; only the total across the two buckets overflows.
    let input = u64::MAX.checked_sub(130).unwrap();
    let overflow = fixtures::PI.replace("\"input\":20", &format!("\"input\":{input}"));
    write(&transcripts.join("lead2/001.jsonl"), &overflow);
    let projects = [project(&entry, true, since, &ModelCatalogue::fixture()).unwrap()];
    let board = dashboard(&projects, Window::new(Range::Month, local(2, 12)).unwrap()).unwrap();
    assert_eq!(
        board.projects,
        [("demo", pi_total.checked_add(13).unwrap())]
    );
    assert!(render::dashboard(&board, &Theme::parse(None).unwrap(), 80).is_ok());
    let path = latest.join("session.json");
    let mut meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    *meta.get_mut("agent").unwrap() = "corrupt-family".into();
    write(&path, &serde_json::to_string(&meta).unwrap());
    let error = project(&entry, true, since, &ModelCatalogue::fixture())
        .map(|_| ())
        .unwrap_err();
    assert!(
        error.to_string().contains("unknown agent family"),
        "{error:#}"
    );
    test_support::remove_workspace(&entry.path).unwrap();
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn the_catalogue_window_is_for_the_launched_model() {
    let models = ModelCatalogue::fixture();
    let old = serde_json::from_str(r#"{"via":"http://localhost:3333"}"#).unwrap();
    assert_eq!(
        collect::catalogue_window("claude", Some("opus"), Some(&old), &models).unwrap(),
        None
    );
    for (agent, window) in [("claude:opus:high", Some(1_000_000)), ("claude", None)] {
        let (family, model) = recorded_model(agent).unwrap();
        assert_eq!(
            collect::catalogue_window(family, model, None, &models).unwrap(),
            window
        );
    }
}

fn session(id: &str, skill: &'static str, agent: &str, usage: Usage, live: bool) -> Session {
    Session {
        id: id.into(),
        skill: skill.parse().unwrap(),
        entry: skill == "lead",
        agent: agent.into(),
        live: live.then_some(Live {
            prompt_tokens: usage.prompt_tokens,
            context_window: usage.context_window,
        }),
        buckets: usage.buckets,
    }
}

fn projects() -> Vec<Project> {
    let mut claude = session(
        "lead-1",
        "lead",
        "claude:opus:high",
        fixtures::claude(),
        true,
    );
    claude.live.as_mut().unwrap().context_window = Some(1_000_000);
    let mut api = vec![
        claude,
        session(
            "impl",
            "worker",
            "codex:gpt-5.5:high",
            fixtures::codex(),
            true,
        ),
    ];
    for index in 0..4 {
        api.push(session(
            &format!("pi-{index}"),
            "worker",
            "pi:tencent/hy3:high",
            fixtures::pi(),
            true,
        ));
    }
    let events = (0..10)
        .map(|hour| Event {
            at: utc("2026-10-01T00:00:00Z")
                .checked_add_signed(TimeDelta::hours(hour))
                .unwrap(),
            id: format!("e{hour}"),
            kind: match hour % 3 {
                0 => EventKind::Spawned,
                1 => EventKind::Reported(WakeKind::Done),
                _ => EventKind::Closed,
            },
        })
        .chain([Event {
            at: utc("2026-01-01T00:00:00Z"),
            id: "before".into(),
            kind: EventKind::Spawned,
        }])
        .collect();
    vec![
        Project {
            catalogue_errors: Default::default(),
            name: "api".into(),
            sessions: api,
            events,
        },
        Project {
            catalogue_errors: Default::default(),
            name: "web".into(),
            sessions: vec![session(
                "rev",
                "reviewer",
                "pi:tencent/hy3:high",
                fixtures::pi(),
                false,
            )],
            events: Vec::new(),
        },
        Project {
            catalogue_errors: Default::default(),
            name: "idle".into(),
            sessions: Vec::new(),
            events: Vec::new(),
        },
    ]
}

#[test]
fn dashboard_totals_projects_models_chart_context_and_events() {
    let mut projects = projects();
    let window = Window::new(Range::Month, local(2, 12)).unwrap();
    let mut board = dashboard(&projects, window).unwrap();
    let [claude, codex, pi] = [fixtures::claude(), fixtures::codex(), fixtures::pi()]
        .map(|usage| usage.total_tokens().unwrap());
    let api = claude + codex + 4 * pi;
    let web = pi;
    assert_eq!(board.projects, [("api", api), ("web", web), ("idle", 0)]);
    assert_eq!(board.bins.iter().sum::<u64>(), api + web);
    assert_eq!((board.sessions, board.spawns, board.wakes), (7, 4, 3));
    let models = board
        .models
        .iter()
        .map(|row| {
            (
                row.agent,
                row.skills
                    .iter()
                    .map(|(skill, n)| (skill.as_str(), *n))
                    .collect::<Vec<_>>(),
                row.tokens,
            )
        })
        .collect::<Vec<_>>();
    let mut expected = vec![
        (
            "pi:tencent/hy3:high",
            vec![("reviewer", 1), ("worker", 4)],
            5 * pi,
        ),
        ("claude:opus:high", vec![("lead", 1)], claude),
        ("codex:gpt-5.5:high", vec![("worker", 1)], codex),
    ];
    expected.sort_by_key(|row| Reverse(row.2));
    assert_eq!(models, expected);
    let context = board
        .context
        .iter()
        .map(|row| (row.session.id.as_str(), row.percent))
        .collect::<Vec<_>>();
    assert_eq!(
        context,
        [
            ("impl", Some(95)),
            ("lead-1", Some(0)),
            ("pi-0", None),
            ("pi-1", None),
            ("pi-2", None),
            ("pi-3", None),
        ]
    );
    let events = board
        .events
        .iter()
        .map(|(_, event)| event.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(events, ["e9", "e8", "e7", "e6", "e5", "e4", "e3", "e2"]);
    let theme = Theme::parse(None).unwrap();
    let warn = theme.style(StyleKey::Waiting).paint("|");
    let warn = warn.split('|').next().unwrap();
    for width in [80, 120] {
        let text = render::dashboard(&board, &theme, width).unwrap();
        assert!(text.contains("1 reviewer · 4 worker"));
        assert!(
            text.lines()
                .any(|line| line.contains("95%") && line.contains(warn))
        );
    }
    board.projects = vec![("large", u64::MAX)];
    assert!(
        render::dashboard(&board, &theme, 80)
            .unwrap()
            .contains("100%")
    );
    board.projects.push(("overflow", 1));
    assert!(render::dashboard(&board, &theme, 80).is_err());
    for (prompt, capacity, expected) in [
        (u64::MAX, u64::MAX, Some(100)),
        (u64::MAX, 1, Some(u128::from(u64::MAX) * 100)),
        (1, 0, None),
    ] {
        let live = projects
            .first_mut()
            .unwrap()
            .sessions
            .iter_mut()
            .find(|session| session.id == "impl")
            .unwrap()
            .live
            .as_mut()
            .unwrap();
        live.prompt_tokens = Some(prompt);
        live.context_window = Some(capacity);
        let board = dashboard(&projects, window).unwrap();
        assert_eq!(
            board
                .context
                .iter()
                .find(|row| row.session.id == "impl")
                .unwrap()
                .percent,
            expected
        );
    }
}
