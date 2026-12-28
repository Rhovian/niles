#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod common;
#[path = "export/native.rs"]
mod native;
#[path = "export/transfer.rs"]
mod transfer;
use transfer::{manifest_digest, verify_copy};

use common::{
    TestEnv, assert_command_success, assert_failure_contains, assert_fields, atomic_write,
    edit_json, json_field as field, launch, read_json, register_project, set_json_field, state_dir,
    stdout_of, write_worker,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
};

fn row<'a>(records: &'a Value, source: &str) -> &'a Value {
    records
        .as_array()
        .unwrap()
        .iter()
        .find(|r| field(r, "/source") == source)
        .unwrap()
}

fn assert_private_inputs_excluded(root: &Path) {
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            assert_private_inputs_excluded(&path);
        } else {
            let body = fs::read_to_string(&path).unwrap();
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(!body.contains("foreign-only-private"), "{path:?}");
            assert_ne!(name, "acp-state.json");
        }
    }
}

#[test]
fn private_snapshot_survives_relocation_and_separates_retained_launches() {
    let env = TestEnv::new("export");
    let workspace = env.root.join("removed");
    register_project(&env, "demo", &workspace);
    register_project(&env, "empty", &env.root);
    let state = state_dir(&workspace);
    let stamp = "20000101T000000000000000Z";
    let old_name = "a-20000101T000000000000000Z";
    let archived = state.join("worker/archive").join(old_name);
    fs::create_dir_all(archived.parent().unwrap()).unwrap();
    fs::rename(write_worker(&workspace, "a", "w", None, b""), &archived).unwrap();
    let archive = archived.parent().unwrap();
    fs::create_dir(archive.join(".unpublished-0")).unwrap();
    let wave = write_worker(&workspace, "a", "w", None, b"");
    let wave_id = uuid::Uuid::new_v4();
    edit_json(wave.join("meta.json"), |m| {
        set_json_field(m, "generation", json!(wave_id));
        set_json_field(m, "session_link", json!({"family":"acp","dir":wave}));
        set_json_field(m, "phase", json!("active"));
    });
    atomic_write(wave.join("report.md"), "shared").unwrap();
    fs::create_dir(wave.join(wave_id.to_string())).unwrap();
    atomic_write(wave.join(wave_id.to_string()).join("report.md"), "stray").unwrap();
    fs::rename(&wave, archive.join("a-20000102T000000000000000Z")).unwrap();
    let prior = write_worker(&workspace, "a", "w", None, b"");
    let prior_id = launch::publish(&prior);
    let script = launch::script(&prior);
    edit_json(prior.join("meta.json"), |m| {
        set_json_field(m, "session_link", json!({"family":"acp","dir":prior}))
    });
    let journal = |dir: &Path, binding: Option<Value>, text: String, tail: &str| {
        atomic_write(dir.join("acp-state.json"), r#"{"session":"s","assignment_submitted":true,"capabilities":{"cancel":true,"resume":true,"attention":true},"turn":{"state":"Running"}}"#).unwrap();
        let mut opening = json!({"role":"user","timestamp":"2026-10-01T08:00:00Z","content":{"type":"text","text":text}});
        if let Some(binding) = binding {
            set_json_field(&mut opening, "binding", binding);
        }
        atomic_write(dir.join("transcript.jsonl"), format!("{opening}\n")).unwrap();
        let usage =
            r#"["2026-10-01T08:00:00Z",{"input":7,"output":2,"cacheRead":3,"cacheWrite":1},null]"#;
        atomic_write(dir.join("usage.jsonl"), format!("{usage}\n{tail}")).unwrap();
    };
    let foreign = archive.join("a-20000102T000000000000000Z");
    let commands = "`niles skills` lists skills; `niles agent skill <name>` loads one.";
    let prompt = |id: &str, report: &Path| {
        format!(
            "# Niles worker brief\nYou are niles worker `a`. Read the reporting contract in `niles agent status --help`.\n{commands}\n\nid: a\ngeneration: {id}\ntask_label: -\nproject: {}\nreport_file: {}\n\n## Task\n\nprivate",
            workspace.display(),
            report.display()
        )
    };
    let old_prompt = |id: uuid::Uuid| prompt(&id.to_string(), &wave.join("report.md"));
    let binding = || Some(json!({"session":"s","generation":prior_id}));
    let current_prompt = || prompt(&prior_id, &script.with_file_name("report.md"));
    journal(
        &foreign,
        binding(),
        old_prompt(wave_id) + " foreign-only-private",
        "",
    );
    journal(&prior, binding(), current_prompt(), "");
    atomic_write(prior.join("usage.json"), "{}").unwrap();
    let lead = |dir: &Path| {
        let dir = dir.display();
        format!("# Niles start session\nsession_dir: {dir}\n\n{commands}")
    };
    atomic_write(script.with_file_name("report.md"), "archived UUID").unwrap();
    atomic_write(prior.join("report.md"), "stray").unwrap();
    let relocated = archive.join("a-20000103T000000000000000Z");
    fs::rename(&prior, &relocated).unwrap();
    let unknown = write_worker(&workspace, "a", "w", None, b"");
    edit_json(unknown.join("meta.json"), |meta| {
        *meta.get_mut("launch").unwrap() = "/foreign/launch.sh".into()
    });
    symlink("/absent", unknown.join("report.md")).unwrap();
    fs::rename(&unknown, archive.join("a-20000104T000000000000000Z")).unwrap();
    let current = write_worker(&workspace, "a", "w", None, b"working: unfinished");
    atomic_write(archived.join("usage.json"), b"legacy\n").unwrap();
    atomic_write(archived.join("pi-usage.json"), b"{}").unwrap();
    atomic_write(archived.join("report.md"), "old report").unwrap();
    let generation = launch::publish(&current);
    let report = current.join(&generation).join("report.md");
    atomic_write(&report, "current").unwrap();
    atomic_write(current.join("report.md"), "stray").unwrap();
    edit_json(current.join("meta.json"), |meta| {
        let post = ["check", "lint"].map(|name| json!({"name":name,"run":["true"]}));
        set_json_field(meta, "gates", json!({"post":post}));
    });
    atomic_write(current.join("gates.json"), r#"[{"log_len":0,"failed":[]}]"#).unwrap();
    for log in ["gate-1-check.log", "gate-2-lint.log", "gate-1-other.log"] {
        atomic_write(current.join(log), "present").unwrap();
    }
    atomic_write(archived.join("gate-1-check.log"), "passed").unwrap();
    for name in [
        "credentials.json",
        "auth.json",
        "env",
        ".env",
        "env.json",
        "exec.json",
    ] {
        symlink("/absent", current.join(name)).unwrap();
    }
    let saved = r#"{"2026-10-01T08:00:00Z":13}"#;
    for (id, tail) in [
        (stamp, None),
        ("20000102T000000000000000Z", None),
        ("20000103T000000000000000Z", Some("")),
        ("20000104T000000000000000Z", Some("[")),
    ] {
        let dir = state.join("sessions").join(id);
        fs::create_dir_all(&dir).unwrap();
        let mut meta = json!({"id":id,"workspace":workspace,"agent":"agent","entry_skill":"lead",
            "created_at":"2000-01-01T00:00:00Z","brief":dir.join("lead.md")});
        if let Some(tail) = tail {
            set_json_field(&mut meta, "ended_at", "2026-10-02T00:00:00Z".into());
            set_json_field(&mut meta, "session_link", json!({"family":"acp","dir":dir}));
            atomic_write(dir.join("usage.json"), saved).unwrap();
            journal(&dir, None, lead(&dir), tail);
        } else {
            atomic_write(
                dir.join("decisions.log"),
                "2000-01-01T00:00:00Z - decision\n",
            )
            .unwrap();
        }
        atomic_write(dir.join("session.json"), meta.to_string()).unwrap();
    }
    let unbound = state.join("sessions").join(stamp).join("usage-v2.json");
    atomic_write(unbound, saved).unwrap();
    let home = env.root.join("linked");
    symlink(&env.home, &home).unwrap();
    let export = |name: &str, scope: &[&str]| {
        env.niles(
            &env.root,
            &["export", "--machine", "local", "--output", name],
        )
        .env("HOME", &home)
        .args(scope)
        .env("NILES_BACKEND", "invalid")
        .output()
        .unwrap()
    };
    let selected = ["--project", "demo"];
    let git = env.root.join("repo");
    fs::create_dir_all(git.join("sub")).unwrap();
    atomic_write(git.join(".git"), "gitdir: elsewhere").unwrap();
    assert_failure_contains(
        "linked checkout",
        &export("repo/sub/bundle", &selected),
        "inside Git",
    );
    assert!(!git.join("sub/bundle").exists());
    fs::remove_file(git.join(".git")).unwrap();
    for marker in ["objects", "refs", "HEAD"] {
        fs::create_dir(git.join(marker)).unwrap();
    }
    assert_failure_contains("bare", &export("repo/sub/bundle", &selected), "inside Git");
    assert_command_success("export", &export("bundle", &selected));
    assert_failure_contains("overwrite", &export("bundle", &selected), "cannot create");
    assert_failure_contains(
        "source output",
        &export("home/.niles/out", &selected),
        "output must be outside",
    );
    let copy = env.root.join("offline");
    fs::rename(env.root.join("bundle"), &copy).unwrap();
    let baseline = ["--baseline", "--all"];
    let launch_dir = current.join(&generation);
    let moved = current.join("other");
    fs::rename(&launch_dir, &moved).unwrap();
    symlink(&moved, &launch_dir).unwrap();
    assert_failure_contains(
        "linked UUID",
        &export("linked-uuid", &selected),
        "symlink or non-directory",
    );
    fs::remove_file(&launch_dir).unwrap();
    fs::rename(moved, launch_dir).unwrap();
    fs::remove_file(&report).unwrap();
    for (name, link, cause) in [
        ("symlink", &report, "symlink or non-directory"),
        ("hardlink", &report, "unsafe evidence file"),
        (
            "cache",
            &current.join("usage.json"),
            "symlink or non-directory",
        ),
    ] {
        let secret = launch::script(&current);
        if name == "hardlink" {
            fs::hard_link(secret, link).unwrap();
        } else {
            symlink(secret, link).unwrap();
        }
        assert_failure_contains(name, &export(name, &baseline), cause);
        assert!(!env.root.join(name).join("manifest.json").exists());
        fs::remove_file(link).unwrap();
    }
    atomic_write(&report, "current").unwrap();
    let duplicate = archive.join("a-20000105T000000000000000Z");
    let limited = archive.join("a-20000106T000000000000000Z");
    for duplicate in [&duplicate, &limited] {
        fs::create_dir(duplicate).unwrap();
        fs::copy(relocated.join("meta.json"), duplicate.join("meta.json")).unwrap();
        journal(duplicate, binding(), current_prompt(), "");
    }
    let unsafe_opening = duplicate.join("transcript.jsonl");
    fs::rename(&unsafe_opening, duplicate.join("saved")).unwrap();
    symlink("/absent", &unsafe_opening).unwrap();
    assert_failure_contains(
        "late failure",
        &export("failed", &baseline),
        "symlink or non-directory",
    );
    assert_private_inputs_excluded(&env.root.join("failed"));
    fs::remove_file(&unsafe_opening).unwrap();
    fs::rename(duplicate.join("saved"), unsafe_opening).unwrap();
    // The mismatched binding must stop the read before the journal.
    fs::remove_file(foreign.join("usage.jsonl")).unwrap();
    symlink("/absent", foreign.join("usage.jsonl")).unwrap();
    let ended = state.join("sessions/20000103T000000000000000Z");
    let other = state.join("sessions/20000104T000000000000000Z");
    journal(&ended, None, lead(&other), "");
    journal(&other, Some(json!({"session":"s"})), lead(&other), "");
    let enlarge = |path| {
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(16 * 1024 * 1024 + 1)
            .unwrap()
    };
    enlarge(limited.join("usage.jsonl"));
    enlarge(relocated.join("transcript.jsonl"));
    let mut disputed = Vec::new();
    for case in [
        "null",
        "partial",
        "invalid",
        "array",
        "wrong launch",
        "unsubmitted",
    ] {
        let name = format!("a-2000011{}T000000000000000Z", disputed.len());
        let dir = archive.join(&name);
        fs::create_dir(&dir).unwrap();
        let id = uuid::Uuid::new_v4();
        let mut meta = read_json(foreign.join("meta.json"));
        *meta.get_mut("generation").unwrap() = json!(id);
        atomic_write(dir.join("meta.json"), meta.to_string()).unwrap();
        let binding = match case {
            "null" => Some(Value::Null),
            "partial" => Some(json!({"session":"s"})),
            "invalid" => Some(json!({"session":"s","generation":"bad"})),
            "array" => Some(json!(["s", id])),
            _ => None,
        };
        let header = old_prompt(if case == "wrong launch" { wave_id } else { id });
        journal(&dir, binding, header, "");
        if case == "unsubmitted" {
            edit_json(dir.join("acp-state.json"), |m| {
                *m.get_mut("assignment_submitted").unwrap() = false.into()
            });
        }
        disputed.push(name);
    }
    assert_command_success("duplicate", &export("duplicate", &baseline));
    assert_private_inputs_excluded(&env.root.join("duplicate"));
    let duplicates = read_json(env.root.join("duplicate/inventory.json"));
    let ambiguous = |name: &str| {
        let status = field(row(&duplicates, name), "/historical_usage/status");
        assert_eq!(status, "ambiguous", "{name}");
    };
    for name in disputed {
        ambiguous(&name);
        fs::remove_dir_all(archive.join(name)).unwrap();
    }
    for day in ["02", "03", "05"] {
        ambiguous(&format!("a-200001{day}T000000000000000Z"));
    }
    ambiguous("20000103T000000000000000Z");
    ambiguous("20000104T000000000000000Z");
    let limited_row = row(&duplicates, "a-20000106T000000000000000Z");
    let gap = json!({"status":"gap","value":"read_limit"});
    assert_eq!(field(limited_row, "/historical_usage"), &gap);
    let repeated = row(&duplicates, "a-20000103T000000000000000Z");
    assert_eq!(field(repeated, "/observation/sources"), &json!([]));
    fs::remove_dir_all(duplicate).unwrap();
    fs::remove_dir_all(limited).unwrap();
    fs::remove_file(foreign.join("usage.jsonl")).unwrap();
    journal(&foreign, None, old_prompt(wave_id), "");
    journal(&ended, None, lead(&ended), "");
    journal(&other, None, lead(&other), "[");
    let digest = manifest_digest(&export("initial", &baseline));
    assert!(!current.join("usage-v2.json").exists());
    assert!(!relocated.join("usage-v2.json").exists());
    fs::remove_dir_all(state).unwrap();
    let manifest = read_json(copy.join("manifest.json"));
    assert!(manifest.get("legacy_usage").is_none());
    assert_fields(
        &manifest,
        json!({"/mode":"regular", "/excluded/usage_cache":6,
        "/excluded/legacy_report":5, "/excluded/unpublished_archive":1,
        "/exporter": {
            "version": env!("NILES_BUILD_VERSION"), "git_hash": env!("NILES_BUILD_GIT_HASH"),
            "built_at": env!("NILES_BUILD_TIMESTAMP"), "head_time": env!("NILES_BUILD_HEAD_TIMESTAMP"),
            "features": env!("NILES_BUILD_FEATURES")
        }}),
    );
    let initial = env.root.join("initial");
    assert_private_inputs_excluded(&initial);
    let first = read_json(initial.join("manifest.json"));
    assert_fields(
        &first,
        json!({"/mode":"baseline", "/excluded/credentials":2,
        "/excluded/environment":3, "/excluded/configuration":5}),
    );
    let caches = field(&first, "/legacy_usage").as_array().unwrap();
    assert_eq!(caches.len(), 6);
    let cache_path = |name: &str| {
        let item = caches
            .iter()
            .find(|c| field(c, "/name") == name && field(c, "/kind") == "archive")
            .unwrap();
        assert_fields(item, json!({"/project":"demo","/source":old_name}));
        initial.join(field(item, "/path").as_str().unwrap())
    };
    let cache = cache_path("usage.json");
    assert_eq!(fs::read(&cache).unwrap(), b"legacy\n");
    assert_eq!(fs::read(cache_path("pi-usage.json")).unwrap(), b"{}");
    let baseline_records = read_json(initial.join("inventory.json"));
    let archived = row(&baseline_records, "a-20000103T000000000000000Z");
    let archived_usage = field(archived, "/observation");
    assert_fields(
        archived_usage,
        json!({
            "/usage/input_tokens":7,"/usage/cache_read_tokens":3,"/usage/cache_write_tokens":1,
            "/usage/output_tokens":2,"/usage/reasoning_output_tokens":null,
            "/sources/0/role":"journal","/transcript_gap":"read_limit"
        }),
    );
    let journal_path = initial.join(field(archived_usage, "/sources/0/path").as_str().unwrap());
    let original = fs::read(&journal_path).unwrap();
    assert!(original.starts_with(br#"["2026-10-01T08:00:00Z",{"input":7"#));
    let partial = row(&baseline_records, "20000104T000000000000000Z");
    assert_fields(
        partial,
        json!({"/observation/sources/1/role":"main","/observation/usage":null}),
    );
    let verify = || verify_copy(&env, &initial, &digest);
    assert_command_success("offline baseline", &verify());
    atomic_write(&journal_path, b"edited").unwrap();
    assert_failure_contains("journal edit", &verify(), "integrity mismatch");
    atomic_write(journal_path, original).unwrap();
    atomic_write(cache, b"edited\n").unwrap();
    assert_failure_contains("same-length cache edit", &verify(), "integrity mismatch");
    atomic_write(initial.join("manifest.json"), b"{}").unwrap();
    assert_failure_contains(
        "replaced manifest",
        &verify(),
        "manifest integrity mismatch",
    );
    assert_ne!(field(&manifest, "/export_id"), field(&first, "/export_id"));
    let projects = field(&first, "/projects").as_array().unwrap();
    assert_eq!(projects.len(), 2);
    let empty = projects
        .iter()
        .find(|p| field(p, "/alias") == "empty")
        .unwrap();
    assert_eq!(
        field(empty, "/directories"),
        &json!({"sessions":null,"worker":null,"worker/archive":null})
    );
    assert_eq!(field(&manifest, "/projects").as_array().unwrap().len(), 1);
    assert_eq!(fs::metadata(&copy).unwrap().mode() & 0o777, 0o700);
    for file in field(&manifest, "/files").as_array().unwrap() {
        let path = copy.join(field(file, "/path").as_str().unwrap());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let bytes = fs::read(path).unwrap();
        assert_ne!(bytes, b"launch");
        assert_ne!(bytes, b"legacy\n");
        let hash = hex::encode(Sha256::digest(bytes));
        assert_eq!(field(file, "/sha256"), hash.as_str());
    }
    let records_json = read_json(copy.join("inventory.json"));
    let records = records_json.as_array().unwrap();
    assert_eq!(records.len(), 9);
    let decision = "/files/decisions.log/state";
    let has_decision = |r: &&Value| r.pointer(decision).and_then(Value::as_str) == Some("included");
    assert_eq!(records.iter().filter(has_decision).count(), 2);
    assert!(field(row(&records_json, stamp), "/ended_at").is_null());
    let worker = row(&records_json, "a");
    assert_fields(
        worker,
        json!({
            "/kind":"worker", "/launch_phase":"active", "/launch_id":generation,
            "/missing_gate_logs":1, "/files/status.log/state":"partial"
        }),
    );
    let shared = "a-20000102T000000000000000Z";
    let recent = "a-20000103T000000000000000Z";
    for (root, rows) in [(&copy, &records_json), (&initial, &baseline_records)] {
        let check = |name: &str, source: &str, expected: &str| {
            let record = row(rows, name);
            let report = field(record, "/files/report.md");
            assert_eq!(field(record, "/report_source"), source);
            assert_eq!(field(report, "/state"), "included");
            let path = root.join(field(report, "/path").as_str().unwrap());
            assert_eq!(fs::read_to_string(path).unwrap(), expected);
        };
        check("a", &format!("{generation}/report.md"), "current");
        check(recent, &format!("{prior_id}/report.md"), "archived UUID");
        if root == &initial {
            check(old_name, "report.md", "old report");
            check(shared, "report.md", "shared");
        }
    }
    let unknown = row(&baseline_records, "a-20000104T000000000000000Z");
    for record in [row(&records_json, shared), unknown] {
        assert_eq!(field(record, "/files/report.md/state"), "unresolved");
    }
    let old = row(&records_json, old_name);
    assert_fields(
        old,
        json!({"/launch_id":null, "/files/report.md/state":"unresolved",
        "/missing_gate_logs":0,"/id":"a","/archived_at":"2000-01-01T00:00:00Z"}),
    );
    let files = field(row(&baseline_records, old_name), "/files");
    assert!(files.get("usage.json").is_none());
    let gate = field(old, "/files/gate-1-check.log/path").as_str().unwrap();
    assert_eq!(fs::read(copy.join(gate)).unwrap(), b"passed");
    let outcome = |source| field(row(&baseline_records, source), "/historical_usage");
    for source in [stamp, old_name] {
        assert_eq!(field(outcome(source), "/status"), "ambiguous");
    }
    for source in ["20000102T000000000000000Z", "20000104T000000000000000Z"] {
        assert_eq!(field(outcome(source), "/status"), "gap");
    }
    assert!(worker.get("historical_usage").is_none());
    for (source, status) in [
        ("20000103T000000000000000Z", "retained"),
        (shared, "recalculated"),
        (recent, "recalculated"),
    ] {
        let expected = json!({"status":status,"value":{"2026-10-01T08:00:00Z":13}});
        assert_eq!(outcome(source), &expected, "{source}");
    }
}
