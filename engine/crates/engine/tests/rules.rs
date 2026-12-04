//! One invalid and one valid fixture per rule, checked against the synthetic game in
//! `fixtures/game`. The invalid fixture must produce the rule's code; the valid one must not.

use std::fs;
use std::path::{Path, PathBuf};

use hoi4_engine::{Analysis, Vocabulary, Workspace, WorkspaceOptions};

type Files = &'static [(&'static str, &'static str)];

struct Case {
    code: &'static str,
    invalid: Files,
    valid: Files,
}

const BOM: &str = "\u{feff}";

fn game() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/game")
}

fn write_mod(name: &str, files: Files) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("rules").join(name);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let mut has_descriptor = false;
    for (path, text) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, text.replace("{BOM}", BOM)).unwrap();
        has_descriptor |= *path == "descriptor.mod";
    }
    if !has_descriptor {
        fs::write(root.join("descriptor.mod"), format!("name=\"{name}\"\n")).unwrap();
    }
    root
}

fn analyze(name: &str, files: Files) -> Analysis {
    let target = write_mod(name, files);
    let options = WorkspaceOptions { game: Some(game()), include_dlc: true, dependencies: Vec::new(), target: Some(target) };
    Analysis::run(Workspace::load(&options), Vocabulary::from_game(&game()))
}

const EVENT_LOC: &str = "{BOM}l_english:\n t.1.t:0 \"T\"\n t.1.d:0 \"D\"\n t.1.a:0 \"A\"\n t.1.b:0 \"B\"\n";

macro_rules! event_files {
    ($body:expr) => {
        &[("events/t.txt", $body), ("localisation/english/t_l_english.yml", EVENT_LOC)]
    };
}

const CASES: &[Case] = &[
    Case {
        code: "REF_UNKNOWN_EFFECT",
        invalid: event_files!("add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d immediate = { not_an_effect = yes } }"),
        valid: event_files!(
            "add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d immediate = { vanilla_effect = yes IF = { limit = { always = yes } add_political_power = 1 } } }"
        ),
    },
    Case {
        code: "REF_UNKNOWN_TRIGGER",
        invalid: event_files!("add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d trigger = { not_a_trigger = yes } }"),
        valid: event_files!(
            "add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d trigger = { vanilla_trigger = yes OR = { is_ai = yes TAG = VAN } } }"
        ),
    },
    Case {
        code: "REF_MISSING_EVENT",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { country_event = missing.1 }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { country_event = { id = vanilla.1 days = 3 } }\n")],
    },
    Case {
        code: "REF_MISSING_FOCUS",
        invalid: &[("common/scripted_triggers/t.txt", "t_trigger = { has_completed_focus = VAN_missing }\n")],
        valid: &[("common/scripted_triggers/t.txt", "t_trigger = { has_completed_focus = VAN_left }\n")],
    },
    Case {
        code: "REF_MISSING_IDEA",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { add_ideas = { vanilla_idea missing_idea } }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { add_ideas = vanilla_idea }\n")],
    },
    Case {
        code: "REF_MISSING_LOCALISATION_KEY",
        invalid: &[
            ("events/t.txt", "add_namespace = t\ncountry_event = { id = t.1 title = t.1.missing desc = t.1.d }\n"),
            ("localisation/english/t_l_english.yml", EVENT_LOC),
        ],
        valid: &[
            ("events/t.txt", "add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d }\n"),
            ("localisation/english/t_l_english.yml", EVENT_LOC),
        ],
    },
    Case {
        code: "REF_MISSING_SPRITE",
        invalid: event_files!("add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d picture = GFX_missing_picture }"),
        valid: event_files!("add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d picture = GFX_vanilla_picture }"),
    },
    Case {
        code: "REF_MISSING_COUNTRY_TAG",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { ZZZ = { add_political_power = 1 } }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { VAN = { add_political_power = 1 } }\n")],
    },
    Case {
        code: "REF_MISSING_OPINION_MODIFIER",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { add_opinion_modifier = { target = VAN modifier = missing_opinion } }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { add_opinion_modifier = { target = VAN modifier = vanilla_opinion } }\n")],
    },
    Case {
        code: "REF_MISSING_DYNAMIC_MODIFIER",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { add_dynamic_modifier = { modifier = missing_dynamic } }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { add_dynamic_modifier = { modifier = vanilla_dynamic } }\n")],
    },
    Case {
        code: "REF_CASE_MISMATCH",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { country_event = Vanilla.1 }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { country_event = vanilla.1 }\n")],
    },
    Case {
        code: "LINT_MUTUALLY_EXCLUSIVE_NOT_RECIPROCAL",
        invalid: &[(
            "common/national_focus/t.txt",
            "focus_tree = { id = t_tree focus = { id = T_a x = 0 y = 0 mutually_exclusive = { focus = T_b } } focus = { id = T_b x = 2 y = 0 } }\n",
        )],
        valid: &[(
            "common/national_focus/t.txt",
            "focus_tree = { id = t_tree focus = { id = T_a x = 0 y = 0 mutually_exclusive = { focus = T_b } } focus = { id = T_b x = 2 y = 0 mutually_exclusive = { focus = T_a } } }\n",
        )],
    },
    Case {
        code: "LINT_EVENT_NAMESPACE_COLLISION",
        invalid: &[("events/t.txt", "add_namespace = vanilla\n")],
        valid: &[("events/t.txt", "add_namespace = t_unique\n")],
    },
    Case {
        code: "LINT_INERT_MTTH",
        invalid: event_files!(
            "add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d is_triggered_only = yes mean_time_to_happen = { days = 30 } }"
        ),
        valid: event_files!("add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d mean_time_to_happen = { days = 30 } }"),
    },
    Case {
        code: "LINT_EVENT_LOC_KEY_REUSED",
        invalid: event_files!("add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d option = { name = t.1.d } }"),
        valid: event_files!(
            "add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d option = { name = t.1.a trigger = { is_ai = yes } } option = { name = t.1.a trigger = { is_ai = no } } option = { name = t.1.b } }"
        ),
    },
    Case {
        code: "LINT_UNKNOWN_MODIFIER",
        invalid: &[("common/ideas/t.txt", "ideas = { country = { t_idea = { modifier = { not_a_modifier = 1 } } } }\n")],
        valid: &[(
            "common/ideas/t.txt",
            "ideas = { country = { t_idea = { modifier = { communism_drift = 0.1 Political_Power_Gain = 0.1 custom_modifier_tooltip = t_tt } } } }\n",
        )],
    },
    Case {
        code: "LINT_FLAG_NEVER_SET",
        invalid: &[("common/scripted_triggers/t.txt", "t_trigger = { has_country_flag = never_set_flag }\n")],
        valid: &[(
            "common/scripted_triggers/t.txt",
            "t_trigger = { has_country_flag = vanilla_started has_country_flag = { flag = vanilla_started value > 0 } }\n",
        )],
    },
    Case {
        code: "LINT_FLAG_NEVER_CHECKED",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { set_country_flag = lonely_flag }\n")],
        valid: &[
            ("common/scripted_effects/t.txt", "t_effect = { set_country_flag = t_flag }\n"),
            ("common/scripted_triggers/t.txt", "t_trigger = { has_country_flag = t_flag }\n"),
        ],
    },
    Case {
        code: "LINT_UNKNOWN_DLC",
        invalid: &[("common/scripted_triggers/t.txt", "t_trigger = { has_dlc = \"Fixture Pak\" }\n")],
        valid: &[("common/scripted_triggers/t.txt", "t_trigger = { has_dlc = \"Fixture Pack\" }\n")],
    },
    Case {
        code: "LINT_DUPLICATE_DEFINITION",
        invalid: &[("common/scripted_effects/a.txt", "t_effect = { log = a }\n"), ("common/scripted_effects/b.txt", "t_effect = { log = b }\n")],
        valid: &[("common/scripted_effects/a.txt", "t_effect = { log = a }\n"), ("common/scripted_effects/b.txt", "t_other = { log = b }\n")],
    },
    Case {
        code: "LINT_DUPLICATE_DEFINITION",
        invalid: &[("common/ideas/a.txt", "ideas = { country = { t_idea = { } } }\n"), ("common/ideas/b.txt", "ideas = { country = { t_idea = { } } }\n")],
        valid: &[("common/ideas/a.txt", "ideas = { country = { t_idea = { } } }\n"), ("common/ideas/b.txt", "ideas = { country = { t_other_idea = { } } }\n")],
    },
    Case {
        code: "LINT_DUPLICATE_DEFINITION",
        // One key per language is not a duplicate; the same key twice in one language is.
        invalid: &[
            ("localisation/english/a_l_english.yml", "l_english:\n t_key:0 \"A\"\n"),
            ("localisation/english/b_l_english.yml", "l_english:\n t_key:0 \"B\"\n"),
        ],
        valid: &[
            ("localisation/english/a_l_english.yml", "l_english:\n t_key:0 \"A\"\n"),
            ("localisation/french/a_l_french.yml", "l_french:\n t_key:0 \"A\"\n"),
        ],
    },
    Case {
        code: "LINT_DUPLICATE_DEFINITION",
        // Kaiserreich names files `Name l_english.yml`, and gives a character one instance per
        // DLC state with the same advisor idea_token.
        invalid: &[
            ("localisation/english/A l_english.yml", "l_english:\n t_key:0 \"A\"\n"),
            ("localisation/english/B l_english.yml", "l_english:\n t_key:0 \"B\"\n"),
        ],
        valid: &[
            ("localisation/english/A l_english.yml", "l_english:\n t_key:0 \"A\"\n"),
            ("localisation/french/A l_french.yml", "l_french:\n t_key:0 \"A\"\n"),
            (
                "common/characters/t.txt",
                "characters = { t_person = { instance = { advisor = { slot = political_advisor idea_token = t_person_advisor } } instance = { advisor = { slot = political_advisor idea_token = t_person_advisor } } } }\n",
            ),
        ],
    },
    Case {
        code: "LINT_DUPLICATE_ACROSS_LAYERS",
        invalid: &[("events/t.txt", "add_namespace = t\ncountry_event = { id = vanilla.1 is_triggered_only = yes }\n")],
        valid: &[("events/t.txt", "add_namespace = t\ncountry_event = { id = t.1 is_triggered_only = yes }\n")],
    },
    Case {
        code: "OVERRIDE_DROPS_DEFINITION",
        invalid: &[("common/scripted_triggers/00_vanilla_triggers.txt", "t_trigger = { always = yes }\n")],
        valid: &[("common/scripted_triggers/00_vanilla_triggers.txt", "vanilla_trigger = { always = no }\nt_trigger = { always = yes }\n")],
    },
    Case {
        code: "OVERRIDE_DROPS_ON_ACTION_HOOK",
        invalid: &[("common/on_actions/00_on_actions.txt", "on_actions = { on_startup = { events = { vanilla.1 } random_events = { 100 = vanilla.2 } } }\n")],
        valid: &[(
            "common/on_actions/00_on_actions.txt",
            "on_actions = {\n\ton_startup = {\n\t\teffect = {\n\t\t\tset_country_flag = vanilla_started\n\t\t}\n\t\tevents = { vanilla.1 t.9 }\n\t\trandom_events = { 100 = vanilla.2 }\n\t}\n\ton_new_term_election = { events = { vanilla.2 } }\n}\n",
        )],
    },
    Case {
        code: "OVERRIDE_CASE_ONLY_SHADOW",
        invalid: &[("common/ideas/Vanilla.txt", "ideas = { country = { vanilla_idea = { } } }\n")],
        valid: &[("common/ideas/vanilla.txt", "ideas = { country = { vanilla_idea = { } } }\n")],
    },
    Case {
        code: "OVERRIDE_REPLACE_PATH_EMPTY",
        invalid: &[("descriptor.mod", "name=\"t\"\nreplace_path=\"common/ideas\"\n")],
        valid: &[("descriptor.mod", "name=\"t\"\nreplace_path=\"common/ideas\"\n"), ("common/ideas/t.txt", "ideas = { country = { vanilla_idea = { } } }\n")],
    },
    Case {
        code: "OVERRIDE_REPLACE_PATH_DROPS",
        invalid: &[
            ("descriptor.mod", "name=\"t\"\nreplace_path=\"common/scripted_triggers\"\n"),
            ("common/scripted_triggers/t.txt", "t_trigger = { always = yes }\n"),
        ],
        valid: &[
            ("descriptor.mod", "name=\"t\"\nreplace_path=\"common/scripted_triggers\"\n"),
            ("common/scripted_triggers/t.txt", "vanilla_trigger = { always = yes }\n"),
        ],
    },
    Case {
        code: "OVERRIDE_REPLACES_FILE",
        invalid: &[("common/scripted_effects/00_vanilla_effects.txt", "vanilla_effect = { log = mine }\n")],
        valid: &[("common/scripted_effects/t_effects.txt", "t_effect = { log = mine }\n")],
    },
    Case {
        code: "SYNTAX_UNCLOSED_BLOCK",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { log = a\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { log = a }\n")],
    },
    Case {
        code: "SYNTAX_STRAY_CLOSING_BRACE",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { log = a } }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { log = a }\n")],
    },
    Case {
        code: "SYNTAX_MISSING_VALUE",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { log = }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { log = a }\n")],
    },
    Case {
        code: "SYNTAX_STRAY_OPERATOR",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { = a }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { log = a }\n")],
    },
    Case {
        code: "SYNTAX_UNTERMINATED_STRING",
        invalid: &[("common/scripted_effects/t.txt", "t_effect = { log = \"open }\n")],
        valid: &[("common/scripted_effects/t.txt", "t_effect = { log = \"closed\" }\n")],
    },
    Case {
        code: "LOC_MISSING_BOM",
        invalid: &[("localisation/english/t_l_english.yml", "l_english:\n t_key:0 \"x\"\n")],
        valid: &[("localisation/english/t_l_english.yml", "{BOM}l_english:\n t_key:0 \"x\"\n")],
    },
    Case {
        code: "LOC_MISSING_LANGUAGE_HEADER",
        invalid: &[("localisation/english/t_l_english.yml", "{BOM} t_key:0 \"x\"\n")],
        valid: &[("localisation/english/t_l_english.yml", "{BOM}l_english:\n t_key:0 \"x\"\n")],
    },
    Case {
        code: "LOC_UNTERMINATED_VALUE",
        invalid: &[("localisation/english/t_l_english.yml", "{BOM}l_english:\n t_key:0 \"x\n")],
        valid: &[("localisation/english/t_l_english.yml", "{BOM}l_english:\n t_key:0 \"x\"\n")],
    },
];

fn codes(analysis: &Analysis) -> Vec<String> {
    analysis.findings.iter().map(|f| f.code.clone()).collect()
}

#[test]
fn every_rule_fires_on_its_invalid_fixture_and_not_on_its_valid_one() {
    let mut failures = Vec::new();
    for case in CASES {
        let invalid = analyze(&format!("{}_invalid", case.code.to_ascii_lowercase()), case.invalid);
        if !codes(&invalid).iter().any(|c| c == case.code) {
            failures.push(format!("{}: invalid fixture did not report it; got {:?}", case.code, codes(&invalid)));
        }
        let valid = analyze(&format!("{}_valid", case.code.to_ascii_lowercase()), case.valid);
        if codes(&valid).iter().any(|c| c == case.code) {
            let found: Vec<_> = valid.findings.iter().filter(|f| f.code == case.code).map(|f| f.message.clone()).collect();
            failures.push(format!("{}: valid fixture reported it: {found:?}", case.code));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_emitted_rule_has_a_case() {
    let covered: Vec<&str> = CASES.iter().map(|c| c.code).collect();
    for code in hoi4_engine::lints::LINT_CODES {
        assert!(covered.contains(code), "{code} has no fixture case");
    }
}

#[test]
fn b001_classes_are_caught_and_unknown_is_never_a_pass() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mods");
    let run = |name: &str, with_game: bool| {
        let options = WorkspaceOptions { game: with_game.then(game), include_dlc: true, dependencies: Vec::new(), target: Some(fixtures.join(name)) };
        let vocab = if with_game { Vocabulary::from_game(&game()) } else { Vocabulary::default() };
        Analysis::run(Workspace::load(&options), vocab)
    };
    let broken = run("b001", true);
    let subjects: Vec<_> = broken.findings.iter().map(|f| (f.code.as_str(), f.subject.as_deref().unwrap_or(""))).collect();
    assert!(subjects.contains(&("REF_UNKNOWN_TRIGGER", "b001_unknown_scripted_trigger")), "{subjects:?}");
    assert!(subjects.contains(&("REF_UNKNOWN_EFFECT", "b001_undefined_effect")), "{subjects:?}");
    assert_eq!(broken.verdict(), "fail");

    let fixed = run("b001_valid", true);
    assert!(fixed.findings.is_empty(), "{:?}", codes(&fixed));
    assert_eq!(fixed.verdict(), "pass");

    // Without the game nothing can be shown missing, and the result is not a pass.
    let blind = run("b001", false);
    assert!(blind.findings.iter().all(|f| !f.code.starts_with("REF_")), "{:?}", codes(&blind));
    assert_eq!(blind.verdict(), "incomplete");
    assert!(blind.coverage.effect_commands.unknown + blind.coverage.trigger_commands.unknown >= 2);
}

#[test]
fn copied_on_actions_that_drop_hooks_are_reported() {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mods/on_actions_drop");
    let options = WorkspaceOptions { game: Some(game()), include_dlc: true, dependencies: Vec::new(), target: Some(target) };
    let analysis = Analysis::run(Workspace::load(&options), Vocabulary::from_game(&game()));
    let mut dropped: Vec<_> =
        analysis.findings.iter().filter(|f| f.code == "OVERRIDE_DROPS_ON_ACTION_HOOK").map(|f| f.subject.clone().unwrap_or_default()).collect();
    dropped.sort();
    assert_eq!(dropped.len(), 3, "{dropped:?}");
    assert!(dropped.contains(&"on_startup:events:vanilla.1".to_string()));
    assert!(dropped.contains(&"on_new_term_election:events:vanilla.2".to_string()));
    assert!(dropped.iter().any(|d| d.starts_with("on_startup:effect:")));
    assert!(analysis.findings.iter().any(|f| f.code == "OVERRIDE_DROPS_DEFINITION" && f.subject.as_deref() == Some("on_action:on_new_term_election")));
}

#[test]
fn coverage_lists_every_kind_including_zeros() {
    let analysis = analyze("coverage", &[("common/scripted_effects/t.txt", "t_effect = { country_event = vanilla.1 }\n")]);
    assert_eq!(analysis.coverage.references.len(), hoi4_engine::index::Kind::ALL.len());
    assert_eq!(analysis.coverage.references["event"].resolved, 1);
    assert_eq!(analysis.coverage.references["focus"].resolved, 0);
}

#[test]
fn fixtures_round_trip_byte_for_byte() {
    for root in [game(), Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mods/b001")] {
        let report = hoi4_engine::roundtrip::round_trip(&root);
        assert!(report.passed(), "{report:?}");
        assert!(report.files > 0);
    }
}

#[test]
fn a_missing_localisation_key_is_a_warning_and_scripted_text_is_information() {
    use hoi4_engine::findings::Severity;
    let missing = analyze(
        "loc_severity_missing",
        &[
            ("events/t.txt", "add_namespace = t\ncountry_event = { id = t.1 title = t.1.missing desc = t.1.d }\n"),
            ("localisation/english/t_l_english.yml", EVENT_LOC),
        ],
    );
    let finding = missing.findings.iter().find(|f| f.code == "REF_MISSING_LOCALISATION_KEY").expect("the missing key is reported");
    assert_eq!(finding.severity, Severity::Warning, "the game shows the raw key, so it is not an error");

    let literal = analyze(
        "loc_severity_literal",
        &[("common/scripted_localisation/t.txt", "defined_text = {\n\tname = T_text\n\ttext = {\n\t\tlocalization_key = \"Planes\"\n\t}\n}\n")],
    );
    assert!(!literal.findings.iter().any(|f| f.code == "REF_MISSING_LOCALISATION_KEY"), "{:?}", codes(&literal));
    let text = literal.findings.iter().find(|f| f.code == "LOC_SCRIPTED_TEXT_LITERAL").expect("the literal text is noted");
    assert_eq!(text.severity, Severity::Info);
}

/// Every call that a replace_path or a same-path copy leaves without a definition names the lost
/// file and what unloaded it. Each unloaded file is read once for all calls (issue 349).
#[test]
fn calls_broken_by_an_unloaded_definition_name_the_file_and_the_cause() {
    let broken = |analysis: &Analysis| {
        let mut found: Vec<(String, String, String)> = analysis
            .findings
            .iter()
            .filter(|f| f.code == "OVERRIDE_BREAKS_REFERENCE")
            .map(|f| (f.path.clone(), f.subject.clone().unwrap_or_default(), f.message.clone()))
            .collect();
        found.sort();
        found
    };
    let replaced = analyze(
        "breaks_reference_replace_path",
        &[("descriptor.mod", "name=\"t\"\nreplace_path=\"common/scripted_effects\"\n"), ("common/scripted_effects/t.txt", "t_effect = { log = t }\n")],
    );
    let found = broken(&replaced);
    assert_eq!(
        found.iter().map(|(path, subject, _)| (path.as_str(), subject.as_str())).collect::<Vec<_>>(),
        [("common/national_focus/vanilla.txt", "vanilla_effect"), ("events/vanilla_events.txt", "vanilla_effect")]
    );
    for (_, _, message) in &found {
        assert_eq!(
            message,
            "`vanilla_effect` is called here, but its definition in game:common/scripted_effects/00_vanilla_effects.txt is unloaded by t's replace_path \"common/scripted_effects\", so the game reports it as unknown"
        );
    }
    let copied = analyze("breaks_reference_copy", &[("common/scripted_effects/00_vanilla_effects.txt", "t_effect = { log = t }\n")]);
    let found = broken(&copied);
    assert_eq!(found.len(), 2);
    for (_, _, message) in &found {
        assert_eq!(
            message,
            "`vanilla_effect` is called here, but its definition in game:common/scripted_effects/00_vanilla_effects.txt is replaced by breaks_reference_copy:common/scripted_effects/00_vanilla_effects.txt without it, so the game reports it as unknown"
        );
    }
}

#[test]
fn a_scope_on_a_character_that_no_longer_loads_is_a_missing_character() {
    let dependency = write_mod("lost_character_dep", &[("common/characters/dep.txt", "characters = { DEP_leader = { name = DEP_leader } }\n")]);
    let event = "add_namespace = t\ncountry_event = { id = t.1 title = t.1.t desc = t.1.d immediate = { DEP_leader = { set_character_flag = t } } }";
    let run = |name: &str, descriptor: &'static str| {
        let files: Files = Box::leak(Box::new([("descriptor.mod", descriptor), ("events/t.txt", event), ("localisation/english/t_l_english.yml", EVENT_LOC)]));
        let target = write_mod(name, files);
        let options = WorkspaceOptions { game: Some(game()), include_dlc: true, dependencies: vec![dependency.clone()], target: Some(target) };
        let analysis = Analysis::run(Workspace::load(&options), Vocabulary::from_game(&game()));
        analysis.findings.iter().filter(|f| f.subject.as_deref() == Some("DEP_leader")).map(|f| (f.code.clone(), f.line)).collect::<Vec<_>>()
    };
    assert_eq!(run("lost_character", "name=\"t\"\nreplace_path=\"common/characters\"\n"), [("REF_MISSING_CHARACTER".to_string(), 2)]);
    assert_eq!(run("kept_character", "name=\"t\"\n"), []);
}
