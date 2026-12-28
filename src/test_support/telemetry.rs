use crate::store::{atomic_write, paths};
use crate::telemetry::fixtures::PI;
use crate::util;
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::fs;

pub(crate) fn write(path: &Utf8Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    atomic_write(path, body).unwrap();
}

pub(crate) fn pi_transcript(brief: &str) -> String {
    let user = json!({"type":"message","timestamp":"2026-10-01T00:00:00Z","message":{"role":"user","content":brief}});
    format!("{user}\n{PI}")
}

pub(crate) fn pi_link(dir: &Utf8Path) -> Value {
    write(&dir.join("session.jsonl"), PI);
    json!({ "family": "pi", "session_dir": dir })
}

pub(crate) fn archive(
    workspace: &Utf8Path,
    id: &str,
    created: &str,
    closed: &str,
    link: Option<Value>,
) -> Utf8PathBuf {
    let niles = paths::project_dir(workspace).unwrap();
    let closed: DateTime<Utc> = closed.parse().unwrap();
    let dir = niles.join(format!(
        "worker/archive/{id}-{}",
        util::timestamp_id(&closed)
    ));
    let meta = json!({
        "id": id, "skill": "worker", "agent": "pi:tencent/hy3:high",
        "created_at": created, "project": workspace,
        "window": format!("demo:{id}"), "launch": niles.join(format!("worker/{id}/launch.sh")),
        "brief": niles.join(format!("worker/{id}/brief.md")), "session_link": link,
    });
    write(&dir.join("meta.json"), &meta.to_string());
    dir
}

pub(crate) fn lead(
    workspace: &Utf8Path,
    started: &str,
    ended_at: Option<&str>,
    link: Value,
) -> Utf8PathBuf {
    let niles = paths::project_dir(workspace).unwrap();
    let at: DateTime<Utc> = started.parse().unwrap();
    let id = util::timestamp_id(&at);
    let dir = niles.join("sessions").join(&id);
    let meta = json!({
        "id": id, "entry_skill": "coordinator", "agent": "pi:tencent/hy3:high", "created_at": started, "ended_at": ended_at,
        "workspace": workspace, "brief": dir.join("lead.md"), "session_link": link,
    });
    write(&dir.join("session.json"), &meta.to_string());
    dir
}
