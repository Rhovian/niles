use super::*;
use crate::skills;
use crate::store::{atomic_write, parse_yaml};
use crate::test_support;
use std::fs;
use std::os::unix::fs::MetadataExt;

#[test]
fn reviewed_batch_writes_a_shared_setup_once_and_skips_a_changed_setup() {
    let first = test_support::temp_dir("replace-shared-first");
    let second = test_support::temp_dir("replace-shared-second");
    let other = test_support::temp_dir("replace-conflict");
    let name = format!("batch-{}", uuid::Uuid::new_v4());
    let shared = skills::global_dir()
        .unwrap()
        .join(format!("setups/{name}.yaml"));
    let local = other.join(format!(".niles/setups/{name}.yaml"));
    let source: ModelId = "pi:openai/saved".parse().unwrap();
    let target: ModelId = "pi:openrouter/selected:variant".parse().unwrap();
    let body = "entry: lead
entry_agent: pi:openai/saved:high
tiers:
  standard:
    primary: pi:openai/saved:high
    secondaries: [pi:openai/saved:low, claude:haiku:high, pi:openai/saved:low]
  frontier:
    primary: claude:haiku:high
    secondaries: [pi:openai/saved:high]
checkin: 15m
";
    for path in [&shared, &local] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        atomic_write(path, body).unwrap();
    }
    let selection = name.parse().unwrap();
    let projects = || {
        [("first", &first), ("second", &second), ("other", &other)]
            .into_iter()
            .map(|(name, root)| Project {
                name: name.to_owned(),
                root: root.as_str().into(),
            })
            .collect()
    };
    let efforts = BTreeMap::from([
        (Some("high".into()), Some("high".into())),
        (Some("low".into()), Some("medium".into())),
    ]);
    let before = fs::metadata(&shared).unwrap().ino();
    let batch = Batch::load(projects(), Some(&selection));
    assert_eq!(batch.efforts(&source), efforts.keys().cloned().collect());
    let preview = batch.preview(&source, &target, &efforts);
    let rows = preview.rows().collect::<Vec<_>>();
    assert_eq!(rows.len(), 10);
    for field in [
        "entry_agent",
        "tiers.standard.secondaries[0]",
        "tiers.standard.secondaries[2]",
    ] {
        assert!(
            rows.iter()
                .any(|row| row.contains("first, second") && row.contains(field))
        );
    }
    drop(preview);
    assert_eq!(fs::metadata(&shared).unwrap().ino(), before);
    assert_eq!(fs::read_to_string(&local).unwrap(), body);

    let preview = Batch::load(projects(), Some(&selection)).preview(&source, &target, &efforts);
    let edited = body.replace("checkin: 15m", "checkin: 20m");
    atomic_write(&local, &edited).unwrap();
    let results = preview.apply();
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        results
            .iter()
            .any(|row| row.starts_with("Applied first, second") && row.contains("(5 fields)"))
    );
    assert!(
        results
            .iter()
            .any(|row| row.starts_with("Skipped other") && row.contains("changed since preview"))
    );
    assert_eq!(fs::read_to_string(&local).unwrap(), edited);
    let saved: WorkspaceManifest = parse_yaml(&fs::read_to_string(&shared).unwrap()).unwrap();
    assert_eq!(saved.entry_agent, "pi:openrouter/selected:variant:high");
    assert_eq!(saved.tiers.standard.primary, saved.entry_agent);
    assert_eq!(
        saved.tiers.standard.secondaries,
        [
            "pi:openrouter/selected:variant:medium",
            "claude:haiku:high",
            "pi:openrouter/selected:variant:medium"
        ]
    );
    assert_eq!(saved.checkin.as_deref(), Some("15m"));
    let invalid_entry = body.replace(
        "entry_agent: pi:openai/saved:high",
        "entry_agent: pi:openai/absent:high",
    );
    atomic_write(&local, &invalid_entry).unwrap();
    let results = Batch::load(projects(), Some(&selection))
        .preview(&source, &target, &efforts)
        .apply();
    assert!(
        results
            .iter()
            .any(|row| row.starts_with("Skipped other") && row.contains("invalid entry_agent"))
    );
    assert_eq!(fs::read_to_string(&local).unwrap(), invalid_entry);
    fs::remove_file(shared).unwrap();
}
