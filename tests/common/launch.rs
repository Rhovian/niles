use super::{atomic_write, json_field, read_json, set_json_field};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

pub fn worker(
    workspace: &Path,
    id: &str,
    window: &str,
    label: Option<&str>,
    status: &[u8],
) -> PathBuf {
    let dir = super::write_worker(workspace, id, window, label, status);
    publish(&dir);
    dir
}

pub fn publish(dir: &Path) -> String {
    let path = dir.join("meta.json");
    let mut meta = replacement_meta(&path);
    let window = json_field(&meta, "/window").as_str().unwrap();
    if !window.starts_with("herdr://") {
        socket(&mut meta, Path::new("/tmp/niles-test-tmux"));
    }
    set_json_field(&mut meta, "execution", native());
    let id = json_field(&meta, "/generation")
        .as_str()
        .unwrap()
        .to_owned();
    let launch = dir.join(&id).join("launch.sh");
    fs::create_dir(dir.join(&id)).unwrap();
    fs::rename(dir.join("launch.sh"), &launch).unwrap();
    *meta.get_mut("launch").unwrap() = json!(launch);
    atomic_write(path, serde_json::to_vec_pretty(&meta).unwrap()).unwrap();
    id
}

pub fn script(dir: &Path) -> PathBuf {
    let meta = read_json(dir.join("meta.json"));
    json_field(&meta, "/launch").as_str().unwrap().into()
}

pub fn submit_report(mut command: Command, dir: &Path, body: &str) -> Output {
    let meta = read_json(dir.join("meta.json"));
    let id = json_field(&meta, "/generation").as_str().unwrap();
    atomic_write(dir.join(id).join("report.md"), body).unwrap();
    command.env("NILES_AGENT_DIR", dir);
    command.env("NILES_AGENT_GENERATION", id).output().unwrap()
}

pub fn replacement_meta(path: &Path) -> serde_json::Value {
    let mut meta = read_json(path);
    set_json_field(&mut meta, "generation", json!(uuid::Uuid::new_v4()));
    set_json_field(&mut meta, "phase", "active".into());
    meta
}

pub fn socket(meta: &mut serde_json::Value, path: &Path) {
    use sha2::{Digest, Sha256};
    set_json_field(
        meta,
        "mux_socket",
        json!(hex::encode(Sha256::digest(
            path.as_os_str().as_encoded_bytes()
        ))),
    );
}

pub fn native() -> serde_json::Value {
    json!({
        "mode":"native-tui","billing":"undeclared",
        "capabilities":{"cancel":false,"attention":false,"resume":"unavailable"}
    })
}
