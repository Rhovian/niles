pub(crate) use crate::common::*;
pub(crate) use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) fn reservation_file(env: &TestEnv, key: serde_json::Value) -> fs::File {
    use sha2::{Digest, Sha256};
    let locks = env.home.join(".niles/locks");
    fs::create_dir_all(&locks).unwrap();
    fs::File::create(locks.join(hex::encode(Sha256::digest(key.to_string())))).unwrap()
}

pub(crate) fn assert_no_controls(env: &TestEnv, id: &str) {
    for (args, capability) in [
        (&["cancel", id][..], "cancel"),
        (&["resume", id][..], "resume"),
        (&["approve", id, "100", "yes"][..], "attention"),
    ] {
        assert_failure_contains(
            capability,
            &env.run(args),
            &format!("harness does not support {capability}"),
        );
    }
}

pub(crate) fn headless_by_default(env: &TestEnv) {
    edit_manifest(&env.root, |body| {
        format!("{body}workers: {{mode: headless, billing: subscription}}\n")
    });
}

pub(crate) fn write_corrupt_worker_fixture(workspace: &Path, id: &str) -> PathBuf {
    let worker_dir = state_dir(workspace).join("worker").join(id);
    fs::create_dir_all(&worker_dir).unwrap();
    atomic_write(worker_dir.join("status.log"), "working: bad metadata\n").unwrap();
    atomic_write(
        worker_dir.join("meta.json"),
        serde_json::to_vec_pretty(&serde_json::json!({"id": id, "agent": "codex"})).unwrap(),
    )
    .unwrap();
    worker_dir
}

pub(crate) fn latest_archive_dir(workspace: &Path, id: &str) -> PathBuf {
    let archive_root = state_dir(workspace).join("worker/archive");
    let prefix = format!("{id}-");
    let mut archives = fs::read_dir(&archive_root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect::<Vec<_>>();
    archives.sort();
    archives.pop().expect("expected worker archive")
}

pub(crate) fn assert_archived_with_closed_sentinel(workspace: &Path, id: &str) {
    let label = workspace.display();
    assert!(
        !state_dir(workspace).join("worker").join(id).exists(),
        "{label}"
    );
    let archive_dir = latest_archive_dir(workspace, id);
    assert!(archive_dir.join("meta.json").is_file(), "{label}");
    assert!(
        fs::read_to_string(archive_dir.join("status.log"))
            .unwrap()
            .contains(&format!("closed: {id}")),
        "{label}"
    );
}
