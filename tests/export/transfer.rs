use super::*;
use std::process::Output;

pub(super) fn baseline(env: &TestEnv, machine: &str, name: &str) -> Output {
    env.niles(&env.root, &["export", "--baseline", "--all"])
        .args(["--machine", machine, "--output", name])
        .output()
        .unwrap()
}

pub(super) fn manifest_digest(result: &Output) -> String {
    assert_command_success("baseline", result);
    let output = stdout_of(result);
    let first = output.lines().next().unwrap();
    first.strip_prefix("manifest_sha256 ").unwrap().to_owned()
}

pub(super) fn verify_copy(env: &TestEnv, dir: &Path, digest: &str) -> Output {
    env.niles(
        &env.root,
        &["verify-export", dir.to_str().unwrap(), "--sha256", digest],
    )
    .env("HOME", env.root.join("absent"))
    .env("PATH", "")
    .output()
    .unwrap()
}

pub(super) fn verified_copy(env: &TestEnv, dir: &Path, digest: &str) -> (Value, Value) {
    assert_command_success("offline", &verify_copy(env, dir, digest));
    (
        read_json(dir.join("manifest.json")),
        read_json(dir.join("inventory.json")),
    )
}

pub(super) fn listed_path<'a>(manifest: &Value, file: &'a Value) -> &'a str {
    let path = field(file, "/path");
    let files = field(manifest, "/files").as_array().unwrap();
    assert!(files.iter().any(|entry| field(entry, "/path") == path));
    path.as_str().unwrap()
}

#[test]
fn verified_copy_preserves_launch_metadata_after_setup_edits() {
    let offline = TestEnv::new("observer");
    let copy = offline.root.join("copy");
    let env = TestEnv::with_manifest("launch-export", "claude");
    register_project(&env, "demo", &env.root);
    common::write_executable(&env.bin.join("claude"), "#!/bin/sh\nexit 0\n");
    assert_command_success("lead", &env.run(&["start", "--keep-skills"]));
    assert_command_success("worker", &env.spawn("worker", &["job", "task"]));
    let state = state_dir(&env.root);
    let sessions = fs::read_dir(state.join("sessions"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let lead = common::only(&sessions).path();
    let id = lead.file_name().unwrap().to_str().unwrap();
    let worker = state.join("worker/job");
    let skills = env.home.join(".niles");
    let originals =
        [(id, "session.json", &lead), ("job", "meta.json", &worker)].map(|(source, name, dir)| {
            let bytes = fs::read(dir.join(name)).unwrap();
            let meta: Value = serde_json::from_slice(&bytes).unwrap();
            let skill = field(&meta, "/provenance/skills/0/name").as_str().unwrap();
            common::write_skill(&skills, skill, "updated", "new instructions");
            (source, name, bytes)
        });
    common::edit_manifest(&env.root, |text| text.replace("sonnet", "haiku"));
    let digest = manifest_digest(&baseline(&env, "local", "bundle"));
    fs::rename(env.root.join("bundle"), &copy).unwrap();
    drop(env);
    let (manifest, rows) = verified_copy(&offline, &copy, &digest);
    for (source, name, bytes) in originals {
        let file = field(row(&rows, source), &format!("/files/{name}"));
        assert_eq!(field(file, "/state"), "included");
        assert_eq!(
            fs::read(copy.join(listed_path(&manifest, file))).unwrap(),
            bytes
        );
    }
}
