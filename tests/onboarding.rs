#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test assertions")]
use crate::common::{atomic_write, json_field};
mod common;
#[path = "common/pty.rs"]
mod pty;
#[path = "onboarding/retry.rs"]
mod retry;
#[path = "onboarding/support.rs"]
mod support;
#[path = "onboarding/unattended.rs"]
mod unattended;
use common::register_project;
use std::fs;
use std::sync::LazyLock;
use support::{environment, manifest, terminal};
const DOWN: &[u8] = b"\x1b[B";
const EDIT_TIER: &[u8] = b"\x1b[C\x1b[B\r\x1b[B\r\x1b[B\r";
const ADD_SECONDARY: &[u8] = b"a\x1b[B\r\x1b[B\r\x1b[B\x1b[B\r";
const SKIP_OPTIONAL_TIERS: &[u8] = b"\x1b[B\x1b[B\x1b[B";
const CHOOSE_ENTRY: &[u8] = b"\x1b[C\x1b[B";
const ACCEPT_ENTRY_AND_TIERS: &[u8] = b"\r\r";

fn tier_keys(add_secondary: bool) -> Vec<u8> {
    let mut steps = vec![EDIT_TIER];
    if add_secondary {
        steps.extend([ADD_SECONDARY, DOWN]);
    }
    steps.extend([SKIP_OPTIONAL_TIERS, DOWN, CHOOSE_ENTRY]);
    if add_secondary {
        steps.push(DOWN);
    }
    steps.push(ACCEPT_ENTRY_AND_TIERS);
    steps.concat()
}

static CHOOSE_TIERS: LazyLock<Vec<u8>> = LazyLock::new(|| tier_keys(false));
static SOLO_SETUP: LazyLock<[(&str, &[u8]); 4]> = LazyLock::new(|| {
    [
        ("work?", b"\x1b[B\r"),
        ("TIERS", &CHOOSE_TIERS),
        ("Optional", b"\r"),
        ("Warning:", b"\r"),
    ]
});
static CUSTOM_URL: LazyLock<[(&str, &[u8]); 6]> = LazyLock::new(|| {
    [
        ("work?", b"\r"),
        ("lead's", b"\x1b[B\r"),
        ("URL", b"github.com/other/repository/skills/custom\r"),
        ("TIERS", &CHOOSE_TIERS),
        ("starter", b"\r"),
        ("Warning:", b"\r"),
    ]
});

#[test]
fn first_run_registration_confirms_and_can_cancel() {
    for (answer, registers) in [(b"n".as_slice(), false), (b"\x1b", false), (b"y", true)] {
        let env = environment();
        let (output, _) = terminal(
            &env,
            &[],
            &[
                ("directory:", b"\r"),
                ("]:", b"\r"),
                ("ASCII", b"home\r"),
                ("Register?", answer),
            ],
            |_| {},
        );
        assert!(output.status.success(), "{output:?}");
        let registry = env.home.join(".niles/projects");
        assert_eq!(registry.exists(), registers);
        if registers {
            assert_eq!(registry.join("home").read_link().unwrap(), env.home);
            assert!(env.tmux_log().contains(" start ;"));
        }
    }
}
#[test]
fn wizard_solo_requires_choices_and_handles_unavailable_catalogues() {
    let env = environment();
    for name in ["reviewer", "worker"] {
        fs::remove_dir_all(env.home.join(".niles/skills").join(name)).unwrap();
    }
    common::write_executable(&env.bin.join("claude"), "#!/bin/sh\nexit 1\n");
    common::write_executable(
        &env.bin.join("pi"),
        r#"#!/bin/sh
cat >/dev/null
printf '%s\n' '{"data":{"models":[]}}'
"#,
    );
    let (output, text) = terminal(&env, &["start"], &*SOLO_SETUP, |_| {});
    assert!(output.status.success(), "{output:?} {text}");
    let value: serde_json::Value =
        serde_saphyr::from_str(&fs::read_to_string(manifest(&env)).unwrap()).unwrap();
    assert_eq!(json_field(&value, "/entry"), "solo");
    assert_eq!(json_field(&value, "/tiers").as_object().unwrap().len(), 1);
    assert_eq!(
        json_field(&value, "/entry_agent"),
        "codex:gpt-6.2-sol:medium"
    );
    assert!(
        json_field(&value, "/tiers/standard/secondaries")
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        text.contains("(catalogue") && text.contains("error)"),
        "{text}"
    );
    assert!(text.contains("models)"), "{text}");
    assert!(!text.contains("lead's"));
    assert!(text.contains("docs/security.md"));
}
#[test]
fn missing_entry_fetch_failure_stops_before_manifest() {
    let env = environment();
    fs::remove_file(env.home.join(".niles/skills/solo/SKILL.md")).unwrap();
    let (output, _) = terminal(&env, &["start"], &*SOLO_SETUP, |_| {});
    assert!(!output.status.success());
    assert!(!manifest(&env).exists());
    let output = env.run(&unattended::args());
    common::assert_failure_contains("explicit setup fetch failure", &output, "unexpected import");
    assert!(!manifest(&env).exists());
}

#[test]
fn existing_registry_does_not_start_first_run_registration() {
    let env = environment();
    register_project(&env, "existing", &env.root);
    let (output, text) = terminal(&env, &[], &[], |_| {});
    assert!(output.status.success(), "{output:?}");
    assert!(!text.contains("register"));
}

#[test]
fn taken_registration_name_can_be_replaced_after_confirmation() {
    let env = environment();
    let registry = env.home.join(".niles/projects");
    let child = env.home.join("project");
    fs::create_dir(&child).unwrap();
    let (output, text) = terminal(
        &env,
        &[],
        &[
            ("directory:", b"project\r"),
            ("]:", b"taken\r"),
            ("Register?", b"y"),
            ("taken.", b"replacement\r"),
            ("Register?", b"y"),
        ],
        |step| {
            if step == 2 {
                register_project(&env, "taken", &env.root);
            }
        },
    );
    assert!(output.status.success(), "{output:?} {text}");
    let links = ["replacement", "taken"].map(|name| registry.join(name).read_link().unwrap());
    assert_eq!(links.each_ref(), [&child, &env.root]);
}

#[test]
fn lead_saves_secondary_edits_and_independent_entry_agent() {
    let env = environment();
    let (output, text) = terminal(
        &env,
        &["start"],
        &[
            ("work?", b"\r"),
            ("lead's", b"\r"),
            ("TIERS", &tier_keys(true)),
            ("Optional", b"\r"),
            ("Warning:", b"\r"),
        ],
        |_| {},
    );
    assert!(output.status.success(), "{output:?} {text}");
    let value: serde_json::Value =
        serde_saphyr::from_str(&fs::read_to_string(manifest(&env)).unwrap()).unwrap();
    assert_eq!(json_field(&value, "/entry"), "lead");
    assert_eq!(
        json_field(&value, "/tiers/standard/primary"),
        "codex:gpt-6.2-sol:medium"
    );
    assert_eq!(json_field(&value, "/entry_agent"), "codex:gpt-6.2-sol:high");
    assert_eq!(
        value
            .pointer("/tiers/standard/secondaries")
            .unwrap()
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        "codex:gpt-6.2-sol:high"
    );
}

#[test]
fn selected_starter_is_fetched_at_head_and_recorded_by_sha() {
    let env = environment();
    fs::remove_dir_all(env.home.join(".niles/skills/reviewer")).unwrap();
    support::import_fixture(
        &env,
        "reviewer",
        "---\nname: reviewer\ndescription: Reviews changes\n---\nReview the work.\n",
    );
    let (output, text) = terminal(
        &env,
        &["start"],
        &[
            ("work?", b"\x1b[B\r"),
            ("TIERS", &CHOOSE_TIERS),
            ("Optional", b"\x1b[B \r"),
            ("Warning:", b"\r"),
        ],
        |step| {
            if step == 3 {
                assert!(!env.home.join("git.log").exists());
            }
        },
    );
    assert!(output.status.success(), "{output:?} {text}");
    let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    assert_eq!(
        fs::read_to_string(env.home.join(".niles/skills/reviewer/SKILL.ref")).unwrap(),
        format!("github.com/Rhovian/niles/skills/reviewer@{sha}\n")
    );
    let log = fs::read_to_string(env.home.join("git.log")).unwrap();
    assert!(
        log.contains("ls-remote -- https://github.com/Rhovian/niles.git HEAD "),
        "{log}"
    );
    assert!(
        log.contains(&format!(
            "fetch --depth 1 --filter=blob:none -- https://github.com/Rhovian/niles.git {sha}"
        )),
        "{log}"
    );
    assert!(
        env.home
            .join(format!(
                ".niles/cache/skills/github.com/Rhovian/niles/{sha}/skills/reviewer/@skill/SKILL.md"
            ))
            .exists()
    );
}

#[test]
fn concurrent_manifest_is_kept() {
    let env = environment();
    let winner = common::setup_manifest_body();
    let (output, text) = terminal(&env, &["start"], &*SOLO_SETUP, |step| {
        if step == 3 {
            fs::create_dir_all(manifest(&env).parent().unwrap()).unwrap();
            atomic_write(manifest(&env), winner).unwrap();
        }
    });
    assert!(output.status.success(), "{output:?} {text}");
    assert_eq!(fs::read_to_string(manifest(&env)).unwrap(), winner);
}

#[test]
fn lead_picker_always_offers_custom_and_reviews_default_entry() {
    for (removed, optional) in [("skills/reviewer", b" \r".as_slice()), ("skills", b"\r")] {
        let env = environment();
        fs::remove_dir_all(env.home.join(".niles").join(removed)).unwrap();
        let (output, text) = terminal(
            &env,
            &["start"],
            &[
                ("work?", b"\r"),
                ("lead's", b"\r"),
                ("TIERS", &CHOOSE_TIERS),
                ("Optional", optional),
                ("Warning:", b"q"),
            ],
            |_| {},
        );
        assert!(output.status.success(), "{output:?} {text}");
        assert!(text.contains("lead's"));
        assert!(text.contains("Custom"));
        let summary = text.rsplit_once("Warning:").unwrap().1;
        assert!(summary.contains("lead"), "{summary}");
        assert!(!manifest(&env).exists());
    }
}

#[test]
fn back_walk_preserves_edits_and_checks_and_skips_lead_for_solo() {
    let env = environment();
    fs::remove_dir_all(env.home.join(".niles/skills/reviewer")).unwrap();
    support::import_fixture(
        &env,
        "reviewer",
        "---\nname: reviewer\ndescription: Review\n---\nReview work.\n",
    );
    let (output, text) = terminal(
        &env,
        &["start"],
        &[
            ("work?", b"\r"),
            ("lead's", b"\r"),
            ("TIERS", &tier_keys(true)),
            ("starter", b" \r"),
            ("Warning:", b"\x1b"),
            ("starter", b"\x1b"),
            ("TIERS", b"\x1b"),
            ("lead's", b"\x1b"),
            ("work?", b"\x1b[B\r"),
            ("TIERS", b"\x1b"),
            ("work?", b"\r"),
            ("TIERS", b"\r"),
            ("starter", b"\r"),
            ("Warning:", b"\r"),
        ],
        |_| {
            assert!(!manifest(&env).exists());
            assert!(!env.home.join("git.log").exists());
        },
    );
    assert!(output.status.success(), "{output:?} {text}");
    let value: serde_json::Value =
        serde_saphyr::from_str(&fs::read_to_string(manifest(&env)).unwrap()).unwrap();
    assert_eq!(json_field(&value, "/entry"), "solo");
    assert_eq!(
        value
            .pointer("/tiers/standard/secondaries")
            .unwrap()
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        "codex:gpt-6.2-sol:high"
    );
    assert!(env.home.join(".niles/skills/reviewer/SKILL.ref").exists());
}

#[test]
fn custom_input_errors_stay_on_input_and_collisions_never_fetch() {
    let env = environment();
    let before = fs::read(env.home.join(".niles/skills/lead/SKILL.md")).unwrap();
    let mut collision = vec![0x7f; "gitlab.com/o/r/lead".len()];
    collision.extend_from_slice(b"github.com/o/r/lead\r");
    let (output, text) = terminal(
        &env,
        &["start"],
        &[
            ("work?", b"\r"),
            ("lead's", b"\x1b[B\r"),
            ("URL", b"gitlab.com/o/r/lead\r"),
            ("only", &collision),
            ("already", b"\x1b[21~"),
        ],
        |_| {},
    );
    assert!(output.status.success(), "{output:?} {text}");
    assert_eq!(
        fs::read(env.home.join(".niles/skills/lead/SKILL.md")).unwrap(),
        before
    );
    assert!(!manifest(&env).exists());
    assert!(!env.home.join("git.log").exists());
}

#[test]
fn custom_lead_imports_its_own_repository_only_after_confirmation() {
    for body in ["Coordinate the work.", ""] {
        let env = environment();
        support::import_fixture(
            &env,
            "custom",
            &format!("---\nname: custom\ndescription: Custom lead\n---\n{body}\n"),
        );
        let (output, text) = terminal(&env, &["start"], &*CUSTOM_URL, |_| {
            assert!(!env.home.join("git.log").exists());
        });
        assert_eq!(
            output.status.success(),
            !body.is_empty(),
            "{output:?} {text}"
        );
        assert_eq!(manifest(&env).exists(), !body.is_empty());
        assert!(text.contains("other/repository"), "{text}");
        let pointer = env.home.join(".niles/skills/custom/SKILL.ref");
        assert_eq!(pointer.exists(), !body.is_empty());
        if !body.is_empty() {
            assert_eq!(
                fs::read_to_string(pointer).unwrap(),
                "github.com/other/repository/skills/custom@aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
            );
        }
        let log = fs::read_to_string(env.home.join("git.log")).unwrap();
        assert!(log.contains("https://github.com/other/repository.git"));
        assert!(!log.contains("Rhovian/niles"));
        if !body.is_empty() {
            assert!(
                fs::read_to_string(manifest(&env))
                    .unwrap()
                    .contains("entry: custom")
            );
        }
    }
}

#[test]
fn custom_back_keeps_text_and_switching_to_solo_fetches_the_selected_source() {
    let env = environment();
    fs::remove_dir_all(env.home.join(".niles/skills/solo")).unwrap();
    support::import_fixture(
        &env,
        "solo",
        "---\nname: solo\ndescription: Solo\n---\nDo the work.\n",
    );
    let (output, text) = terminal(
        &env,
        &["start"],
        &[
            ("work?", b"\r"),
            ("lead's", b"\x1b[B\r"),
            ("URL", b"github.com/other/repository/skills/solo\x1b"),
            ("lead's", b"\r"),
            ("URL", b"\r"),
            ("TIERS", b"\x1b"),
            ("URL", b"\x1b"),
            ("lead's", b"\x1b"),
            ("work?", b"\x1b[B\r"),
            ("TIERS", &CHOOSE_TIERS),
            ("starter", b"\r"),
            ("Warning:", b"\r"),
        ],
        |_| {
            assert!(!env.home.join("git.log").exists());
        },
    );
    assert!(output.status.success(), "{output:?} {text}");
    let log = fs::read_to_string(env.home.join("git.log")).unwrap();
    assert!(log.contains("https://github.com/Rhovian/niles.git"));
    assert!(!log.contains("other/repository"));
    let summary = text.rsplit_once("Warning:").unwrap().1;
    assert!(!summary.contains("Custom"));
    assert!(
        fs::read_to_string(manifest(&env))
            .unwrap()
            .contains("entry: solo")
    );
}
