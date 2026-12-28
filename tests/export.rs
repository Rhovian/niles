#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod common;

use common::{
    TestEnv, assert_command_success, assert_failure_contains, atomic_write, edit_json, launch,
    read_json, register_project, state_dir, stdout_of, write_worker,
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
        .find(|r| r["source"] == source)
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
            assert!(
                !["transcript.jsonl", "usage.jsonl", "acp-state.json"].contains(&name),
                "{path:?}"
            );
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
    let archived = state.join(format!("worker/archive/a-{stamp}"));
    fs::create_dir_all(archived.parent().unwrap()).unwrap();
    fs::rename(write_worker(&workspace, "a", "w", None, b""), &archived).unwrap();
    let archive = archived.parent().unwrap();
    fs::create_dir(archive.join(".unpublished-0")).unwrap();
    let wave = write_worker(&workspace, "a", "w", None, b"");
    let wave_id = uuid::Uuid::new_v4();
    edit_json(wave.join("meta.json"), |m| {
        m["generation"] = json!(wave_id);
        m["session_link"] = json!({"family":"acp","dir":wave});
        m["phase"] = json!("active");
    });
    atomic_write(wave.join("report.md"), "shared").unwrap();
    fs::create_dir(wave.join(wave_id.to_string())).unwrap();
    atomic_write(wave.join(wave_id.to_string()).join("report.md"), "stray").unwrap();
    fs::rename(&wave, archive.join("a-20000102T000000000000000Z")).unwrap();
    let prior = write_worker(&workspace, "a", "w", None, b"");
    let prior_id = launch::publish(&prior);
    let script = launch::script(&prior);
    edit_json(prior.join("meta.json"), |m| {
        m["session_link"] = json!({"family":"acp","dir":prior})
    });
    let journal = |dir: &Path, binding: Option<Value>, text: String, tail: &str| {
        atomic_write(dir.join("acp-state.json"), r#"{"session":"s","assignment_submitted":true,"capabilities":{"cancel":true,"resume":true,"attention":true},"turn":{"state":"Running"}}"#).unwrap();
        let mut opening = json!({"role":"user","timestamp":"2026-10-01T08:00:00Z","content":{"type":"text","text":text}});
        if let Some(binding) = binding {
            opening["binding"] = binding;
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
        meta["launch"] = "/foreign/launch.sh".into()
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
        meta["gates"] = json!({"post":[
            {"name":"check","run":["true"]},
            {"name":"lint","run":["true"]}
        ]});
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
            meta["ended_at"] = "2026-10-02T00:00:00Z".into();
            meta["session_link"] = json!({"family":"acp","dir":dir});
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
    let unbound = state.join("sessions").join(stamp).join("usage.json");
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
        meta["generation"] = json!(id);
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
                m["assignment_submitted"] = false.into()
            });
        }
        disputed.push(name);
    }
    assert_command_success("duplicate", &export("duplicate", &baseline));
    assert_private_inputs_excluded(&env.root.join("duplicate"));
    let duplicates = read_json(env.root.join("duplicate/inventory.json"));
    let ambiguous = |name: &str| {
        assert_eq!(
            row(&duplicates, name)["historical_usage"]["status"],
            "ambiguous",
            "{name}"
        );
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
    assert_eq!(
        row(&duplicates, "a-20000106T000000000000000Z")["historical_usage"],
        json!({"status":"gap","value":"read_limit"})
    );
    fs::remove_dir_all(duplicate).unwrap();
    fs::remove_dir_all(limited).unwrap();
    fs::remove_file(foreign.join("usage.jsonl")).unwrap();
    journal(&foreign, None, old_prompt(wave_id), "");
    journal(&ended, None, lead(&ended), "");
    journal(&other, None, lead(&other), "[");
    let retry = export("initial", &baseline);
    assert_command_success("baseline retry", &retry);
    let summary = stdout_of(&retry);
    let digest = summary
        .lines()
        .next()
        .unwrap()
        .strip_prefix("manifest_sha256 ")
        .unwrap();
    assert!(!current.join("usage-v2.json").exists());
    assert!(!relocated.join("usage-v2.json").exists());
    fs::remove_dir_all(state).unwrap();
    let manifest = read_json(copy.join("manifest.json"));
    assert_eq!(manifest["mode"], "regular");
    assert!(manifest.get("legacy_usage").is_none());
    assert_eq!(manifest["excluded"]["usage_cache"], 5);
    assert_eq!(manifest["excluded"]["legacy_report"], 5);
    assert_eq!(manifest["excluded"]["unpublished_archive"], 1);
    let initial = env.root.join("initial");
    assert_private_inputs_excluded(&initial);
    let first = read_json(initial.join("manifest.json"));
    assert_eq!(first["mode"], "baseline");
    assert_eq!(first["excluded"]["credentials"], 2);
    assert_eq!(first["excluded"]["environment"], 3);
    assert_eq!(first["excluded"]["configuration"], 5);
    let caches = first["legacy_usage"].as_array().unwrap();
    assert_eq!(caches.len(), 5);
    let cache_path = |name: &str| {
        let item = caches
            .iter()
            .find(|c| c["name"] == name && c["kind"] == "archive")
            .unwrap();
        assert_eq!(item["project"], "demo");
        assert_eq!(item["kind"], "archive");
        assert_eq!(
            item["source"],
            archived.file_name().unwrap().to_str().unwrap()
        );
        initial.join(item["path"].as_str().unwrap())
    };
    let cache = cache_path("usage.json");
    assert_eq!(fs::read(&cache).unwrap(), b"legacy\n");
    assert_eq!(fs::read(cache_path("pi-usage.json")).unwrap(), b"{}");
    let baseline_records = read_json(initial.join("inventory.json"));
    let verify = || {
        env.niles(&env.root, &["verify-export", "initial", "--sha256", digest])
            .env("HOME", env.root.join("absent"))
            .env("PATH", "")
            .output()
            .unwrap()
    };
    assert_command_success("offline baseline", &verify());
    atomic_write(cache, b"edited\n").unwrap();
    assert_failure_contains("same-length cache edit", &verify(), "integrity mismatch");
    atomic_write(initial.join("manifest.json"), b"{}").unwrap();
    assert_failure_contains(
        "replaced manifest",
        &verify(),
        "manifest integrity mismatch",
    );
    assert_ne!(manifest["export_id"], first["export_id"]);
    let projects = first["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 2);
    let empty = projects.iter().find(|p| p["alias"] == "empty").unwrap();
    assert_eq!(
        empty["directories"],
        json!({"sessions":null,"worker":null,"worker/archive":null})
    );
    assert_eq!(manifest["projects"].as_array().unwrap().len(), 1);
    assert_eq!(fs::metadata(&copy).unwrap().mode() & 0o777, 0o700);
    for file in manifest["files"].as_array().unwrap() {
        let path = copy.join(file["path"].as_str().unwrap());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let bytes = fs::read(path).unwrap();
        assert_ne!(bytes, b"launch");
        assert_ne!(bytes, b"legacy\n");
        assert_eq!(file["sha256"], hex::encode(Sha256::digest(bytes)));
    }
    let records_json = read_json(copy.join("inventory.json"));
    let records = records_json.as_array().unwrap();
    assert_eq!(records.len(), 9);
    assert_eq!(
        records
            .iter()
            .filter(|r| r["files"]["decisions.log"]["state"] == "included")
            .count(),
        2
    );
    assert!(row(&records_json, stamp)["ended_at"].is_null());
    let worker = records.iter().find(|r| r["kind"] == "worker").unwrap();

    assert_eq!(worker["launch_phase"], "active");
    assert_eq!(worker["launch_id"], json!(generation));
    assert_eq!(worker["missing_gate_logs"], 1);
    assert_eq!(worker["files"]["status.log"]["state"], "partial");
    let old_name = "a-20000101T000000000000000Z";
    let shared = "a-20000102T000000000000000Z";
    let recent = "a-20000103T000000000000000Z";
    for (root, rows) in [(&copy, &records_json), (&initial, &baseline_records)] {
        let check = |name: &str, source: &str, expected: &str| {
            let record = row(rows, name);
            let report = &record["files"]["report.md"];
            assert_eq!(record["report_source"], source);
            assert_eq!(report["state"], "included");
            assert_eq!(
                fs::read_to_string(root.join(report["path"].as_str().unwrap())).unwrap(),
                expected
            );
        };
        check("a", &format!("{generation}/report.md"), "current");
        check(recent, &format!("{prior_id}/report.md"), "archived UUID");
        if root == &initial {
            check(old_name, "report.md", "old report");
            check(shared, "report.md", "shared");
        }
    }
    assert_eq!(
        row(&records_json, shared)["files"]["report.md"]["state"],
        "unresolved"
    );
    let old = row(&records_json, old_name);
    assert!(old["launch_id"].is_null());
    assert_eq!(old["files"]["report.md"]["state"], "unresolved");
    assert!(
        row(&baseline_records, old_name)["files"]
            .get("usage.json")
            .is_none()
    );
    assert_eq!(old["missing_gate_logs"], 0);
    assert_eq!(old["id"], "a");
    assert_eq!(old["archived_at"], "2000-01-01T00:00:00Z");
    assert_eq!(
        fs::read(copy.join(old["files"]["gate-1-check.log"]["path"].as_str().unwrap())).unwrap(),
        b"passed"
    );
    assert_eq!(
        row(&baseline_records, "a-20000104T000000000000000Z")["files"]["report.md"]["state"],
        "unresolved"
    );
    let outcome = |source| &row(&baseline_records, source)["historical_usage"];
    assert_eq!(outcome(stamp)["status"], "ambiguous");
    assert_eq!(outcome("20000102T000000000000000Z")["status"], "gap");
    assert_eq!(
        outcome("20000103T000000000000000Z"),
        &json!({"status":"retained","value":{"2026-10-01T08:00:00Z":13}})
    );
    let torn = "20000104T000000000000000Z";
    assert_eq!(outcome(torn)["status"], "gap");
    assert!(worker.get("historical_usage").is_none());
    assert_eq!(outcome(old_name)["status"], "ambiguous");
    assert_eq!(outcome(shared), outcome(recent));
    assert_eq!(
        outcome(recent),
        &json!({"status":"recalculated","value":{"2026-10-01T08:00:00Z":13}})
    );
}
