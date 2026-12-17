use serde_json::{Value, json};

use super::wire::plan_wire_oob;
use super::*;
use crate::source::WriteResult;

const FILE: &str = "# Orders of battle of the test mod\ndivision_template = {\n\tname = \"Infantry Division\"\n\tdivision_names_group = TST_01\n\tregiments = {\n\t\tinfantry = { x = 0 y = 0 }\n\t\tinfantry = { x = 0 y = 1 }\n\t}\n\tsupport = {\n\t\tengineer = { x = 0 y = 0 }\n\t}\n}\n\nunits = {\n\tdivision = {\n\t\tdivision_name = {\n\t\t\tis_name_ordered = yes\n\t\t\tname_order = 1\n\t\t}\n\t\tlocation = 100\n\t\tdivision_template = \"Infantry Division\"\n\t\tstart_experience_factor = 0.2\n\t}\n\t# the home fleet\n\tfleet = {\n\t\tname = \"First Fleet\"\n\t\tnaval_base = 200\n\t\ttask_force = {\n\t\t\tname = \"Home Fleet\"\n\t\t\tlocation = 300\n\t\t\tship = { name = \"Alpha\" definition = destroyer equipment = { ship_hull_1 = { amount = 1 owner = TST } } }\n\t\t}\n\t}\n}\n\nair_wings = {\n\t10 = {\n\t\tfighter_equipment_1 = { owner = \"TST\" amount = 20 }\n\t}\n}\n\ninstant_effect = { add_ideas = test_idea }\n";

const PATH: &str = "history/units/test.txt";

fn facts() -> Facts {
    serde_json::from_value(json!({
        "subUnits": {
            "infantry": { "combatWidth": 2.0, "support": false },
            "armor": { "combatWidth": 2.0, "support": false },
            "engineer": { "combatWidth": 0.0, "support": true },
            "destroyer": { "support": false }
        },
        "equipment": ["ship_hull_1", "ship_hull_2", "infantry_equipment_1", "fighter_equipment_1", "fighter_equipment_2"],
        "airEquipment": ["fighter_equipment_1", "fighter_equipment_2"],
        "provinces": {
            "100": { "kind": "land" }, "101": { "kind": "land" }, "200": { "kind": "land", "coastal": true },
            "300": { "kind": "sea" }, "400": { "kind": "lake" }
        },
        "states": ["10", "11"],
        "divisionNamesGroups": ["TST_01"]
    }))
    .expect("facts")
}

fn input(value: Value) -> OobWriteInput {
    serde_json::from_value(value).expect("input")
}

fn plan_in(file: &str, value: Value) -> WriteResult<OobPlan> {
    plan_oob_write(file.as_bytes(), PATH, &input(value), &facts())
}

fn text(result: WriteResult<OobPlan>) -> String {
    String::from_utf8(result.expect("plan").bytes).expect("utf8")
}

fn code(result: WriteResult<OobPlan>) -> String {
    result.err().map_or("NO_ERROR".into(), |e| e.code)
}

fn armor_template() -> Value {
    json!({ "name": "Armored Division", "divisionNamesGroup": "TST_01", "regiments": [{ "unit": "armor", "x": 0, "y": 0 }, { "unit": "armor", "x": 1, "y": 0 }], "support": [{ "unit": "engineer", "x": 0, "y": 0 }] })
}

fn division_value() -> Value {
    json!({ "template": "Infantry Division", "location": 101, "nameOrder": 2, "startExperienceFactor": 0.5, "startEquipmentFactor": 1 })
}

fn fleet_value() -> Value {
    json!({ "name": "Second Fleet", "navalBase": 200, "taskForces": [{ "name": "Escort", "location": 300, "ships": [{ "name": "Beta", "definition": "destroyer", "equipment": [{ "equipment": "ship_hull_2", "owner": "TST", "amount": 1, "versionName": "Mk 1" }], "prideOfTheFleet": true }] }] })
}

#[test]
fn adds_a_template_after_the_last_one_and_reports_its_width() {
    let result = plan_in(FILE, json!({ "operation": "add", "kind": "division_template", "template": armor_template() })).unwrap();
    let width = result.template.clone().unwrap();
    assert_eq!((width.regiments, width.support, width.combat_width, width.columns), (2, 1, 4.0, 2));
    let expected = FILE.replace(
        "\t}\n}\n\nunits = {",
        "\t}\n}\ndivision_template = {\n\tname = \"Armored Division\"\n\tdivision_names_group = TST_01\n\tregiments = {\n\t\tarmor = {\n\t\t\tx = 0\n\t\t\ty = 0\n\t\t}\n\t\tarmor = {\n\t\t\tx = 1\n\t\t\ty = 0\n\t\t}\n\t}\n\tsupport = {\n\t\tengineer = {\n\t\t\tx = 0\n\t\t\ty = 0\n\t\t}\n\t}\n}\n\nunits = {",
    );
    assert_eq!(String::from_utf8(result.bytes.clone()).unwrap(), expected);
    assert_eq!(result.untouched_definitions, 5);
    assert_eq!(result.to_json()["template"]["combatWidth"], 4.0);
}

#[test]
fn adds_a_division_after_the_last_division_a_fleet_after_the_last_fleet() {
    let added = text(plan_in(FILE, json!({ "operation": "add", "kind": "division", "division": division_value() })));
    let division = "\tdivision = {\n\t\tdivision_name = {\n\t\t\tis_name_ordered = yes\n\t\t\tname_order = 2\n\t\t}\n\t\tlocation = 101\n\t\tdivision_template = \"Infantry Division\"\n\t\tstart_experience_factor = 0.5\n\t\tstart_equipment_factor = 1\n\t}\n";
    assert_eq!(added, FILE.replace("\t# the home fleet\n", &format!("{division}\t# the home fleet\n")));
    let fleet = text(plan_in(FILE, json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() })));
    assert!(fleet.contains("\t\t}\n\t}\n\tfleet = {\n\t\tname = \"Second Fleet\"\n\t\tnaval_base = 200\n"));
    assert!(fleet.contains("\t\t\t\tship = {\n") || fleet.contains("\t\t\tship = {\n\t\t\t\tname = \"Beta\"\n\t\t\t\tdefinition = destroyer\n"));
    assert!(fleet.contains("pride_of_the_fleet = yes") && fleet.contains("version_name = \"Mk 1\""));
    assert!(fleet.ends_with(
        "\t}\n}\n\nair_wings = {\n\t10 = {\n\t\tfighter_equipment_1 = { owner = \"TST\" amount = 20 }\n\t}\n}\n\ninstant_effect = { add_ideas = test_idea }\n"
    ));
}

#[test]
fn adds_air_wings_inside_the_block() {
    let wings = json!({ "location": "11", "equipment": [{ "equipment": "fighter_equipment_2", "owner": "TST", "amount": 30 }] });
    let added = text(plan_in(FILE, json!({ "operation": "add", "kind": "air_wings", "airWings": wings })));
    assert!(added.contains("\t10 = {\n\t\tfighter_equipment_1 = { owner = \"TST\" amount = 20 }\n\t}\n\t11 = {\n\t\tfighter_equipment_2 = {\n\t\t\towner = TST\n\t\t\tamount = 30\n\t\t}\n\t}\n}\n"));
    // a carrier is addressed by its ship name
    let carrier = json!({ "location": "carrier_one", "equipment": [{ "equipment": "fighter_equipment_1", "owner": "TST", "amount": 5 }] });
    assert!(text(plan_in(FILE, json!({ "operation": "add", "kind": "air_wings", "airWings": carrier }))).contains("\tcarrier_one = {"));
}

#[test]
fn replaces_exactly_one_block() {
    let replaced = text(plan_in(
        FILE,
        json!({ "operation": "replace", "kind": "division_template", "template": { "name": "Infantry Division", "regiments": [{ "unit": "infantry", "x": 0, "y": 0 }] } }),
    ));
    assert!(replaced.starts_with("# Orders of battle of the test mod\ndivision_template = {\n\tname = \"Infantry Division\"\n\tregiments = {\n\t\tinfantry = {\n\t\t\tx = 0\n\t\t\ty = 0\n\t\t}\n\t}\n}\n\nunits = {"));
    let division = json!({ "operation": "replace", "kind": "division", "select": { "template": "Infantry Division", "location": 100 }, "division": { "template": "Infantry Division", "location": 101 } });
    let replaced = text(plan_in(FILE, division));
    assert!(replaced.contains("\tdivision = {\n\t\tlocation = 101\n\t\tdivision_template = \"Infantry Division\"\n\t}\n\t# the home fleet\n"));
    let fleet =
        text(plan_in(FILE, json!({ "operation": "replace", "kind": "fleet", "target": "First Fleet", "fleet": { "name": "First Fleet", "navalBase": 200 } })));
    assert!(fleet.contains("\t# the home fleet\n\tfleet = {\n\t\tname = \"First Fleet\"\n\t\tnaval_base = 200\n\t}\n}\n"));
    let wings = json!({ "location": "10", "equipment": [{ "equipment": "fighter_equipment_2", "owner": "TST", "amount": 9 }] });
    let air = text(plan_in(FILE, json!({ "operation": "replace", "kind": "air_wings", "airWings": wings })));
    assert!(air.contains("\t10 = {\n\t\tfighter_equipment_2 = {\n\t\t\towner = TST\n\t\t\tamount = 9\n\t\t}\n\t}\n}\n"));
}

#[test]
fn a_replace_refuses_to_drop_a_key_it_cannot_write_back() {
    let template = json!({ "operation": "replace", "kind": "division_template", "template": { "name": "Infantry Division", "regiments": [{ "unit": "infantry", "x": 0, "y": 0 }] } });
    for (from, to, key) in [
        ("\tdivision_names_group = TST_01\n", "\tdivision_names_group = TST_01\n\tpriority = 2\n", "priority"),
        ("\tdivision_names_group = TST_01\n", "\tdivision_names_group = TST_01\n\tis_locked = yes\n", "is_locked"),
        ("\t\tinfantry = { x = 0 y = 0 }\n", "\t\tinfantry = { x = 0 y = 0 override_model = x }\n", "regiments.infantry.override_model"),
    ] {
        let Err(error) = plan_in(&FILE.replacen(from, to, 1), template.clone()) else { panic!("refused") };
        assert_eq!(error.code, "OOB_WRITE_LAYOUT_UNSUPPORTED");
        assert!(error.message.contains(&format!("`{key}`")), "{}", error.message);
    }
    let with_creator = FILE.replace("{ owner = \"TST\" amount = 20 }", "{ owner = \"TST\" creator = \"TST\" amount = 20 }");
    let wings = json!({ "location": "10", "equipment": [{ "equipment": "fighter_equipment_2", "owner": "TST", "amount": 9 }] });
    assert_eq!(code(plan_in(&with_creator, json!({ "operation": "replace", "kind": "air_wings", "airWings": wings }))), "OOB_WRITE_LAYOUT_UNSUPPORTED");
    let flagship = FILE.replace("definition = destroyer", "definition = destroyer start_experience_factor = 0.5");
    let fleet = json!({ "operation": "replace", "kind": "fleet", "target": "First Fleet", "fleet": { "name": "First Fleet", "navalBase": 200 } });
    assert_eq!(code(plan_in(&flagship, fleet.clone())), "OOB_WRITE_LAYOUT_UNSUPPORTED");
    // Removing the block is still allowed: nothing is rewritten.
    let remove = json!({ "operation": "remove", "kind": "fleet", "target": "First Fleet" });
    assert!(plan_in(&flagship, remove).is_ok());
    // The keys it can write back do not block a replace.
    assert!(plan_in(FILE, fleet).is_ok());
}

#[test]
fn add_then_remove_gives_back_the_original_bytes() {
    let cases = [
        (
            json!({ "operation": "add", "kind": "division_template", "template": armor_template() }),
            json!({ "operation": "remove", "kind": "division_template", "target": "Armored Division" }),
        ),
        (
            json!({ "operation": "add", "kind": "division", "division": division_value() }),
            json!({ "operation": "remove", "kind": "division", "select": { "template": "Infantry Division", "location": 101 } }),
        ),
        (json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() }), json!({ "operation": "remove", "kind": "fleet", "target": "Second Fleet" })),
        (
            json!({ "operation": "add", "kind": "air_wings", "airWings": { "location": "11", "equipment": [{ "equipment": "fighter_equipment_2", "owner": "TST", "amount": 3 }] } }),
            json!({ "operation": "remove", "kind": "air_wings", "target": "11" }),
        ),
    ];
    for (add, remove) in cases {
        let added = plan_in(FILE, add).unwrap();
        let removed = plan_oob_write(&added.bytes, PATH, &input(remove), &facts()).unwrap();
        assert_eq!(String::from_utf8(removed.bytes).unwrap(), FILE);
    }
}

#[test]
fn removes_a_block_with_its_line_and_keeps_the_comment_of_its_neighbour() {
    let removed = text(plan_in(FILE, json!({ "operation": "remove", "kind": "fleet", "target": "First Fleet" })));
    assert!(removed.contains("\t\tstart_experience_factor = 0.2\n\t}\n\t# the home fleet\n}\n"));
    let removed = text(plan_in(
        FILE,
        json!({ "operation": "remove", "kind": "division", "select": { "template": "Infantry Division", "location": 100, "nameOrder": 1 } }),
    ));
    assert!(removed.contains("units = {\n\t# the home fleet\n\tfleet = {"));
}

#[test]
fn makes_a_new_file_in_the_game_layout_for_every_kind() {
    let new = |value: Value| String::from_utf8(plan_new_oob_file(PATH, &input(value), &facts()).unwrap().bytes).unwrap();
    let simple = json!({ "name": "Garrison", "regiments": [{ "unit": "infantry", "x": 0, "y": 0 }] });
    assert_eq!(
        new(json!({ "operation": "add", "kind": "division_template", "template": simple })),
        "division_template = {\n\tname = \"Garrison\"\n\tregiments = {\n\t\tinfantry = {\n\t\t\tx = 0\n\t\t\ty = 0\n\t\t}\n\t}\n}\n"
    );
    assert_eq!(
        new(
            json!({ "operation": "add", "kind": "air_wings", "airWings": { "location": "10", "equipment": [{ "equipment": "fighter_equipment_1", "owner": "TST", "amount": 2 }] } })
        ),
        "air_wings = {\n\t10 = {\n\t\tfighter_equipment_1 = {\n\t\t\towner = TST\n\t\t\tamount = 2\n\t\t}\n\t}\n}\n"
    );
    // A division needs a template this file or the country has, so a new file takes one from the country.
    let mut known = facts();
    known.templates = Some(["Infantry Division".to_string()].into());
    let result = plan_new_oob_file(PATH, &input(json!({ "operation": "add", "kind": "division", "division": division_value() })), &known).unwrap();
    assert!(String::from_utf8(result.bytes).unwrap().starts_with("units = {\n\tdivision = {\n"));
    assert_eq!(code(plan_new_oob_file(PATH, &input(json!({ "operation": "remove", "kind": "fleet", "target": "x" })), &facts())), "OOB_WRITE_FILE_NOT_FOUND");
}

#[test]
fn keeps_crlf_the_byte_order_mark_and_windows_1252() {
    let crlf = format!("\u{feff}{}", FILE.replace('\n', "\r\n"));
    let added = plan_oob_write(crlf.as_bytes(), PATH, &input(json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() })), &facts()).unwrap();
    assert!(added.bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    let text = String::from_utf8(added.bytes.clone()).unwrap();
    assert_eq!(text.replace("\r\n", "").matches(['\r', '\n']).count(), 0);
    let removed = plan_oob_write(&added.bytes, PATH, &input(json!({ "operation": "remove", "kind": "fleet", "target": "Second Fleet" })), &facts()).unwrap();
    assert_eq!(removed.bytes, crlf.as_bytes());
    let mut latin = FILE.as_bytes().to_vec();
    latin.extend_from_slice(b"# Gro\xDF\n");
    let added = plan_oob_write(&latin, PATH, &input(json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() })), &facts()).unwrap();
    assert!(added.bytes.windows(4).any(|w| w == b"Gro\xDF"));
    let mut fleet = fleet_value();
    fleet["name"] = json!("Flotte \u{4e2d}");
    assert_eq!(
        code(plan_oob_write(&latin, PATH, &input(json!({ "operation": "add", "kind": "fleet", "fleet": fleet })), &facts())),
        "SOURCE_ENCODING_UNREPRESENTABLE"
    );
    let mut lossy = FILE.as_bytes().to_vec();
    lossy.extend_from_slice(b"# \x81\n");
    assert_eq!(
        code(plan_oob_write(&lossy, PATH, &input(json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() })), &facts())),
        "SOURCE_ENCODING_NOT_ROUND_TRIPPABLE"
    );
}

#[test]
fn a_file_without_units_or_a_trailing_line_break_gets_a_block_at_the_end() {
    let only_template = FILE.split("\nunits = {").next().unwrap().trim_end().to_string();
    let added = text(plan_in(&only_template, json!({ "operation": "add", "kind": "division", "division": division_value() })));
    assert!(added.contains("\t}\n}\n\nunits = {\n\tdivision = {\n"));
    assert_eq!(plan_in(&only_template, json!({ "operation": "add", "kind": "division", "division": division_value() })).unwrap().untouched_definitions, 1);
}

#[test]
fn refuses_what_the_mod_does_not_define() {
    let add = |kind: &str, key: &str, value: Value| json!({ "operation": "add", "kind": kind, key: value });
    let mut template = armor_template();
    template["regiments"][0]["unit"] = json!("tank_of_dreams");
    assert_eq!(code(plan_in(FILE, add("division_template", "template", template))), "OOB_WRITE_SUB_UNIT_UNKNOWN");
    let mut template = armor_template();
    template["support"][0]["unit"] = json!("armor");
    assert_eq!(code(plan_in(FILE, add("division_template", "template", template))), "OOB_WRITE_SUB_UNIT_SECTION");
    let mut template = armor_template();
    template["regiments"][1] = json!({ "unit": "armor", "x": 0, "y": 0 });
    assert_eq!(code(plan_in(FILE, add("division_template", "template", template))), "OOB_WRITE_SLOT_INVALID");
    let mut template = armor_template();
    template["regiments"][1] = json!({ "unit": "armor", "x": 5, "y": 0 });
    assert_eq!(code(plan_in(FILE, add("division_template", "template", template))), "OOB_WRITE_SLOT_INVALID");
    let mut division = division_value();
    division["location"] = json!(999);
    assert_eq!(code(plan_in(FILE, add("division", "division", division))), "OOB_WRITE_PROVINCE_UNKNOWN");
    let mut division = division_value();
    division["location"] = json!(300);
    assert_eq!(code(plan_in(FILE, add("division", "division", division))), "OOB_WRITE_PROVINCE_NOT_LAND");
    let mut division = division_value();
    division["template"] = json!("No Such Template");
    assert_eq!(code(plan_in(FILE, add("division", "division", division))), "OOB_WRITE_TEMPLATE_UNKNOWN");
    let mut division = division_value();
    division["forceEquipmentVariants"] = json!([{ "equipment": "nothing_1", "owner": "TST", "amount": 1 }]);
    assert_eq!(code(plan_in(FILE, add("division", "division", division))), "OOB_WRITE_EQUIPMENT_UNKNOWN");
    let mut fleet = fleet_value();
    fleet["navalBase"] = json!(100);
    assert_eq!(code(plan_in(FILE, add("fleet", "fleet", fleet))), "OOB_WRITE_PROVINCE_NOT_NAVAL");
    let mut fleet = fleet_value();
    fleet["taskForces"][0]["location"] = json!(400);
    assert_eq!(code(plan_in(FILE, add("fleet", "fleet", fleet))), "OOB_WRITE_PROVINCE_NOT_NAVAL");
    let mut fleet = fleet_value();
    fleet["taskForces"][0]["ships"][0]["definition"] = json!("galleon");
    assert_eq!(code(plan_in(FILE, add("fleet", "fleet", fleet))), "OOB_WRITE_SUB_UNIT_UNKNOWN");
    let mut fleet = fleet_value();
    fleet["taskForces"][0]["ships"][0]["equipment"][0]["equipment"] = json!("ship_hull_9");
    assert_eq!(code(plan_in(FILE, add("fleet", "fleet", fleet))), "OOB_WRITE_EQUIPMENT_UNKNOWN");
    let wings = |location: &str, equipment: &str| json!({ "location": location, "equipment": [{ "equipment": equipment, "owner": "TST", "amount": 1 }] });
    assert_eq!(code(plan_in(FILE, add("air_wings", "airWings", wings("99", "fighter_equipment_1")))), "OOB_WRITE_STATE_UNKNOWN");
    assert_eq!(code(plan_in(FILE, add("air_wings", "airWings", wings("11", "infantry_equipment_1")))), "OOB_WRITE_EQUIPMENT_UNKNOWN");
}

#[test]
fn warns_about_an_unknown_names_group_and_still_plans() {
    let mut template = armor_template();
    template["divisionNamesGroup"] = json!("NOT_DEFINED");
    let result = plan_in(FILE, json!({ "operation": "add", "kind": "division_template", "template": template })).unwrap();
    assert_eq!(result.warnings[0].0, "OOB_WRITE_NAMES_GROUP_UNKNOWN");
}

#[test]
fn refuses_what_it_cannot_find_or_place() {
    assert_eq!(
        code(plan_in(
            FILE,
            json!({ "operation": "add", "kind": "division_template", "template": { "name": "Infantry Division", "regiments": [{ "unit": "infantry", "x": 0, "y": 0 }] } })
        )),
        "OOB_WRITE_DUPLICATE"
    );
    assert_eq!(
        code(plan_in(FILE, json!({ "operation": "add", "kind": "fleet", "fleet": { "name": "First Fleet", "navalBase": 200 } }))),
        "OOB_WRITE_DUPLICATE"
    );
    assert_eq!(
        code(plan_in(
            FILE,
            json!({ "operation": "add", "kind": "air_wings", "airWings": { "location": "10", "equipment": [{ "equipment": "fighter_equipment_1", "owner": "TST", "amount": 1 }] } })
        )),
        "OOB_WRITE_DUPLICATE"
    );
    assert_eq!(code(plan_in(FILE, json!({ "operation": "remove", "kind": "fleet", "target": "Nope" }))), "OOB_WRITE_NOT_FOUND");
    assert_eq!(code(plan_in(FILE, json!({ "operation": "remove", "kind": "division_template", "target": "Nope" }))), "OOB_WRITE_NOT_FOUND");
    assert_eq!(
        code(plan_in(FILE, json!({ "operation": "remove", "kind": "division", "select": { "template": "Infantry Division", "location": 5 } }))),
        "OOB_WRITE_NOT_FOUND"
    );
    assert_eq!(code(plan_in(FILE, json!({ "operation": "remove", "kind": "air_wings", "target": "55" }))), "OOB_WRITE_NOT_FOUND");
    assert_eq!(code(plan_in(FILE, json!({ "operation": "remove", "kind": "division_template", "target": "Infantry Division" }))), "OOB_WRITE_TEMPLATE_IN_USE");
    let mut elsewhere = facts();
    elsewhere.template_users = vec!["history/units/other.txt".into()];
    let unused = FILE.replace("\"Infantry Division\"\n\t\tstart", "\"Other\"\n\t\tstart");
    let remove = input(json!({ "operation": "remove", "kind": "division_template", "target": "Infantry Division" }));
    assert!(plan_oob_write(unused.as_bytes(), PATH, &remove, &facts()).is_ok());
    assert_eq!(plan_oob_write(unused.as_bytes(), PATH, &remove, &elsewhere).unwrap_err().code, "OOB_WRITE_TEMPLATE_IN_USE");
    // The template belongs to the country's other file.
    let mut country = facts();
    country.templates = Some(["Garrison".to_string()].into());
    let garrison = input(json!({ "operation": "remove", "kind": "division_template", "target": "Garrison" }));
    assert_eq!(plan_oob_write(FILE.as_bytes(), PATH, &garrison, &country).unwrap_err().code, "OOB_WRITE_NOT_FOUND");
    let add = input(
        json!({ "operation": "add", "kind": "division_template", "template": { "name": "Garrison", "regiments": [{ "unit": "infantry", "x": 0, "y": 0 }] } }),
    );
    assert_eq!(plan_oob_write(FILE.as_bytes(), PATH, &add, &country).unwrap_err().code, "OOB_WRITE_TEMPLATE_DUPLICATE");
    // two divisions that match the selector are never guessed between
    let twice =
        FILE.replace("\t# the home fleet", "\tdivision = {\n\t\tlocation = 100\n\t\tdivision_template = \"Infantry Division\"\n\t}\n\t# the home fleet");
    let select = json!({ "operation": "remove", "kind": "division", "select": { "template": "Infantry Division", "location": 100 } });
    assert_eq!(code(plan_in(&twice, select)), "OOB_WRITE_SELECTOR_AMBIGUOUS");
    let narrowed = json!({ "operation": "remove", "kind": "division", "select": { "template": "Infantry Division", "location": 100, "nameOrder": 1 } });
    assert!(plan_in(&twice, narrowed).is_ok());
}

#[test]
fn refuses_unsafe_layouts() {
    let two_units = format!("{FILE}units = {{\n}}\n");
    assert_eq!(code(plan_in(&two_units, json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() }))), "OOB_WRITE_LAYOUT_UNSUPPORTED");
    assert_eq!(code(plan_in(&two_units, json!({ "operation": "add", "kind": "division", "division": division_value() }))), "OOB_WRITE_LAYOUT_UNSUPPORTED");
    let two_air = format!("{FILE}air_wings = {{\n}}\n");
    let wings = json!({ "location": "11", "equipment": [{ "equipment": "fighter_equipment_1", "owner": "TST", "amount": 1 }] });
    assert_eq!(code(plan_in(&two_air, json!({ "operation": "add", "kind": "air_wings", "airWings": wings }))), "OOB_WRITE_LAYOUT_UNSUPPORTED");
    let shared = FILE.replace("\t}\n}\n\nair_wings", "\t} }\n\nair_wings");
    assert_eq!(code(plan_in(&shared, json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() }))), "OOB_WRITE_LAYOUT_UNSUPPORTED");
    let one_line = "units = { }\n";
    assert_eq!(code(plan_in(one_line, json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() }))), "OOB_WRITE_LAYOUT_UNSUPPORTED");
    assert_eq!(code(plan_in("units = {\n\tfleet = {", json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() }))), "OOB_WRITE_SOURCE_INVALID");
}

#[test]
fn refuses_a_malformed_input() {
    let template = || armor_template();
    let cases: Vec<(Value, &str)> = vec![
        (json!({ "operation": "add", "kind": "division_template" }), "OOB_WRITE_INPUT_INVALID"),
        (json!({ "operation": "add", "kind": "fleet", "template": template() }), "OOB_WRITE_INPUT_INVALID"),
        (json!({ "operation": "remove", "kind": "fleet", "target": "First Fleet", "fleet": fleet_value() }), "OOB_WRITE_INPUT_INVALID"),
        (json!({ "operation": "remove", "kind": "fleet" }), "OOB_WRITE_INPUT_INVALID"),
        (json!({ "operation": "replace", "kind": "fleet", "target": "Other", "fleet": fleet_value() }), "OOB_WRITE_INPUT_INVALID"),
        (json!({ "operation": "remove", "kind": "division" }), "OOB_WRITE_SELECTOR_REQUIRED"),
        (json!({ "operation": "remove", "kind": "fleet", "target": "First Fleet", "select": { "template": "a", "location": 1 } }), "OOB_WRITE_INPUT_INVALID"),
        (
            json!({ "operation": "add", "kind": "division_template", "template": { "name": "Bad \"Name\"", "regiments": [{ "unit": "infantry", "x": 0, "y": 0 }] } }),
            "OOB_WRITE_NAME_INVALID",
        ),
        (json!({ "operation": "add", "kind": "division_template", "template": { "name": "Empty", "regiments": [] } }), "OOB_WRITE_TEMPLATE_EMPTY"),
        (
            json!({ "operation": "add", "kind": "division_template", "template": { "name": "Odd", "regiments": [{ "unit": "bad unit", "x": 0, "y": 0 }] } }),
            "OOB_WRITE_ID_INVALID",
        ),
        (
            json!({ "operation": "add", "kind": "division", "division": { "template": "Infantry Division", "location": 100, "startExperienceFactor": 1.5 } }),
            "OOB_WRITE_FACTOR_INVALID",
        ),
        (
            json!({ "operation": "add", "kind": "air_wings", "airWings": { "location": "10", "equipment": [{ "equipment": "fighter_equipment_1", "owner": "tst", "amount": 1 }] } }),
            "OOB_WRITE_OWNER_INVALID",
        ),
        (
            json!({ "operation": "add", "kind": "air_wings", "airWings": { "location": "10", "equipment": [{ "equipment": "fighter_equipment_1", "owner": "TST", "amount": 0 }] } }),
            "OOB_WRITE_AMOUNT_INVALID",
        ),
        (json!({ "operation": "add", "kind": "air_wings", "airWings": { "location": "10", "equipment": [] } }), "OOB_WRITE_AIR_WINGS_EMPTY"),
    ];
    for (value, expected) in cases {
        assert_eq!(code(plan_in(FILE, value.clone())), expected, "{value}");
    }
    assert!(serde_json::from_value::<OobWriteInput>(json!({ "operation": "add", "kind": "fleet", "body": "x = y" })).is_err());
    assert!(serde_json::from_value::<OobWriteInput>(json!({ "operation": "add", "kind": "ship" })).is_err());
}

#[test]
fn a_replan_of_an_applied_edit_is_refused_not_repeated() {
    let add = json!({ "operation": "add", "kind": "fleet", "fleet": fleet_value() });
    let once = plan_in(FILE, add.clone()).unwrap();
    assert_eq!(code(plan_oob_write(&once.bytes, PATH, &input(add), &facts())), "OOB_WRITE_DUPLICATE");
}

const HISTORY: &str = "# history\ncapital = 1\noob = \"old_oob\"\n1936.1.1 = {\n\tset_politics = { ruling_party = neutrality }\n}\n";

#[test]
fn wires_the_oob_line_of_a_country_history() {
    let changed = plan_wire_oob(HISTORY.as_bytes(), "history/countries/TST - Test.txt", "test").unwrap();
    assert_eq!(String::from_utf8(changed.bytes).unwrap(), HISTORY.replace("old_oob", "test"));
    assert_eq!(changed.previous.as_deref(), Some("old_oob"));
    let same = plan_wire_oob(HISTORY.as_bytes(), "h.txt", "old_oob").unwrap();
    assert!(same.edit.is_none() && same.bytes == HISTORY.as_bytes());
    let absent = HISTORY.replace("oob = \"old_oob\"\n", "");
    assert_eq!(String::from_utf8(plan_wire_oob(absent.as_bytes(), "h.txt", "test").unwrap().bytes).unwrap(), HISTORY.replace("old_oob", "test"));
    let keyed = HISTORY.replace("oob =", "OOB =");
    assert_eq!(String::from_utf8(plan_wire_oob(keyed.as_bytes(), "h.txt", "test").unwrap().bytes).unwrap(), keyed.replace("old_oob", "test"));
    let empty = plan_wire_oob(b"", "h.txt", "test").unwrap();
    assert_eq!(empty.bytes, b"oob = \"test\"\n");
    let crlf = HISTORY.replace('\n', "\r\n");
    assert!(
        String::from_utf8(plan_wire_oob(crlf.replace("oob = \"old_oob\"\r\n", "").as_bytes(), "h.txt", "t").unwrap().bytes)
            .unwrap()
            .contains("capital = 1\r\noob = \"t\"\r\n")
    );
}

#[test]
fn refuses_to_wire_what_is_not_clear() {
    let twice = format!("{HISTORY}oob = \"again\"\n");
    assert_eq!(plan_wire_oob(twice.as_bytes(), "h.txt", "t").unwrap_err().code, "OOB_WRITE_WIRE_AMBIGUOUS");
    let dated = "capital = 1\n1936.1.1 = {\n\toob = \"in_date\"\n}\n";
    assert_eq!(plan_wire_oob(dated.as_bytes(), "h.txt", "t").unwrap_err().code, "OOB_WRITE_WIRE_IN_DATE_BLOCK");
    assert_eq!(plan_wire_oob(b"capital = {", "h.txt", "t").unwrap_err().code, "OOB_WRITE_SOURCE_INVALID");
    assert_eq!(plan_wire_oob(HISTORY.as_bytes(), "h.txt", "a\"b").unwrap_err().code, "OOB_WRITE_FILE_INVALID");
}

#[test]
fn a_plan_goes_through_the_applier_and_a_stale_source_is_refused() {
    use hoi4_core::plan::{FileChange, PlanApplier, RewritePlan};
    use hoi4_core::testing::MemoryApplier;
    let applier = MemoryApplier::new([("a.txt".to_string(), FILE.as_bytes().to_vec())]);
    let result =
        plan_oob_write(FILE.as_bytes(), "a.txt", &input(json!({ "operation": "remove", "kind": "fleet", "target": "First Fleet" })), &facts()).unwrap();
    let rewrite = |before: &[u8]| RewritePlan {
        workspace_id: "w".into(),
        operation_kind: "oob-write".into(),
        changes: vec![FileChange { path: "a.txt".into(), before_sha256: Some(hoi4_core::canonical::sha256_hex(before)), after: Some(result.bytes.clone()) }],
        diagnostics: Vec::new(),
    };
    assert_eq!(applier.apply(&rewrite(b"other")).unwrap_err().code, "TRANSACTION_STALE");
    assert!(applier.apply(&rewrite(FILE.as_bytes())).is_ok());
    assert_eq!(applier.read("a.txt").unwrap(), result.bytes);
}
