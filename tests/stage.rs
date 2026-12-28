#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
mod common;
use common::*;
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

struct Worker {
    env: TestEnv,
    dir: PathBuf,
    generation: String,
}
impl Worker {
    fn new(rounds: Option<u8>, skills: &[&str]) -> Self {
        let env = TestEnv::new("niles-stage");
        let dir = write_worker(&env.root, "staged", "@1", None, b"");
        edit_json(dir.join("meta.json"), |meta| {
            meta["on_stage"] = serde_json::json!(skills);
            meta["gates"] = rounds
                .map(|rounds| serde_json::json!({"rounds": rounds}))
                .into();
        });
        Self {
            generation: launch::publish(&dir),
            env,
            dir,
        }
    }
    fn command(&self, kind: &str) -> Command {
        let mut command = self
            .env
            .niles(&self.env.root, &["agent", "status", kind, "ready"]);
        command
            .env("NILES_AGENT_DIR", &self.dir)
            .env("NILES_AGENT_GENERATION", &self.generation)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
    fn succeeds(&self, kind: &str) -> String {
        let output = self.command(kind).output().unwrap();
        assert_command_success(kind, &output);
        stdout_of(&output)
    }
    fn fails(&self, kind: &str, cause: &str) {
        assert_failure_contains(kind, &self.command(kind).output().unwrap(), cause);
    }
    fn report(&self) {
        atomic_write(
            self.dir.join(&self.generation).join("report.md"),
            "deliverable",
        )
        .unwrap();
    }
}
#[test]
fn configured_rounds_require_stage_and_reset_after_dispatch_or_done() {
    for limit in [1, 2] {
        let worker = Worker::new(Some(limit), &["reviewer"]);
        worker.fails("stage", "missing report");
        assert!(!worker.dir.join("gates.json").exists());
        worker.report();
        worker.fails("done", "stage first");
        for _ in 0..limit {
            let text = worker.succeeds("stage");
            assert!(text.contains(&format!(
                    "on_stage_skill: reviewer (global {})",
                    worker
                        .env
                        .home
                        .join(".niles/skills/reviewer/SKILL.md")
                        .display()
                )));
            assert!(!text.contains("---"));
            assert!(text.contains("report `done`"));
        }
        worker.fails("stage", "round limit");
        let mut log = fs::OpenOptions::new()
            .append(true)
            .open(worker.dir.join("status.log"))
            .unwrap();
        writeln!(log, "working: follow-up dispatch started").unwrap();
        worker.fails("done", "stage first");
        worker.succeeds("stage");
        worker.succeeds("done");
        worker.fails("done", "stage first");
        worker.succeeds("stage");
        let log = fs::read_to_string(worker.dir.join("status.log")).unwrap();
        assert!(log.contains("stage: ready; gates: none; report:"));
        assert!(!log.contains("on_stage_skill:"));
    }
}

#[test]
fn unconfigured_done_creates_no_lock_and_stage_is_rejected() {
    let worker = Worker::new(None, &[]);
    worker.report();
    worker.fails("stage", "no stage configuration");
    worker.succeeds("done");
    assert!(!worker.dir.join("stage.lock").exists());
}

#[test]
fn postwork_only_defaults_to_one_round_and_other_statuses_are_ungated() {
    let worker = Worker::new(None, &["reviewer"]);
    for kind in ["blocked", "failed", "needs-decision", "working"] {
        worker.succeeds(kind);
    }
    worker.report();
    worker.succeeds("stage");
    worker.fails("stage", "round limit 1");
}

#[test]
fn racing_stages_complete_exactly_one_round() {
    let names = vec!["postwork"; 256];
    let worker = Worker::new(Some(1), &names);
    write_skill(
        &worker.env.root.join(".niles"),
        "postwork",
        "Use when done",
        "body",
    );
    worker.report();
    let children: Vec<_> = (0..8)
        .map(|_| worker.command("stage").spawn().unwrap())
        .collect();
    let outputs: Vec<_> = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    assert_eq!(outputs.iter().filter(|out| out.status.success()).count(), 1);
    for output in outputs.iter().filter(|out| !out.status.success()) {
        assert!(stderr_of(output).contains("round limit 1"));
    }
    let rounds = read_json(worker.dir.join("gates.json"));
    assert_eq!(rounds.as_array().unwrap().len(), 1);
}

#[test]
fn persisted_round_without_status_is_counted_and_reset_by_done() {
    let worker = Worker::new(Some(1), &["reviewer"]);
    worker.report();
    worker.succeeds("stage");
    atomic_write(worker.dir.join("status.log"), "done: partial").unwrap();
    worker.succeeds("working");
    worker.fails("stage", "round limit");
    worker.succeeds("done");
    worker.succeeds("stage");
}

#[test]
fn metadata_rounds_are_parsed_and_metadata_errors_do_not_disable_staging() {
    let worker = Worker::new(Some(1), &["reviewer"]);
    worker.report();
    let path = worker.dir.join("meta.json");
    let original = fs::read(&path).unwrap();
    let identity = "incomplete worker launch identity";
    for (field, error) in [
        ("generation", identity),
        ("phase", identity),
        ("execution", "lacks resolved execution"),
    ] {
        edit_json(&path, |meta| {
            *meta.get_mut(field).unwrap() = serde_json::Value::Null
        });
        worker.fails("done", error);
        atomic_write(&path, &original).unwrap();
    }
    for value in [0, 11] {
        edit_json(&path, |meta| {
            *meta.pointer_mut("/gates/rounds").unwrap() = value.into();
        });
        worker.fails("stage", "gates.rounds must be 1..=10");
        worker.fails("done", "gates.rounds must be 1..=10");
    }
    atomic_write(&path, "invalid json").unwrap();
    worker.fails("done", "meta.json");
    fs::remove_file(path).unwrap();
    worker.fails("done", "generation changed");
    assert!(!worker.dir.join("stage.lock").exists());
    assert_eq!(fs::read(worker.dir.join("status.log")).unwrap(), b"");
}

#[test]
fn unresolved_stage_skills_leave_no_round() {
    let worker = Worker::new(Some(2), &["postwork", "otherpost"]);
    worker.report();
    assert!(!worker.command("stage").output().unwrap().status.success());
    assert!(!worker.dir.join("gates.json").exists());
    assert_eq!(fs::read(worker.dir.join("status.log")).unwrap(), b"");
}

#[test]
fn spawn_snapshots_stage_skills_and_gate_provenance() {
    let env = TestEnv::with_manifest("niles-stage-spawn", "claude");
    let manifest = state_dir(&env.root).join("manifest.yaml");
    let text = edit_manifest(&env.root, |text| {
        text.replace(
        "worker: {}",
        "worker:\n  on_stage: [reviewer]\n  gates: {rounds: 2, post: [{name: check, timeout: 1500ms, run: [printf, \"literal; $(false)\"]}]}",
    )
    });
    let output = env.spawn("worker", &["job", "task"]);
    assert_command_success("spawn", &output);
    let provenance: Vec<_> = stdout_of(&output)
        .lines()
        .filter(|line| line.starts_with("on_stage_skill:"))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        provenance,
        [format!(
            "on_stage_skill: reviewer (global {})",
            env.home.join(".niles/skills/reviewer/SKILL.md").display()
        )]
    );
    assert!(stdout_of(&output).contains("gate: check run [\"printf\",\"literal; $(false)\"]"));
    let dir = state_dir(&env.root).join("worker/job");
    let meta = read_json(dir.join("meta.json"));
    assert_fields(
        &meta,
        serde_json::json!({
            "/on_stage":["reviewer"], "/gates/rounds":2,
            "/gates/post/0/timeout":{"secs":1,"nanos":500_000_000},
            "/gates/post/0/run":["printf", "literal; $(false)"],
        }),
    );
    atomic_write(&manifest, text).unwrap();
    let command = env.niles(&env.root, &["agent", "status", "stage", "ready"]);
    assert_success_contains(
        "stage",
        &launch::submit_report(command, &dir, "ready"),
        "check pass",
    );
    assert_eq!(
        fs::read_to_string(dir.join("gate-1-check.log")).unwrap(),
        "literal; $(false)"
    );
}

#[path = "stage/gates.rs"]
mod gates;
