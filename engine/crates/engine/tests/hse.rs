//! One invalid and one valid synthetic mod per rule about the script extender and the measured
//! engine facts. The invalid one must report the code; the valid one must not.

use std::fs;
use std::path::{Path, PathBuf};

use hoi4_engine::{Analysis, Vocabulary, Workspace, WorkspaceOptions};

type Files = &'static [(&'static str, &'static str)];

const CASES: &[(&str, Files, Files)] = &[
    (
        "HSE_UNKNOWN_NAME",
        &[("common/scripted_effects/e.txt", "my_effect = { set_global_flag = hse_pauze }")],
        &[("common/scripted_effects/e.txt", "my_effect = { set_global_flag = hse_pause }")],
    ),
    (
        "HSE_UNKNOWN_NAME",
        &[("common/on_actions/o.txt", "on_actions = { hse_on_battle_win = { effect = { } } }")],
        &[("common/on_actions/o.txt", "on_actions = { hse_on_battle_won = { effect = { } } }")],
    ),
    (
        "HSE_UNKNOWN_NAME",
        &[("common/scripted_effects/e.txt", "my_effect = { if = { limit = { hse_feature_mapp = yes } } }")],
        &[
            ("common/scripted_effects/e.txt", "my_effect = { if = { limit = { hse_feature_map = yes } } }"),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "HSE_FLAG_SCOPE",
        &[("common/scripted_effects/e.txt", "my_effect = { set_country_flag = hse_closed }")],
        &[("common/scripted_effects/e.txt", "my_effect = { set_state_flag = hse_closed }")],
    ),
    (
        "HSE_STUB_MISSING",
        &[("common/scripted_effects/e.txt", "my_effect = { if = { limit = { hse_present = yes } } }")],
        &[
            ("common/scripted_effects/e.txt", "my_effect = { if = { limit = { hse_present = yes } } }"),
            ("common/scripted_triggers/hse_present.txt", "hse_present = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "HSE_STUB_MISSING",
        &[("common/scripted_effects/e.txt", "my_effect = { set_state_flag = hse_open }")],
        &[
            ("common/scripted_effects/e.txt", "my_effect = { set_state_flag = hse_open }"),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "HSE_STUB_CHANGED",
        &[("common/scripted_triggers/hse_present.txt", "hse_present = { always = yes }")],
        &[("common/scripted_triggers/hse_present.txt", "hse_present = { hidden_trigger = { always = no } }")],
    ),
    (
        "HSE_UNLISTED_FEATURE",
        &[("common/scripted_triggers/hse_feature_flying.txt", "hse_feature_flying = { hidden_trigger = { always = no } }")],
        &[
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_missing_part.txt", "hse_missing_part = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "HSE_NO_FALLBACK",
        &[
            ("common/scripted_effects/e.txt", "my_effect = { set_state_flag = hse_open }"),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
        &[
            ("common/scripted_effects/e.txt", "my_effect = { set_state_flag = hse_open }"),
            ("events/a.txt", "country_event = { id = a.1 option = { if = { limit = { can_map = yes } my_effect = yes } } }"),
            ("common/scripted_triggers/t.txt", "can_map = { hse_feature_map = yes }"),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "HSE_NO_FALLBACK",
        &[
            ("common/scripted_effects/e.txt", "my_effect = { set_state_flag = hse_open }"),
            (
                "events/a.txt",
                "country_event = { id = a.1 immediate = { if = { limit = { hse_feature_map = yes } my_effect = yes } } }\ncountry_event = { id = a.2 immediate = { my_effect = yes } }",
            ),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
        &[
            ("common/scripted_effects/e.txt", "my_effect = { set_state_flag = hse_ground_dark }"),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "HSE_FLAGS_CANCEL",
        &[
            (
                "common/scripted_effects/e.txt",
                "my_effect = { if = { limit = { hse_feature_map = yes hse_feature_border = yes hse_feature_battle_orders = yes hse_feature_ground = yes } set_country_flag = hse_battle_win set_country_flag = hse_battle_retreat } }",
            ),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
        &[
            (
                "common/scripted_effects/e.txt",
                "my_effect = { if = { limit = { hse_feature_map = yes hse_feature_border = yes hse_feature_battle_orders = yes hse_feature_ground = yes } set_country_flag = hse_battle_win clr_country_flag = hse_battle_win set_country_flag = hse_battle_retreat } }",
            ),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "HSE_FLAGS_CANCEL",
        &[
            (
                "common/scripted_effects/e.txt",
                "my_effect = { if = { limit = { hse_feature_map = yes hse_feature_border = yes hse_feature_battle_orders = yes hse_feature_ground = yes } set_global_flag = hse_border_open_2_1 set_global_flag = hse_border_closed_1_2 clr_global_flag = hse_border_closed_1_2 } }",
            ),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
        &[
            (
                "common/scripted_effects/e.txt",
                "my_effect = { if = { limit = { hse_feature_map = yes hse_feature_border = yes hse_feature_battle_orders = yes hse_feature_ground = yes } set_global_flag = hse_terrain_1_marsh set_global_flag = hse_terrain_2_hills } }",
            ),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "HSE_NEVER_REOPENED",
        &[
            (
                "common/scripted_effects/e.txt",
                "my_effect = { if = { limit = { hse_feature_map = yes hse_feature_border = yes hse_feature_battle_orders = yes hse_feature_ground = yes } set_global_flag = hse_border_closed_1_2 } }",
            ),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
        &[
            (
                "common/scripted_effects/e.txt",
                "my_effect = { if = { limit = { hse_feature_map = yes hse_feature_border = yes hse_feature_battle_orders = yes hse_feature_ground = yes } set_global_flag = hse_border_closed_1_2 set_state_flag = { flag = hse_closed days = 30 value = 1 } } }",
            ),
            ("common/scripted_effects/f.txt", "open_it = { clr_global_flag = hse_border_closed_2_1 }"),
            ("common/scripted_triggers/hse_feature_map.txt", "hse_feature_map = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_border.txt", "hse_feature_border = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_battle_orders.txt", "hse_feature_battle_orders = { hidden_trigger = { always = no } }"),
            ("common/scripted_triggers/hse_feature_ground.txt", "hse_feature_ground = { hidden_trigger = { always = no } }"),
        ],
    ),
    (
        "LINT_CONSTANT_BASE_RANDOM",
        &[("common/decisions/d.txt", "cat = { d = { ai_will_do = { base = constant:a.b } } }")],
        &[("common/decisions/d.txt", "cat = { d = { ai_will_do = { factor = constant:a.b modifier = { add = constant:a.b } } } }")],
    ),
    (
        "LINT_CONSTANT_BASE_RANDOM",
        &[("common/mtth/m.txt", "w = { base = constant:a.b }")],
        &[("events/a.txt", "country_event = { id = a.1 option = { ai_chance = { base = constant:a.b } } }")],
    ),
    (
        "LINT_OWNER_ID_ZERO",
        &[("common/scripted_effects/e.txt", "my_effect = { set_variable = { x = OWNER.id } }")],
        &[("common/scripted_effects/e.txt", "my_effect = { set_variable = { x = OWNER } set_variable = { y = PREV.id } }")],
    ),
    (
        "LINT_CONSTANT_NOT_READ",
        &[("common/scripted_triggers/t.txt", "x = { has_opinion = { target = ROOT value > constant:a.b } }")],
        &[("common/scripted_triggers/t.txt", "x = { has_opinion = { target = ROOT value > @v } }")],
    ),
    (
        "LINT_COPY_TAG_EVENT_TARGET",
        &[("common/scripted_effects/e.txt", "my_effect = { create_dynamic_country = { copy_tag = event_target:x } }")],
        &[("common/scripted_effects/e.txt", "my_effect = { create_dynamic_country = { copy_tag = ROOT } }")],
    ),
    (
        "LINT_STORED_TARGET_NOT_READ",
        &[("common/scripted_effects/e.txt", "my_effect = { add_opinion_modifier = { target = var:x modifier = m } }")],
        &[(
            "common/scripted_effects/e.txt",
            "my_effect = { var:x = { PREV = { add_opinion_modifier = { target = PREV modifier = m } } } declare_war_on = { target = var:x } }",
        )],
    ),
    (
        "LINT_BORDER_WAR_INCOMPLETE",
        &[("common/scripted_effects/e.txt", "my_effect = { cancel_border_war = { attacker = var:a } }")],
        &[("common/scripted_effects/e.txt", "my_effect = { cancel_border_war = { attacker = var:a defender = var:d } }")],
    ),
    (
        "LINT_MODIFIERS_HIDE_GAME",
        &[("game:common/modifiers/00_static_modifiers.txt", "m = { }"), ("common/modifiers/00_a.txt", "m = { }")],
        &[
            ("game:common/modifiers/00_static_modifiers.txt", "m = { }"),
            ("descriptor.mod", "name=\"v\"\nreplace_path=\"common/modifiers\"\n"),
            ("common/modifiers/00_a.txt", "m = { }"),
        ],
    ),
    (
        "LINT_MODIFIERS_HIDE_GAME",
        &[("game:common/modifiers/00_static_modifiers.txt", "m = { }"), ("common/modifiers/00_a.txt", "m = { }")],
        &[("game:common/modifiers/00_static_modifiers.txt", "m = { }"), ("common/modifiers/zz_a.txt", "m = { }")],
    ),
];

/// Files written as `game:<path>` make a game of their own, in place of the fixture game.
fn analyze(name: &str, files: Files) -> Analysis {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/game");
    let base: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join("hse").join(name);
    let _ = fs::remove_dir_all(&base);
    let (root, own_game) = (base.join("mod"), base.join("game"));
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("descriptor.mod"), format!("name=\"{name}\"\n")).unwrap();
    let mut game = fixture.clone();
    for (path, text) in files {
        let full = match path.strip_prefix("game:") {
            Some(rest) => {
                game = own_game.clone();
                own_game.join(rest)
            }
            None => root.join(path),
        };
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }
    let options = WorkspaceOptions { game: Some(game), include_dlc: true, dependencies: Vec::new(), target: Some(root) };
    Analysis::run(Workspace::load(&options), Vocabulary::from_game(&fixture))
}

#[test]
fn every_rule_reports_its_fault_and_only_that() {
    let mut failures = Vec::new();
    for (index, (code, invalid, valid)) in CASES.iter().enumerate() {
        let found = |analysis: &Analysis| analysis.findings.iter().filter(|f| f.code == *code).map(|f| f.message.clone()).collect::<Vec<_>>();
        if found(&analyze(&format!("{index}_invalid"), invalid)).is_empty() {
            failures.push(format!("case {index} {code}: the invalid mod was not reported"));
        }
        let wrong = found(&analyze(&format!("{index}_valid"), valid));
        if !wrong.is_empty() {
            failures.push(format!("case {index} {code}: the valid mod was reported: {wrong:?}"));
        }
    }
    for code in hoi4_engine::hse::CODES.iter().chain(hoi4_engine::engine_facts::CODES) {
        assert!(CASES.iter().any(|case| case.0 == *code), "{code} has no case");
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_flag_the_mod_reads_itself_is_not_warned_about() {
    let own = analyze(
        "own_flag",
        &[("common/scripted_effects/e.txt", "my_effect = { if = { limit = { has_global_flag = hse_hint_open } set_global_flag = hse_hint_open } }")],
    );
    let found: Vec<_> = own.findings.iter().filter(|f| f.code == "HSE_UNKNOWN_NAME").map(|f| f.severity).collect();
    assert_eq!(found, [hoi4_engine::Severity::Info, hoi4_engine::Severity::Info]);
}

/// The five demo mods the extender publishes are correct mods: nothing in them may be an error
/// or a warning. Their copies are in `fixtures/hse-demos`.
#[test]
fn the_public_demos_of_the_extender_pass() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let ours: Vec<&str> = hoi4_engine::hse::CODES.iter().chain(hoi4_engine::engine_facts::CODES).copied().collect();
    let mut failures = Vec::new();
    for name in ["hse_demo", "hse_map_demo", "hse_moments_demo", "hse_rules_demo", "hse_world_demo"] {
        let options = WorkspaceOptions {
            game: Some(fixtures.join("game")),
            include_dlc: true,
            dependencies: Vec::new(),
            target: Some(fixtures.join("hse-demos").join(name)),
        };
        let analysis = Analysis::run(Workspace::load(&options), Vocabulary::from_game(&fixtures.join("game")));
        assert!(analysis.coverage.game_layer, "{name}");
        for f in &analysis.findings {
            if ours.contains(&f.code.as_str()) && f.severity != hoi4_engine::Severity::Info {
                failures.push(format!("{name} {}:{} {} {}", f.path, f.line, f.code, f.message));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_closure_for_good_at_setup_is_information() {
    let analysis = analyze(
        "setup_wall",
        &[
            ("common/on_actions/o.txt", "on_actions = { on_startup = { effect = { wall = yes } } }"),
            ("common/scripted_effects/e.txt", "wall = { 52 = { set_state_flag = hse_closed } }"),
        ],
    );
    for code in ["HSE_NO_FALLBACK", "HSE_NEVER_REOPENED"] {
        let found: Vec<_> = analysis.findings.iter().filter(|f| f.code == code).map(|f| f.severity).collect();
        assert_eq!(found, [hoi4_engine::Severity::Info], "{code}");
    }
}

#[test]
fn a_newer_feature_excuses_its_own_names_only() {
    let analysis = analyze(
        "unlisted",
        &[
            ("common/scripted_triggers/hse_feature_ground_glow.txt", "hse_feature_ground_glow = { hidden_trigger = { always = no } }"),
            ("common/scripted_effects/e.txt", "my_effect = { 1 = { set_state_flag = hse_ground_frots set_state_flag = hse_ground_glow_sparkling } }"),
        ],
    );
    let mut found: Vec<_> =
        analysis.findings.iter().filter(|f| f.code == "HSE_UNKNOWN_NAME").map(|f| (f.subject.clone().unwrap_or_default(), f.severity)).collect();
    found.sort();
    assert_eq!(
        found,
        [("hse_ground_frots".to_string(), hoi4_engine::Severity::Warning), ("hse_ground_glow_sparkling".to_string(), hoi4_engine::Severity::Info)]
    );
}

#[test]
fn asking_for_another_ability_does_not_cover_a_flag() {
    let stub = |name: &str| format!("{name} = {{ hidden_trigger = {{ always = no }} }}");
    let severities = |name: &str, effects: &str| {
        let (ground, border) = (stub("hse_feature_ground"), stub("hse_feature_border"));
        let files: Vec<(&'static str, &'static str)> = vec![
            ("common/scripted_triggers/hse_feature_ground.txt", &*ground.leak()),
            ("common/scripted_triggers/hse_feature_border.txt", &*border.leak()),
            ("common/scripted_effects/e.txt", &*effects.to_string().leak()),
        ];
        let analysis = analyze(name, files.leak());
        analysis.findings.iter().filter(|f| f.code == "HSE_NO_FALLBACK").map(|f| f.severity).collect::<Vec<_>>()
    };
    let glow = "if = { limit = { hse_feature_ground = yes } 1 = { set_state_flag = hse_ground_glow_red } }";
    let wall = "set_global_flag = { flag = hse_border_closed_1_2 days = 3 value = 1 }";
    assert_eq!(severities("other_ability", &format!("my_effect = {{ {glow} {wall} }}")), [hoi4_engine::Severity::Warning]);
    // A caller that asks for the border covers it, through a definition that does not ask.
    let chain =
        format!("my_effect = {{ {glow} {wall} }} between = {{ my_effect = yes }} top = {{ if = {{ limit = {{ hse_feature_border = yes }} between = yes }} }}");
    assert_eq!(severities("caller_asks", &chain), []);
}
