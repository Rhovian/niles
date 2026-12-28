use super::*;

impl Repo {
    pub(super) fn preview_token(&self, id: &str) -> String {
        let output = self.run(&["checkouts", "dispose", id]);
        assert_success_contains("preview", &output, "would remove");
        stdout_of(&output)
            .split_once("--apply ")
            .unwrap()
            .1
            .trim()
            .to_owned()
    }
}

#[test]
fn disposal_requires_the_previewed_checkout_and_never_follows_links() {
    let repo = Repo::new("niles-dispose");
    repo.spawn("keeper", true);
    assert_command_success("close", &repo.run(&["close", "keeper"]));
    let incomplete = format!("retained-{}", uuid::Uuid::nil());
    fs::create_dir(repo.retired().join(&incomplete)).unwrap();
    let list = repo.run(&["checkouts", "list"]);
    assert_command_success("inventory", &list);
    let rows = stdout_of(&list);
    let (invalid, valid) = rows.trim_end().split_once('\n').unwrap();
    let rejected: serde_json::Value = serde_json::from_str(invalid).unwrap();
    assert_fields(
        &rejected,
        serde_json::json!({
            "/action": "ineligible", "/entry": incomplete,
            "/reason": format!("incomplete retained checkout {}", uuid::Uuid::nil())
        }),
    );
    let item: serde_json::Value = serde_json::from_str(valid).unwrap();
    let id = json_field(&item, "/id").as_str().unwrap();
    let path = Path::new(json_field(&item, "/path").as_str().unwrap());
    let files = path.join("files");
    let file = files.join("file");
    let origin = path.join("origin");
    let bytes: u64 = [&origin, &file]
        .iter()
        .map(|p| p.metadata().unwrap().len())
        .sum();
    assert_fields(
        &item,
        serde_json::json!({
            "/branch": "fix/x", "/bytes": bytes,
            "/commit": git(&repo.workspace, &["rev-parse", "HEAD"]).trim()
        }),
    );
    assert!(json_field(&item, "/age_seconds").as_u64().is_some());
    let preview = || repo.run(&["checkouts", "dispose", id]);
    let apply = |value| repo.run(&["checkouts", "dispose", id, "--apply", value]);
    let first = repo.preview_token(id);
    let slot = state_dir(&repo.workspace).join("worker/unknown");
    fs::create_dir(&slot).unwrap();
    assert_failure_contains(
        "missing metadata",
        &apply(&first),
        "missing metadata for unknown",
    );
    fs::remove_dir(&slot).unwrap();
    let worker = repo
        .command(&["checkouts", "dispose", id, "--apply", &first])
        .env("NILES_AGENT_DIR", &slot)
        .output()
        .unwrap();
    assert_failure_contains("worker disposal", &worker, "operator shell");
    let shared = repo
        .spawn_command("reader", &["--tree", files.to_str().unwrap(), "read"])
        .output()
        .unwrap();
    assert_command_success("reader", &shared);
    assert_failure_contains("shared checkout", &apply(&first), "in use by reader");
    assert_command_success("close reader", &repo.run(&["close", "reader"]));
    atomic_write(&file, "edit\n").unwrap();
    assert_failure_contains("stale preview", &apply(&first), "preview again");
    assert_eq!(fs::read_to_string(&file).unwrap(), "edit\n");
    let original = fs::read(&origin).unwrap();
    edit_json(&origin, |record| {
        *record.get_mut("workspace").unwrap() = "/foreign".into()
    });
    assert_failure_contains("foreign origin", &preview(), "identity changed");
    atomic_write(&origin, original).unwrap();
    let saved = repo.env.root.join("saved");
    for target in [&files, &origin, path, path.parent().unwrap()] {
        fs::rename(target, &saved).unwrap();
        symlink(&saved, target).unwrap();
        let refusal = preview();
        assert!(!refusal.status.success(), "accepted symlink {target:?}");
        if target == path.parent().unwrap() {
            assert!(stderr_of(&refusal).contains("symlinked storage"));
        }
        fs::remove_file(target).unwrap();
        fs::rename(&saved, target).unwrap();
    }
    fs::rename(&files, &saved).unwrap();
    fs::create_dir(&files).unwrap();
    assert_failure_contains("substitution", &preview(), "identity changed");
    fs::remove_dir(&files).unwrap();
    fs::rename(&saved, &files).unwrap();
    fs::hard_link(&file, files.join("artifact")).unwrap();
    symlink(&repo.workspace, files.join("outside")).unwrap();
    let token = repo.preview_token(id);
    assert_success_contains("apply", &apply(&token), "disposed");
    assert!(!path.exists());
    assert_eq!(
        fs::read_to_string(repo.workspace.join("file")).unwrap(),
        "base\n"
    );
}
