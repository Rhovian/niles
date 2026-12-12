use super::*;
use crate::agents::ModelCatalogue;
use crate::workspace_manifest::Tier;
use crate::{test_support, workspace_manifest};
use columns::{Column, Columns, Pick};
use form::{Decision, Screen};
use ratatui::crossterm::event::KeyCode;

fn config() -> ModelCatalogue {
    ModelCatalogue::fixture()
}

fn columns(value: &str) -> Columns {
    Columns::new(&columns::families(&config()), Some(value)).unwrap()
}

fn keys(form: &mut Form, keys: impl IntoIterator<Item = KeyCode>) {
    for key in keys {
        form.key(key).unwrap();
    }
}

fn choose(form: &mut Form, value: &str) {
    let picker = match &mut form.screen {
        Screen::Editing { columns, .. } => Some(columns),
        Screen::Tiers | Screen::Entry { .. } | Screen::Review => None,
    }
    .expect("edit screen");
    **picker = columns(value);
    keys(form, [KeyCode::Enter; 3]);
}

fn render(form: &Form) -> String {
    let theme = Theme::parse(None).unwrap();
    test_support::render(140, 24, |frame| draw::form(frame, form, &theme, "/project"))
}

fn form() -> Form {
    Form::new(Some(test_support::manifest()), &config()).unwrap()
}

fn entry(form: &mut Form) {
    form.selection
        .prefer(|row| matches!(row, form::EditRow::Entry));
    keys(form, [KeyCode::Right]);
}

#[test]
fn current_value_back_navigation_and_effort_completion() {
    for (value, enters) in [
        ("codex:gpt-6.2-sol:ultra", 2),
        ("claude:opus:high", 2),
        ("claude:claude-haiku-4-5-20251001", 1),
    ] {
        let mut picker = columns(value);
        for back in [KeyCode::Left, KeyCode::Esc] {
            picker.key(KeyCode::Right).unwrap();
            assert_eq!(picker.column, Column::Model);
            if enters == 2 {
                picker.key(KeyCode::Enter).unwrap();
                assert_eq!(picker.column, Column::Effort);
                picker.key(back).unwrap();
                assert_eq!(picker.column, Column::Model);
            }
            picker.key(back).unwrap();
            assert_eq!(picker.column, Column::Family);
            assert!(matches!(picker.key(back).unwrap(), Pick::Cancelled));
        }
        for _ in 0..enters {
            assert!(matches!(picker.key(KeyCode::Enter).unwrap(), Pick::Pending));
        }
        assert!(
            matches!(picker.key(KeyCode::Enter).unwrap(), Pick::Selected(selected) if selected == value)
        );
    }
}

#[test]
fn menu_uses_catalogue_and_requires_explicit_choices() {
    assert!(Columns::new(&[], None).is_err());
    let mut picker = columns("codex:gpt-5.4:high");
    let models = picker.models.as_ref().unwrap();
    assert!(!models.iter().flatten().any(|model| model.name == "gpt-5.4"));
    assert!(models.current().is_none());
    picker.key(KeyCode::Enter).unwrap();
    for key in [KeyCode::Down, KeyCode::Up] {
        for _ in 0..100 {
            picker.key(key).unwrap();
        }
        let models = picker.models.as_ref().unwrap();
        let edge = if key == KeyCode::Down {
            models.iter().last()
        } else {
            models.iter().next()
        };
        assert_eq!(
            models.current().as_ref().map(|m| &m.name),
            edge.unwrap().as_ref().map(|m| &m.name)
        );
    }
    let catalogue = config().with_error("pi");
    let mut families = columns::families(&catalogue);
    families
        .iter_mut()
        .find(|family| family.name == "claude")
        .unwrap()
        .models
        .clear();
    for value in ["pi:tencent/hy3:low", "claude:sonnet:high"] {
        let mut picker = Columns::new(&families, Some(value)).unwrap();
        assert!(matches!(picker.key(KeyCode::Enter).unwrap(), Pick::Pending));
        assert_eq!(picker.column, Column::Family);
    }
    let mut form = Form::new(Some(test_support::manifest()), &catalogue).unwrap();
    form.screen = Screen::Editing {
        tier: Tier::Standard,
        append: false,
        columns: Box::new(Columns::new(&families, Some("pi:tencent/hy3:low")).unwrap()),
    };
    assert!(render(&form).contains("fixture failure"));
    let catalogue = ModelCatalogue::partial_fixture();
    let mixed = columns::families(&catalogue);
    let mut picker = Columns::new(&mixed, Some("pi:plain:off")).unwrap();
    picker.key(KeyCode::Enter).unwrap();
    assert_eq!(picker.column, Column::Model);
    assert_eq!(picker.efforts.unwrap().current().as_deref(), Some("off"));
}

#[test]
fn editing_primary_renders_hints_preserves_other_rows_and_can_be_restored() {
    let mut form = form();
    assert!(!render(&form).contains("s save"));
    assert!(render(&form).contains("c continue"));
    assert!(matches!(
        form.key(KeyCode::Char('c')).unwrap(),
        Some(Decision::Keep)
    ));
    keys(&mut form, [KeyCode::Char('s'), KeyCode::Right]);
    if let Screen::Editing { columns, .. } = &mut form.screen {
        columns.families.current_mut().as_mut().unwrap().installed = false;
    }
    let text = render(&form);
    assert!(text.contains("codex (not installed)") && text.contains("low medium high xhigh max"));
    assert!(!text.contains("cli default"));
    keys(&mut form, [KeyCode::Esc]);
    assert_eq!(Some(form.draft().unwrap()), form.original);
    keys(&mut form, [KeyCode::Right]);
    choose(&mut form, "codex:gpt-6.1-sol:low");
    let mut expected = form.original.as_ref().unwrap().tiers.clone();
    expected.standard.primary = "codex:gpt-6.1-sol:low".into();
    assert_eq!(form.draft().unwrap().tiers, expected);
    assert!(render(&form).contains("s save"));
    assert!(form.key(KeyCode::Char('c')).unwrap().is_none());
    keys(&mut form, [KeyCode::Right]);
    choose(&mut form, "codex:gpt-6.1-sol:medium");
    assert!(!form.can_save());
    keys(&mut form, [KeyCode::Char('s')]);
    assert!(matches!(form.screen, Screen::Tiers));
}

#[test]
fn setup_requires_standard_and_entry_and_keeps_optional_tiers_if_chosen() {
    let mut setup = Form::new(None, &config()).unwrap();
    assert!(setup.rows().all(|(_, value, _)| value.is_none()));
    assert_eq!(
        SetupTiers::key(&mut setup, KeyCode::Esc).unwrap(),
        Some(SetupAction::Back)
    );
    keys(&mut setup, [KeyCode::Char('c'), KeyCode::Enter]);
    assert!(setup.error.contains("standard"));
    keys(
        &mut setup,
        [
            KeyCode::Right,
            KeyCode::Enter, // No family
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Enter, // No model
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Enter, // No effort
        ],
    );
    assert!(
        matches!(&setup.screen, Screen::Editing { columns, .. } if columns.column == Column::Effort)
    );
    keys(&mut setup, [KeyCode::Down, KeyCode::Enter]);
    keys(&mut setup, [KeyCode::Enter]);
    assert!(setup.error.contains("entry_agent"));
    entry(&mut setup);
    keys(&mut setup, [KeyCode::Enter]);
    assert!(setup.entry_agent.is_none());
    keys(&mut setup, [KeyCode::Down, KeyCode::Enter]);
    assert_eq!(
        SetupTiers::key(&mut setup, KeyCode::Enter).unwrap(),
        Some(SetupAction::Next)
    );
    assert_eq!(setup.bindings().unwrap().0.iter().count(), 1);

    setup.select_agent(Tier::Economy, 0).unwrap();
    keys(&mut setup, [KeyCode::Right]);
    choose(&mut setup, "claude:claude-haiku-4-5-20251001");
    let manifest = SetupTiers(setup).draft("lead".parse().unwrap()).unwrap();
    assert_eq!(manifest.tiers.iter().count(), 2);
    assert_eq!(
        manifest.tiers.tier(Tier::Economy).unwrap().primary,
        "claude:claude-haiku-4-5-20251001"
    );
}

#[test]
fn secondary_edit_reorder_boundaries_and_removal_preserve_primary() {
    let mut form = form();
    let original = form.draft().unwrap().clone();
    keys(&mut form, [KeyCode::Char('a')]);
    choose(&mut form, "claude:fable:medium");
    let last = form.draft().unwrap().tiers.standard.secondaries.len();
    form.select_agent(Tier::Standard, last).unwrap();
    keys(&mut form, [KeyCode::Right]);
    choose(&mut form, "claude:fable:high");
    assert_eq!(render(&form).matches("changed").count(), 1);
    let before = form.draft().unwrap().tiers.standard.secondaries.clone();
    assert_eq!(before.last().unwrap(), "claude:fable:high");
    keys(&mut form, [KeyCode::Char(']')]);
    assert_eq!(form.draft().unwrap().tiers.standard.secondaries, before);
    keys(&mut form, [KeyCode::Char('[')]);
    assert_ne!(form.draft().unwrap().tiers.standard.secondaries, before);
    keys(&mut form, [KeyCode::Char(']')]);
    assert_eq!(form.draft().unwrap().tiers.standard.secondaries, before);
    while !form.draft().unwrap().tiers.standard.secondaries.is_empty() {
        form.select_agent(Tier::Standard, 1).unwrap();
        let before = form.draft().unwrap().tiers.standard.secondaries.clone();
        keys(&mut form, [KeyCode::Char('[')]);
        assert_eq!(form.draft().unwrap().tiers.standard.secondaries, before);
        keys(&mut form, [KeyCode::Char('d')]);
    }
    keys(&mut form, [KeyCode::Char('d')]);
    assert_eq!(
        form.draft().unwrap().tiers.standard.primary,
        original.tiers.standard.primary
    );
    assert_eq!(
        form.draft().unwrap().tiers.frontier,
        original.tiers.frontier
    );
    assert_eq!(form.draft().unwrap().entry_agent, original.entry_agent);
    workspace_manifest::check(&form.draft().unwrap()).unwrap();
}

#[test]
fn duplicate_primary_and_secondary_are_refused() {
    let manifest = test_support::manifest();
    let secondary = manifest.tiers.standard.secondaries.first().unwrap().clone();
    let mut form = Form::new(Some(manifest), &config()).unwrap();
    for (key, value) in [
        (KeyCode::Char('a'), "codex:gpt-6.1-sol:medium"),
        (KeyCode::Right, secondary.as_str()),
    ] {
        keys(&mut form, [key]);
        choose(&mut form, value);
        assert_eq!(Some(form.draft().unwrap()), form.original);
        assert!(render(&form).contains("Duplicate agent"));
    }
}

#[test]
fn absent_tier_can_be_added_and_removed_entry_requires_explicit_choice() {
    let mut manifest = test_support::manifest();
    manifest.tiers.frontier = None;
    manifest.entry_agent = manifest.tiers.standard.primary.clone();
    let mut form = Form::new(Some(manifest), &config()).unwrap();
    assert!(render(&form).contains("(absent"));
    form.select_agent(Tier::Frontier, 0).unwrap();
    keys(&mut form, [KeyCode::Right]);
    choose(&mut form, "claude:fable:high");
    assert!(
        form.draft()
            .unwrap()
            .tiers
            .frontier
            .as_ref()
            .unwrap()
            .secondaries
            .is_empty()
    );
    form.select_agent(Tier::Standard, 0).unwrap();
    keys(&mut form, [KeyCode::Right]);
    choose(&mut form, "codex:gpt-6.1-sol:low");
    assert!(render(&form).contains("Entry agent is no longer listed"));
    keys(&mut form, [KeyCode::Char('s')]);
    assert!(matches!(form.screen, Screen::Tiers));
    assert!(form.error.contains("invalid entry_agent"));
    entry(&mut form);
    if let Screen::Entry { choices } = &mut form.screen {
        choices.prefer(|value| value.as_deref() == Some("claude:fable:high"));
    }
    keys(&mut form, [KeyCode::Enter, KeyCode::Char('s')]);
    assert_eq!(form.draft().unwrap().entry_agent, "claude:fable:high");
    assert!(matches!(form.screen, Screen::Review));
}

#[test]
fn repairing_a_legacy_primary_reviews_the_matching_entry_replacement() {
    let catalogue = config();
    let mut original = test_support::manifest();
    original.entry_agent = "codex".to_owned();
    original.tiers.standard.primary = original.entry_agent.clone();
    let mut form = Form::new(Some(original), &catalogue).unwrap();
    form.enable_repair(&catalogue).unwrap();
    let shown = render(&form);
    assert!(shown.contains("tiers.standard.primary") && shown.contains("missing model"));
    assert!(!shown.contains("c continue"));
    keys(
        &mut form,
        [
            KeyCode::Right,
            KeyCode::Enter,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Char('s'),
        ],
    );
    assert!(matches!(form.screen, Screen::Review));
    let shown = render(&form);
    let draft = form.draft().unwrap();
    assert!(shown.contains("entry_agent") && shown.contains("BEFORE") && shown.contains("AFTER"));
    assert_eq!(shown.matches(&draft.entry_agent).count(), 2);
    assert_eq!(draft.entry_agent, draft.tiers.standard.primary);
    assert!(matches!(
        form.key(KeyCode::Enter).unwrap(),
        Some(Decision::Save)
    ));
}
