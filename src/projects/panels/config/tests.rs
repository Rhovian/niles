use super::*;
use crate::store::{atomic_write, paths};
use crate::test_support::{
    self, default_manifest as workspace_manifest, manifest_body, temp_test_path,
};
use crate::workspace_manifest as manifest;
use camino::Utf8PathBuf;
use std::fs;

/// Each row as `key | value | from | note`, so a whole scope reads as one table.
fn table(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            Item::Section(name) => format!("[{name}]"),
            Item::Setting(setting) => {
                let note = match &setting.note {
                    Note::None => String::new(),
                    Note::Builtin(value) => format!("builtin: {value}"),
                    Note::Invalid(reason) => format!("✗ {reason}"),
                };
                let row = [&setting.key, &setting.value, setting.from, &note];
                row.map(|cell| cell.to_string()).join(" | ")
            }
            Item::Broken(reason) => format!("✗ {reason}"),
        })
        .collect()
}

/// Invalid reasons name the value and the rule; the expected row is that reason's start.
fn assert_rows(items: &[Item], expected: &[&str]) {
    let actual = table(items);
    assert_eq!(actual.len(), expected.len(), "{actual:#?}");
    for (actual, expected) in actual.iter().zip(expected) {
        assert!(
            actual.starts_with(expected),
            "{actual:?} is not {expected:?}"
        );
    }
}

#[test]
fn global_rows_show_builtin_overridden_and_invalid_config() {
    let dir = temp_test_path("config-global");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.yaml");
    let registry = [registry::Entry {
        name: ProjectName::parse("api").unwrap(),
        path: "/w/api".into(),
    }];
    assert_rows(
        &items::global(&path, &registry, ("tmux", "builtin")),
        &[
            "[config.yaml]",
            "backend | tmux | builtin | ",
            "theme | tokyo-night | builtin | ",
            "tmux.bindings | false | builtin | ",
            "herdr.sound | true | builtin | ",
            "herdr.toast | off | builtin | ",
            "herdr.theme | catppuccin | builtin | ",
            "herdr.sidebar | hidden | builtin | ",
            "herdr.pane_borders | off | builtin | ",
            "herdr.tab_bar | false | builtin | ",
            "[registry]",
            "api | /w/api | registry | ",
            "Replace models… |  | manifest",
        ],
    );
    atomic_write(
        &path,
        "backend: herdr\ntheme: nord\ntmux: {bindings: false}\n",
    )
    .unwrap();
    let items = items::global(&path, &[], ("tmux", "NILES_BACKEND"));
    let prefs = items.iter().filter_map(|item| match item.edit() {
        Some(Edit::Step(step @ Step::Herdr(..))) => Some(step),
        _ => None,
    });
    for (step, value) in prefs.zip(["false", "system", "nord", "compact", "always", "true"]) {
        assert!(step.options().contains(&value));
        step.save(value).unwrap();
    }
    let items = items::global(&path, &[], ("tmux", "NILES_BACKEND"));
    assert_rows(
        &items,
        &[
            "[config.yaml]",
            "backend | tmux | NILES_BACKEND | builtin: tmux",
            "theme | nord | config.yaml | builtin: tokyo-night",
            "tmux.bindings | false | config.yaml | builtin: false",
            "herdr.sound | false | config.yaml | builtin: true",
            "herdr.toast | system | config.yaml | builtin: off",
            "herdr.theme | nord | config.yaml | builtin: catppuccin",
            "herdr.sidebar | compact | config.yaml | builtin: hidden",
            "herdr.pane_borders | always | config.yaml | builtin: off",
            "herdr.tab_bar | true | config.yaml | builtin: false",
            "[registry]",
        ],
    );
    assert!(items.get(1).unwrap().edit().is_none());
    atomic_write(&path, "theme: nord\nbogus: 1\n").unwrap();
    let items = items::global(&path, &[], ("tmux", "builtin"));
    assert_rows(&items, &["[config.yaml]", "✗ ", "[registry]"]);
    assert!(table(&items).iter().any(|row| row.contains("bogus")));
    assert!(items.iter().all(|item| item.edit().is_none()));
    fs::remove_dir_all(dir).unwrap();
}

fn project(label: &str, manifest: Option<&str>) -> Utf8PathBuf {
    let root = temp_test_path(label);
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(paths::project_dir(&root).unwrap()).unwrap();
    if let Some(manifest) = manifest {
        atomic_write(workspace_manifest::manifest_path(&root).unwrap(), manifest).unwrap();
    }
    root
}

#[test]
fn project_rows_show_tiers_and_standard_primary_is_editable() {
    let root = project("config-project-tiers", Some(manifest_body()));
    let items = items::project(&root, &ModelCatalogue::fixture().with_error("pi"));
    let rows = table(&items);
    assert!(rows.iter().any(|row| row == "[tiers.standard]"));
    assert!(
        rows.iter()
            .any(|row| row.contains("pi model catalogue: fixture failure"))
    );
    assert!(rows.iter().any(|row| row == "[watch]"));
    assert!(rows.iter().any(|row| row.contains("codex:gpt-6.2-sol")));
    assert!(
        rows.iter()
            .any(|row| row.starts_with("model | gpt-6.1-sol"))
    );
    assert_eq!(
        items.iter().find_map(Item::edit),
        Some(&Edit::Tier {
            root: root.clone(),
            tier: Tier::Standard
        })
    );
    test_support::remove_workspace(&root).unwrap();
}

#[test]
fn missing_manifest_is_shown_without_hiding_models() {
    let root = project("config-missing", None);
    let items = items::project(&root, &ModelCatalogue::partial_fixture());
    let rows = table(&items);
    assert!(rows.iter().any(|row| row.starts_with("pi:plain |")));
    assert!(rows.iter().any(|row| row.contains("fixture failure")));
    assert_eq!(rows.first().unwrap(), "[manifest]");
    assert_eq!(rows.get(1).unwrap(), "✗ global manifest.yaml");
    assert!(rows.iter().any(|row| row == "[models]"));
    assert_eq!(
        items.iter().filter_map(Item::edit).collect::<Vec<_>>(),
        [&Edit::ReplaceModels]
    );
    test_support::remove_workspace(&root).unwrap();
}

#[test]
fn saving_a_skill_and_checkin_keeps_the_other_fields() {
    let text = format!("{}checkin: 300s\nrecheck: backoff\n", manifest_body());
    let root = project("config-save", Some(&text));
    let before = workspace_manifest::load(&root).unwrap().unwrap();
    save_manifest(&root, |manifest| {
        manifest.tiers.standard.primary = "codex:gpt-5.5:high".into();
    })
    .unwrap();
    let rows = items::project(&root, &ModelCatalogue::fixture());
    let (setting, step) = rows
        .iter()
        .find_map(|item| match item {
            Item::Setting(setting) if setting.key == "checkin" => match &setting.edit {
                Some(Edit::Step(step)) => Some((setting, step)),
                Some(Edit::Registry | Edit::Tier { .. } | Edit::ReplaceModels) | None => None,
            },
            Item::Setting(_) | Item::Section(_) | Item::Broken(_) => None,
        })
        .expect("checkin step");
    step.save(cycle(&step.options(), &setting.value, false).unwrap())
        .unwrap();
    let after = workspace_manifest::load(&root).unwrap().unwrap();
    let mut before = before;
    before.tiers.standard.primary = "codex:gpt-5.5:high".into();
    assert_eq!(
        after,
        WorkspaceManifest {
            checkin: Some("off".to_owned()),
            ..before
        }
    );
    test_support::remove_workspace(&root).unwrap();
}

#[test]
fn stepping_theme_creates_sparse_config_and_preserves_registration_home() {
    let dir = temp_test_path("config-theme");
    let path = dir.join(".niles/config.yaml");
    let step = Step::Theme(path.clone());
    for settings in ["", "registration_home: /work/projects\n"] {
        if !settings.is_empty() {
            atomic_write(&path, settings).unwrap();
        }
        step.save(cycle(&step.options(), "tokyo-night", false).unwrap())
            .unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{settings}theme: solarized-dark\n")
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cycle_wraps_and_starts_at_an_end_when_unmatched() {
    let options = ["one", "two", "three"];
    assert_eq!(cycle(&options, "three", false).unwrap(), "one");
    assert_eq!(cycle(&options, "one", true).unwrap(), "three");
    assert_eq!(cycle(&options, "unknown", false).unwrap(), "one");
    assert_eq!(cycle(&options, "unknown", true).unwrap(), "three");
}

#[test]
fn explorer_project_scopes_read_and_save_their_own_default_after_a_named_load() {
    let first = project(
        "config-setup-first",
        Some(&format!("{}checkin: 2m\n", manifest_body())),
    );
    let second = project(
        "config-setup-second",
        Some(&format!("{}checkin: 5m\n", manifest_body())),
    );
    let named = first.join(".niles/setups/tdd.yaml");
    fs::create_dir_all(named.parent().unwrap()).unwrap();
    let named_body = format!("{}checkin: 15m\n", manifest_body());
    atomic_write(&named, &named_body).unwrap();
    let selection = "workspace:tdd".parse().unwrap();
    let selected = manifest::load(&first, Some(&selection)).unwrap().unwrap();
    assert_eq!(selected.checkin.as_deref(), Some("15m"));
    for (root, cadence) in [(&first, "2m"), (&second, "5m")] {
        let rows = table(&items::project(root, &ModelCatalogue::fixture()));
        assert!(
            rows.iter()
                .any(|row| row.starts_with(&format!("checkin | {cadence} |"))),
            "{rows:?}"
        );
    }
    save_manifest(&first, |manifest| manifest.checkin = Some("10m".into())).unwrap();
    assert_eq!(fs::read_to_string(named).unwrap(), named_body);
    assert_eq!(
        workspace_manifest::load(&second)
            .unwrap()
            .unwrap()
            .checkin
            .as_deref(),
        Some("5m")
    );
    for root in [first, second] {
        test_support::remove_workspace(&root).unwrap();
    }
}

#[test]
fn config_tier_edit_saves_secondaries_and_entry_agent_on_the_latest_manifest() {
    let root = project("config-picker-save", Some(manifest_body()));
    let before = load_manifest(&root).unwrap();
    let mut draft = before.clone();
    draft
        .tiers
        .standard
        .secondaries
        .push("claude:fable:medium".into());
    draft.entry_agent = "claude:fable:medium".into();
    edit_tiers(&root, Tier::Standard, |received, _config, tier| {
        assert_eq!(received, before);
        assert_eq!(tier, Tier::Standard);
        manifest::check(&draft).unwrap();
        let mut concurrent = received;
        concurrent.checkin = Some("1h".into());
        workspace_manifest::save(&root, &concurrent).unwrap();
        Ok(picker::Choice::Save(Box::new(draft.clone())))
    })
    .unwrap();
    draft.checkin = Some("1h".into());
    assert_eq!(load_manifest(&root).unwrap(), draft);
    test_support::remove_workspace(&root).unwrap();
}
