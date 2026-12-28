use super::transfer::{baseline, listed_path, verified_copy};
use super::*;
use std::collections::BTreeMap;
use zstd::stream;

fn assert_ambiguous(rows: &Value) {
    for row in rows.as_array().unwrap() {
        if field(row, "/kind") != "worker" {
            assert_fields(
                row,
                json!({"/historical_usage/status":"ambiguous","/observation/sources":[]}),
            );
        }
    }
}

#[test]
fn offline_baseline_counts_one_snapshot_per_machine() {
    let offline = TestEnv::new("offline");
    let mut ledger = BTreeMap::new();
    let mut transfers = Vec::new();
    for machine in ["east", "west"] {
        let env = TestEnv::new(machine);
        let workspace = &env.root;
        register_project(&env, "demo", workspace);
        let state = state_dir(workspace);
        let stamp = "20260102T030405000000000Z";
        let lead = state.join("sessions").join(stamp);
        fs::create_dir_all(&lead).unwrap();
        let session = uuid::Uuid::nil();
        let claude = json!({"family":"claude","session_id":session});
        let mut meta = json!({"id":stamp,"workspace":workspace,"agent":"agent","entry_skill":"lead",
            "created_at":"2026-01-02T03:04:05Z","brief":lead.join("lead.md"),"session_link":claude});
        if machine == "west" {
            set_json_field(
                &mut meta,
                "provenance",
                json!({
                    "build":{"version":"earlier","git_hash":"unknown","built_at":"unknown",
                        "head_time":"unknown","features":"none"},
                    "selection":"entry_agent", "prompt_sha256":"0".repeat(64),
                    "skills":[{"name":"lead","source":{"local":"global"},"body_sha256":"1".repeat(64)}]
                }),
            );
        }
        atomic_write(lead.join("session.json"), meta.to_string()).unwrap();
        let cache = if machine == "east" {
            "usage.json"
        } else {
            "usage-v2.json"
        };
        atomic_write(lead.join(cache), r#"{"2026-01-02T03:00:00Z":10}"#).unwrap();
        let project = env.home.join(".claude/projects/demo");
        let subs = project.join(session.to_string()).join("subagents");
        fs::create_dir_all(&subs).unwrap();
        let at = "2026-01-02T03:05:00Z";
        let message = |id| json!({"type":"assistant","sessionId":session,"timestamp":at,"message":{"id":id,"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":2,"cache_read_input_tokens":3,"cache_creation_input_tokens":4}}});
        let main = message("a");
        let path = project.join(format!("{session}.jsonl"));
        atomic_write(&path, format!("{main}\n")).unwrap();
        let export = |name: &str| baseline(&env, machine, name);
        let inspect = |name: &str| {
            assert_command_success(name, &export(name));
            read_json(env.root.join(name).join("inventory.json"))
        };
        let mut capture = |name: &str| {
            let digest = manifest_digest(&export(name));
            let manifest = read_json(env.root.join(name).join("manifest.json"));
            ledger.insert(
                machine,
                (field(&manifest, "/export_id").clone(), digest.clone()),
            );
            let dir = offline.root.join(format!("{machine}-{name}"));
            fs::rename(env.root.join(name), &dir).unwrap();
            transfers.push((dir, digest));
        };
        if machine == "east" {
            capture("superseded");
        }
        atomic_write(&path, format!("{main}\n{}\n", message("b"))).unwrap();
        atomic_write(
            subs.join("child.jsonl"),
            format!("{main}\n{}\n", message("sub")),
        )
        .unwrap();
        let worker = |id, link| {
            let dir = write_worker(workspace, id, "w", None, b"");
            let generation = launch::publish(&dir);
            edit_json(dir.join("meta.json"), |m| {
                set_json_field(m, "session_link", link)
            });
            let archive = state.join(format!("worker/archive/{id}-{stamp}"));
            fs::create_dir_all(archive.parent().unwrap()).unwrap();
            fs::rename(&dir, &archive).unwrap();
            (
                archive,
                format!("# Niles worker brief\ngeneration: {generation}\n"),
            )
        };
        let codex_name = format!("c-{stamp}");
        let (codex, brief) = worker("c", json!({"family":"codex"}));
        let day = env.home.join(".codex/sessions/2026/01/02");
        fs::create_dir_all(&day).unwrap();
        let header = json!({"type":"session_meta","payload":{"cwd":workspace,"id":session}});
        let user = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":brief}]}});
        let count = json!({"type":"event_msg","timestamp":at,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":10,"cached_input_tokens":8,"output_tokens":4,"reasoning_output_tokens":1}}}});
        let body = format!("{header}\n{user}\n{count}\n{count}\n");
        let plain = day.join("rollout-one.jsonl");
        atomic_write(
            plain.with_extension("jsonl.zst"),
            stream::encode_all(body.as_bytes(), 0).unwrap(),
        )
        .unwrap();
        if machine == "east" {
            atomic_write(&plain, &body).unwrap();
            let duplicate = day.join("rollout-other.jsonl");
            atomic_write(&duplicate, format!("{body}foreign-only-private")).unwrap();
            let foreign = subs.join("unrelated.jsonl");
            atomic_write(
                &foreign,
                format!(
                    "{main}\n{}\n",
                    json!({"sessionId":"elsewhere","text":"foreign-only-private"})
                ),
            )
            .unwrap();
            let rows = inspect("ambiguous");
            assert_ambiguous(&rows);
            let manifest = read_json(env.root.join("ambiguous/manifest.json"));
            for entry in field(&manifest, "/files").as_array().unwrap() {
                assert!(
                    !field(entry, "/path")
                        .as_str()
                        .unwrap()
                        .contains("provider-")
                );
            }
            fs::remove_file(foreign).unwrap();
            fs::remove_file(&duplicate).unwrap();
            let corrupt = day.join("rollout-corrupt.jsonl.zst");
            atomic_write(&corrupt, b"invalid").unwrap();
            atomic_write(&path, format!("{main}\ninvalid\n")).unwrap();
            let rows = inspect("corrupt");
            assert_eq!(
                field(row(&rows, stamp), "/historical_usage/value"),
                "invalid_json"
            );
            atomic_write(&path, format!("{main}\n{}\n", message("b"))).unwrap();
            let codex_row = row(&rows, &codex_name);
            assert_fields(
                codex_row,
                json!({"/historical_usage/status":"gap","/observation/sources":[]}),
            );
            fs::remove_file(corrupt).unwrap();
            atomic_write(&duplicate, "{").unwrap();
            let rows = inspect("partial");
            assert_eq!(
                field(row(&rows, &codex_name), "/historical_usage/value"),
                "incomplete_json"
            );
            fs::remove_file(duplicate).unwrap();
        }
        let live = state.join("worker/p/pi");
        let (archive, brief) = worker("p", json!({"family":"pi","session_dir":live}));
        let user =
            json!({"type":"message","timestamp":at,"message":{"role":"user","content":brief}});
        let reply = json!({"type":"message","id":"x","timestamp":at,"message":{"role":"assistant","stopReason":"stop","usage":{"input":1,"output":2,"cacheRead":3,"cacheWrite":0}}});
        let history = format!("{user}\n{reply}\n{reply}\n");
        fs::create_dir_all(&live).unwrap();
        atomic_write(
            live.join("replacement.jsonl"),
            format!("{history}foreign-only-private"),
        )
        .unwrap();
        let pi = archive.join("pi");
        fs::create_dir(&pi).unwrap();
        let file = pi.join("old.jsonl");
        if machine == "east" {
            symlink(&path, &file).unwrap();
            assert_failure_contains(
                "linked history",
                &export("linked"),
                "symlink or non-directory",
            );
            fs::remove_file(&file).unwrap();
            atomic_write(&file, history).unwrap();
            atomic_write(pi.join("notes"), "foreign-only-private").unwrap();
            atomic_write(
                pi.join("branch.jsonl"),
                r#"{"type":"session","parentSession":"foreign-only-private"}
"#,
            )
            .unwrap();
        }
        let meta = read_json(codex.join("meta.json"));
        let pin = codex.join(format!(
            "codex-{}.json",
            field(&meta, "/generation").as_str().unwrap()
        ));
        if machine == "west" {
            atomic_write(
                &pin,
                json!({"id":session,"day":"2026-01-02","name":"rollout-one.jsonl"}).to_string(),
            )
            .unwrap();
        }
        if machine == "east" {
            atomic_write(day.parent().unwrap().join("0123"), b"not a directory").unwrap();
        }
        capture("selected");
        assert_eq!(pin.exists(), machine == "west");
        if machine == "east" {
            let legacy = archive.join("meta.json");
            edit_json(&legacy, |m| {
                m.as_object_mut().unwrap().remove("generation");
                m.as_object_mut().unwrap().remove("phase");
                set_json_field(m, "launch", json!(live.with_file_name("launch.sh")));
            });
            atomic_write(archive.join("brief.md"), brief).unwrap();
            let pi_name = format!("p-{stamp}");
            let rows = inspect("legacy");
            assert_eq!(
                field(row(&rows, &pi_name), "/observation/usage/input_tokens"),
                1
            );
            let copy = archive.with_file_name("p-20260103T030405000000000Z");
            fs::create_dir_all(copy.join("pi")).unwrap();
            for name in ["meta.json", "brief.md", "pi/old.jsonl"] {
                fs::copy(archive.join(name), copy.join(name)).unwrap();
            }
            worker("a", claude);
            let (earlier, _) = worker("d", json!({"family":"codex"}));
            edit_json(earlier.join("meta.json"), |m| {
                set_json_field(m, "created_at", json!("2025-01-02T03:04:05Z"))
            });
            let second = day.join("rollout-two.jsonl");
            let c = field(&meta, "/generation").as_str().unwrap();
            let d = field(&read_json(earlier.join("meta.json")), "/generation")
                .as_str()
                .unwrap()
                .to_owned();
            atomic_write(&second, body.replace(c, &d)).unwrap();
            let earlier_pin = earlier.join(format!("codex-{d}.json"));
            atomic_write(
                &earlier_pin,
                json!({"id":session,"day":"2026-01-02","name":"rollout-two.jsonl"}).to_string(),
            )
            .unwrap();
            let rows = inspect("duplicate");
            assert_ambiguous(&rows);
            fs::remove_file(earlier_pin).unwrap();
            fs::remove_file(second).unwrap();
            let old = env.home.join(".codex/sessions/2025/12/30");
            fs::create_dir_all(&old).unwrap();
            atomic_write(old.join("rollout-old.jsonl"), &body).unwrap();
            let rows = inspect("cutoff");
            assert_fields(
                row(&rows, &codex_name),
                json!({"/observation/usage/output_tokens":4}),
            );
            atomic_write(archive.join("brief.md"), [0xff]).unwrap();
            atomic_write(&pin, b"invalid").unwrap();
            #[cfg(target_os = "linux")]
            {
                use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
                atomic_write(copy.join("pi").join(OsStr::from_bytes(b"bad-\xff")), b"").unwrap();
            }
            let rows = inspect("invalid");
            #[cfg(target_os = "linux")]
            assert_eq!(
                field(
                    row(&rows, "p-20260103T030405000000000Z"),
                    "/historical_usage/value"
                ),
                "other"
            );
            assert_fields(
                row(&rows, &pi_name),
                json!({"/historical_usage/status":"gap","/files/brief.md/state":"included"}),
            );
            assert_fields(
                row(&rows, &codex_name),
                json!({"/historical_usage/value":"invalid_json"}),
            );
        }
        assert_eq!(
            fs::read_to_string(lead.join(cache)).unwrap(),
            r#"{"2026-01-02T03:00:00Z":10}"#
        );
    }
    let mut total = [0u64; 4];
    let mut missing = Vec::new();
    for (dir, digest) in transfers {
        let (manifest, rows) = verified_copy(&offline, &dir, &digest);
        let machine = field(&manifest, "/machine").as_str().unwrap();
        let selected = (field(&manifest, "/export_id").clone(), digest);
        if ledger.get(machine) != Some(&selected) {
            assert_fields(&rows, json!({"/0/observation/cache":"equal"}));
        } else {
            let rows = rows.as_array().unwrap();
            assert_eq!(rows.len(), 4);
            let excluded = |values: &serde_json::Value| {
                values
                    .as_object()
                    .unwrap()
                    .values()
                    .map(|v| v.as_u64().unwrap())
                    .sum::<u64>()
            };
            let skipped = rows
                .iter()
                .map(|r| field(r, "/excluded_entries").as_u64().unwrap())
                .sum::<u64>();
            assert_eq!(excluded(field(&manifest, "/excluded")), skipped);
            assert_eq!(
                field(&manifest, "/excluded/provider"),
                if machine == "east" { 3 } else { 2 }
            );
            assert_eq!(
                field(&manifest, "/projects/0/directories/worker~1archive/records"),
                2
            );
            for row in rows {
                if field(row, "/kind") == "worker" {
                    assert!(field(row, "/id").is_null());
                    assert_eq!(field(row, "/historical_usage/status"), "gap");
                    continue;
                }
                let observation = field(row, "/observation");
                if machine == "west" && field(row, "/id") == "p" {
                    assert!(field(observation, "/usage").is_null());
                    assert_eq!(field(row, "/historical_usage/status"), "gap");
                    continue;
                }
                assert_eq!(field(row, "/historical_usage/status"), "recalculated");
                let sources = field(observation, "/sources").as_array().unwrap();
                for source in sources {
                    let path = dir.join(listed_path(&manifest, source));
                    if field(row, "/id") == "c" {
                        assert_eq!(path.extension().unwrap() == "zst", machine == "west");
                        assert_fields(
                            observation,
                            json!({"/usage/reasoning_output_tokens":1,"/usage/cache_write_tokens":null}),
                        );
                    }
                }
                if field(row, "/kind") == "lead" {
                    let path = listed_path(&manifest, field(row, "/files/session.json"));
                    let meta = read_json(dir.join(path));
                    let version = meta.get("provenance").map(|p| field(p, "/build/version"));
                    assert_eq!(version, (machine == "west").then_some(&json!("earlier")));
                    assert_eq!(sources.len(), 2);
                    assert_eq!(field(observation, "/cache"), "different");
                }
                for (sum, key) in total.iter_mut().zip([
                    "input_tokens",
                    "cache_read_tokens",
                    "cache_write_tokens",
                    "output_tokens",
                ]) {
                    if let Some(value) = field(observation, &format!("/usage/{key}")).as_u64() {
                        *sum = sum.checked_add(value).unwrap();
                    } else {
                        missing.push(key);
                    }
                }
            }
        }
    }
    assert_eq!(total, [11, 37, 24, 22]);
    assert_eq!(missing, ["cache_write_tokens"; 2]);
}
