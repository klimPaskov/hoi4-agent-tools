use serde_json::json;

use super::generate::{GraphicalCulture, HistorySpec, Politics, Popularity, Rgb, TechnologyLevel};
use super::*;

fn input(operation: Operation, target: Target) -> CountryWriteInput {
    CountryWriteInput {
        operation,
        target,
        tag: "NEW".into(),
        country_file: None,
        graphical_culture: None,
        color: None,
        color_ui: None,
        history: None,
        bookmark: None,
        known: Known::default(),
    }
}

fn culture() -> GraphicalCulture {
    GraphicalCulture { gfx: "western_european_gfx".into(), two_d: "western_european_2d".into() }
}

fn history() -> HistorySpec {
    HistorySpec {
        capital: Some(3),
        politics: Some(Politics { ruling_party: "neutrality".into(), last_election: None, election_frequency: None, elections_allowed: None }),
        popularities: Some(vec![Popularity { ideology: "neutrality".into(), value: 60 }, Popularity { ideology: "democratic".into(), value: 40 }]),
        ..HistorySpec::default()
    }
}

fn run(bytes: Option<&str>, i: &CountryWriteInput) -> WriteResult<CountryWritePlan> {
    plan_country_write(bytes.map(str::as_bytes), "f.txt", i)
}

fn text(bytes: Option<&str>, i: &CountryWriteInput) -> String {
    String::from_utf8(run(bytes, i).unwrap().bytes).unwrap()
}

fn code(bytes: Option<&str>, i: &CountryWriteInput) -> String {
    run(bytes, i).err().map_or("NO_ERROR".into(), |e| e.code)
}

#[test]
fn adds_updates_and_removes_a_tag_line() {
    let mut add = input(Operation::Add, Target::Tags);
    add.country_file = Some("countries/NEW - New.txt".into());
    let file = "# tags\r\nONE = \"countries/One.txt\"\r\n";
    let added = text(Some(file), &add);
    assert_eq!(added, "# tags\r\nONE = \"countries/One.txt\"\r\nNEW = \"countries/NEW - New.txt\"\r\n");
    assert_eq!(text(Some("ONE = \"countries/One.txt\""), &add), "ONE = \"countries/One.txt\"\nNEW = \"countries/NEW - New.txt\"");
    assert_eq!(text(None, &add), "NEW = \"countries/NEW - New.txt\"\n");
    let mut update = input(Operation::Update, Target::Tags);
    update.country_file = Some("countries/NEW - Renamed.txt".into());
    assert_eq!(text(Some(&added), &update), added.replace("New.txt", "Renamed.txt"));
    assert_eq!(run(Some(&added), &input(Operation::Update, Target::Tags)).unwrap().action, "unchanged");
    assert_eq!(text(Some(&added), &input(Operation::Remove, Target::Tags)), file);
}

#[test]
fn refuses_tags_it_must_not_add() {
    let mut add = input(Operation::Add, Target::Tags);
    add.country_file = Some("countries/NEW.txt".into());
    assert_eq!(code(Some("dynamic_tags = yes\nD01 = \"countries/D01.txt\"\n"), &add), "COUNTRY_WRITE_TAG_FILE_DYNAMIC");
    assert_eq!(code(Some("NEW = \"countries/x.txt\"\n"), &add), "COUNTRY_WRITE_TAG_EXISTS");
    for tag in ["new", "1AB", "NE", "NEWS", "N_W"] {
        add.tag = tag.into();
        assert_eq!(code(None, &add), "COUNTRY_WRITE_TAG_INVALID", "{tag}");
    }
    for tag in ["D00", "D42", "D99", "CON", "NUL"] {
        add.tag = tag.into();
        assert_eq!(code(None, &add), "COUNTRY_WRITE_TAG_RESERVED", "{tag}");
    }
    add.tag = "TAG".into();
    add.known.reserved_names = vec!["tag".into(), "and".into(), "not".into()];
    let error = run(None, &add).unwrap_err();
    assert_eq!(error.code, "COUNTRY_WRITE_TAG_RESERVED");
    assert_eq!(error.details["reserved"], json!({ "dynamic": "D00-D99", "deviceNames": ["AUX", "CON", "NUL", "PRN"], "scriptNames": ["AND", "NOT", "TAG"] }));
    // A background job keeps only the code and the message, so the list is in the message too.
    assert!(error.message.ends_with("Reserved: D00-D99, AUX, CON, NUL, PRN, AND, NOT, TAG"), "{}", error.message);
    add.tag = "ONE".into();
    add.known.tags = vec!["ONE".into()];
    assert_eq!(code(None, &add), "COUNTRY_WRITE_TAG_EXISTS");
    assert_eq!(code(Some("ONE = x\n"), &input(Operation::Remove, Target::Tags)), "COUNTRY_WRITE_TAG_NOT_FOUND");
    assert_eq!(code(None, &input(Operation::Remove, Target::Tags)), "COUNTRY_WRITE_FILE_NOT_FOUND");
    let mut update = input(Operation::Update, Target::Tags);
    update.country_file = Some("countries/x.txt".into());
    assert_eq!(code(Some("NEW = a\nNEW = b\n"), &update), "COUNTRY_WRITE_LAYOUT_UNSUPPORTED");
    update.country_file = Some("../x.txt".into());
    assert_eq!(code(Some("NEW = a\n"), &update), "COUNTRY_WRITE_VALUE_INVALID");
    assert_eq!(code(None, &input(Operation::Add, Target::Tags)), "COUNTRY_WRITE_FIELD_REQUIRED");
}

#[test]
fn creates_and_updates_the_country_file() {
    let mut add = input(Operation::Add, Target::Country);
    add.graphical_culture = Some(culture());
    add.color = Some(Rgb { r: 1, g: 2, b: 3 });
    let created = text(None, &add);
    assert_eq!(created, "graphical_culture = western_european_gfx\ngraphical_culture_2d = western_european_2d\n\ncolor = { 1 2 3 }\n");
    assert_eq!(code(Some(&created), &add), "COUNTRY_WRITE_FILE_EXISTS");
    let mut update = input(Operation::Update, Target::Country);
    update.color = Some(Rgb { r: 9, g: 8, b: 7 });
    update.graphical_culture = Some(GraphicalCulture { gfx: "asian_gfx".into(), two_d: "asian_2d".into() });
    let file =
        "# keep\ngraphical_culture = western_european_gfx # 3d\ngraphical_culture_2d = western_european_2d\ncolor = rgb { 1 2 3 }\nunknown_field = { a b }\n";
    assert_eq!(
        text(Some(file), &update),
        "# keep\ngraphical_culture = asian_gfx # 3d\ngraphical_culture_2d = asian_2d\ncolor = { 9 8 7 }\nunknown_field = { a b }\n"
    );
    assert_eq!(text(Some("graphical_culture = a_gfx\n"), &update), "graphical_culture = asian_gfx\ngraphical_culture_2d = asian_2d\ncolor = { 9 8 7 }\n");
    let removed = run(Some(file), &input(Operation::Remove, Target::Country)).unwrap();
    assert_eq!((removed.action, removed.bytes.len()), ("delete", 0));
    assert_eq!(code(None, &input(Operation::Update, Target::Country)), "COUNTRY_WRITE_FILE_NOT_FOUND");
}

#[test]
fn checks_cultures_against_the_game() {
    let mut add = input(Operation::Add, Target::Country);
    add.color = Some(Rgb { r: 1, g: 2, b: 3 });
    add.known.cultures = vec!["western_european_gfx".into(), "western_european_2d".into()];
    add.graphical_culture = Some(GraphicalCulture { gfx: "martian_gfx".into(), two_d: "western_european_2d".into() });
    let error = run(None, &add).unwrap_err();
    assert_eq!(error.code, "COUNTRY_WRITE_CULTURE_UNKNOWN");
    assert_eq!(error.details["known"], json!(["western_european_gfx"]));
    add.graphical_culture = Some(GraphicalCulture { gfx: "western_european_2d".into(), two_d: "western_european_2d".into() });
    assert_eq!(code(None, &add), "COUNTRY_WRITE_CULTURE_UNKNOWN");
    add.graphical_culture = Some(culture());
    assert_eq!(code(None, &add), "NO_ERROR");
}

#[test]
fn adds_and_updates_colours() {
    let mut add = input(Operation::Add, Target::Colors);
    add.color = Some(Rgb { r: 1, g: 2, b: 3 });
    let file = "#reload countrycolors\r\n\r\nONE = {\r\n\tcolor = HSV { 0.1 0.15 0.4 }\r\n\tcolor_ui = rgb { 138 155 116 }\r\n}\r\n";
    let added = text(Some(file), &add);
    assert_eq!(added, format!("{file}NEW = {{ color = rgb {{ 1 2 3 }} color_ui = rgb {{ 1 2 3 }} }}\r\n"));
    assert_eq!(code(Some(&added), &add), "COUNTRY_WRITE_TAG_EXISTS");
    let mut update = input(Operation::Update, Target::Colors);
    update.tag = "ONE".into();
    update.color = Some(Rgb { r: 4, g: 5, b: 6 });
    assert_eq!(text(Some(file), &update), file.replace("HSV { 0.1 0.15 0.4 }", "rgb { 4 5 6 }"));
    update.tag = "NEW".into();
    update.color = None;
    update.color_ui = Some(Rgb { r: 7, g: 7, b: 7 });
    assert_eq!(text(Some(&added), &update), added.replace("color_ui = rgb { 1 2 3 }", "color_ui = rgb { 7 7 7 }"));
    assert_eq!(text(Some("NEW = { color = rgb { 1 2 3 } }\n"), &update), "NEW = { color = rgb { 1 2 3 } color_ui = rgb { 7 7 7 } }\n");
    assert_eq!(text(Some("NEW = {\n\tcolor = rgb { 1 2 3 }\n}\n"), &update), "NEW = {\n\tcolor = rgb { 1 2 3 }\n\tcolor_ui = rgb { 7 7 7 }\n}\n");
    assert_eq!(text(Some(&added), &input(Operation::Remove, Target::Colors)), file);
    assert_eq!(run(Some(file), &input(Operation::Remove, Target::Colors)).unwrap().action, "unchanged");
}

#[test]
fn creates_and_updates_the_history_file() {
    let mut add = input(Operation::Add, Target::History);
    add.history = Some(history());
    let created = text(None, &add);
    assert_eq!(created, "capital = 3\n\nset_politics = {\n\truling_party = neutrality\n}\nset_popularities = {\n\tneutrality = 60\n\tdemocratic = 40\n}\n");
    let file = "capital = 3 # home\r\nOOB = \"NEW_1936\"\r\n\r\nset_politics = {\r\n\truling_party = neutrality\r\n}\r\n1939.1.1 = {\r\n\tset_politics = { ruling_party = fascism }\r\n}\r\n";
    let mut update = input(Operation::Update, Target::History);
    update.history = Some(HistorySpec {
        capital: Some(5),
        oob: Some("NEW_new".into()),
        stability: Some(0.5),
        politics: Some(Politics {
            ruling_party: "democratic".into(),
            last_election: Some("1932.1.1".into()),
            election_frequency: Some(48),
            elections_allowed: Some(true),
        }),
        recruit_characters: Some(vec!["NEW_leader".into()]),
        ..HistorySpec::default()
    });
    assert_eq!(
        text(Some(file), &update),
        "capital = 5 # home\r\nOOB = \"NEW_new\"\r\n\r\nset_politics = {\r\n\truling_party = democratic\r\n\tlast_election = \"1932.1.1\"\r\n\telection_frequency = 48\r\n\telections_allowed = yes\r\n}\r\nset_stability = 0.5\r\nrecruit_character = NEW_leader\r\n1939.1.1 = {\r\n\tset_politics = { ruling_party = fascism }\r\n}\r\n"
    );
    let again = text(Some(file), &update);
    assert_eq!(run(Some(&again), &update).unwrap().action, "unchanged");
    assert_eq!(code(Some("oob = a\nOOB = b\n"), &update), "HISTORY_WRITE_KEY_DUPLICATE");
}

#[test]
fn refuses_history_values_it_cannot_write() {
    let mut add = input(Operation::Add, Target::History);
    add.history = Some(history());
    add.known.states = vec![1, 2];
    assert_eq!(code(None, &add), "COUNTRY_WRITE_CAPITAL_UNKNOWN");
    add.known.states = vec![3];
    add.known.ideologies = vec!["democratic".into()];
    let error = run(None, &add).unwrap_err();
    assert_eq!(error.code, "COUNTRY_WRITE_IDEOLOGY_UNKNOWN");
    add.known.ideologies = vec!["democratic".into(), "neutrality".into()];
    assert_eq!(code(None, &add), "NO_ERROR");
    let mut bad = history();
    bad.popularities = Some(vec![Popularity { ideology: "neutrality".into(), value: 90 }]);
    add.history = Some(bad);
    assert_eq!(code(None, &add), "COUNTRY_WRITE_POPULARITIES_INVALID");
    let mut bad = history();
    bad.stability = Some(1.5);
    add.history = Some(bad);
    assert_eq!(code(None, &add), "COUNTRY_WRITE_VALUE_INVALID");
    let mut bad = history();
    bad.capital = None;
    add.history = Some(bad);
    assert_eq!(code(None, &add), "COUNTRY_WRITE_FIELD_REQUIRED");
    add.history = Some(history());
    assert_eq!(code(Some("capital = 1\n"), &add), "COUNTRY_WRITE_FILE_EXISTS");
    assert_eq!(code(Some("capital = {\n"), &add), "COUNTRY_WRITE_SOURCE_INVALID");
    let mut update = input(Operation::Update, Target::History);
    update.history = Some(HistorySpec { ideas: Some(vec!["x".into()]), ..HistorySpec::default() });
    assert_eq!(code(Some("capital = 1\n"), &update), "COUNTRY_WRITE_FIELD_UNSUPPORTED");
}

const BOOKMARK: &str = "bookmarks = {\n\tbookmark = {\n\t\tname = \"MAIN\"\n\t\tdefault_country = \"ONE\"\n\t\t\"ONE\"={\n\t\t\thistory = \"ONE_DESC\"\n\t\t\tideology = democratic\n\t\t\tideas = { a b }\n\t\t}\n\t\t\"---\"={\n\t\t\thistory = \"OTHER_DESC\"\n\t\t}\n\t\t\"TWO\"={\n\t\t\tminor = yes\n\t\t\tideology = fascism\n\t\t}\n\t\teffect = {\n\t\t\trandomize_weather = 22345 # needed\n\t\t}\n\t}\n}\n";

fn bookmark(name: Option<&str>, ideology: Option<&str>, role: Option<Role>) -> BookmarkSpec {
    BookmarkSpec { name: name.map(Into::into), ideology: ideology.map(Into::into), history: Some("NEW_DESC".into()), role, create: None }
}

#[test]
fn places_a_country_in_a_bookmark() {
    let mut add = input(Operation::Add, Target::Bookmark);
    add.bookmark = Some(bookmark(Some("MAIN"), Some("neutrality"), Some(Role::Major)));
    let major = text(Some(BOOKMARK), &add);
    assert_eq!(major, BOOKMARK.replace("\t\t\"---\"", "\t\t\"NEW\" = {\n\t\t\thistory = \"NEW_DESC\"\n\t\t\tideology = neutrality\n\t\t}\n\t\t\"---\""));
    add.bookmark = Some(bookmark(Some("MAIN"), Some("neutrality"), Some(Role::Minor)));
    let minor = text(Some(BOOKMARK), &add);
    assert_eq!(
        minor,
        BOOKMARK.replace("\t\teffect", "\t\t\"NEW\" = {\n\t\t\thistory = \"NEW_DESC\"\n\t\t\tideology = neutrality\n\t\t\tminor = yes\n\t\t}\n\t\teffect")
    );
    assert_eq!(code(Some(&major), &add), "COUNTRY_WRITE_BOOKMARK_UNSAFE");
    // Without "---" or effect, before the close.
    let bare = "bookmarks = {\n    bookmark = {\n        name = \"MAIN\"\n    }\n}\n";
    add.bookmark = Some(bookmark(Some("MAIN"), Some("neutrality"), None));
    assert_eq!(
        text(Some(bare), &add),
        "bookmarks = {\n    bookmark = {\n        name = \"MAIN\"\n        \"NEW\" = {\n            history = \"NEW_DESC\"\n            ideology = neutrality\n        }\n    }\n}\n"
    );
    // update: values in place, unknown fields kept; role moves the minor flag.
    let mut update = input(Operation::Update, Target::Bookmark);
    update.tag = "ONE".into();
    update.bookmark = Some(BookmarkSpec { name: Some("MAIN".into()), ideology: Some("fascism".into()), history: None, role: Some(Role::Minor), create: None });
    assert_eq!(
        text(Some(BOOKMARK), &update),
        BOOKMARK.replace("ideology = democratic\n\t\t\tideas = { a b }\n", "ideology = fascism\n\t\t\tideas = { a b }\n\t\t\tminor = yes\n")
    );
    update.tag = "TWO".into();
    update.bookmark = Some(BookmarkSpec { name: Some("MAIN".into()), ideology: None, history: None, role: Some(Role::Major), create: None });
    assert_eq!(text(Some(BOOKMARK), &update), BOOKMARK.replace("\t\t\tminor = yes\n", ""));
    // remove: the entry goes, the default country cannot.
    let mut remove = input(Operation::Remove, Target::Bookmark);
    remove.bookmark = Some(BookmarkSpec { name: None, ideology: None, history: None, role: None, create: None });
    assert_eq!(text(Some(&major), &remove), BOOKMARK);
    remove.tag = "ONE".into();
    assert_eq!(code(Some(BOOKMARK), &remove), "COUNTRY_WRITE_BOOKMARK_UNSAFE");
}

#[test]
fn refuses_bookmarks_it_cannot_place_in() {
    let mut add = input(Operation::Add, Target::Bookmark);
    add.bookmark = Some(bookmark(Some("OTHER"), Some("neutrality"), None));
    let error = run(Some(BOOKMARK), &add).unwrap_err();
    assert_eq!(error.code, "COUNTRY_WRITE_BOOKMARK_NOT_FOUND");
    assert_eq!(error.details["bookmarks"], json!(["MAIN"]));
    assert!(error.message.ends_with("it has MAIN"), "{}", error.message);
    add.bookmark = Some(bookmark(Some("MAIN"), Some("neutrality"), None));
    assert_eq!(code(Some("x = 1\n"), &add), "COUNTRY_WRITE_BOOKMARK_UNSAFE");
    let twice = "bookmarks = {\n\tbookmark = {\n\t\tname = \"MAIN\"\n\t}\n\tbookmark = {\n\t\tname = \"MAIN\"\n\t}\n}\n";
    assert_eq!(code(Some(twice), &add), "COUNTRY_WRITE_BOOKMARK_UNSAFE");
    assert_eq!(code(Some("bookmarks = { bookmark = { name = \"MAIN\" } }\n"), &add), "COUNTRY_WRITE_BOOKMARK_UNSAFE");
    let mut update = input(Operation::Update, Target::Bookmark);
    update.tag = "ONE".into();
    update.bookmark = Some(bookmark(Some("MAIN"), Some("fascism"), None));
    let doubled = BOOKMARK.replace("\t\t\"---\"", "\t\t\"ONE\"={\n\t\t\tideology = fascism\n\t\t}\n\t\t\"---\"");
    assert_eq!(code(Some(&doubled), &update), "COUNTRY_WRITE_BOOKMARK_UNSAFE");
    add.bookmark = Some(BookmarkSpec { create: Some(new_bookmark()), ..bookmark(Some("MAIN"), Some("neutrality"), None) });
    assert_eq!(code(Some(BOOKMARK), &add), "COUNTRY_WRITE_FILE_EXISTS");
    add.bookmark = Some(bookmark(Some("MAIN"), Some("neutrality"), None));
    assert_eq!(code(None, &add), "COUNTRY_WRITE_BOOKMARK_NOT_FOUND");
}

fn new_bookmark() -> NewBookmark {
    NewBookmark { desc: "NEW_BOOKMARK_DESC".into(), date: "1936.1.1.12".into(), picture: "GFX_select_date_1936".into(), default: false, other_history: None }
}

#[test]
fn creates_a_bookmark_file() {
    let mut add = input(Operation::Add, Target::Bookmark);
    add.bookmark = Some(BookmarkSpec { create: Some(new_bookmark()), ..bookmark(Some("NEW_BOOKMARK"), Some("neutrality"), None) });
    assert_eq!(
        text(None, &add),
        "bookmarks = {\n\tbookmark = {\n\t\tname = \"NEW_BOOKMARK\"\n\t\tdesc = \"NEW_BOOKMARK_DESC\"\n\t\tdate = 1936.1.1.12\n\t\tpicture = \"GFX_select_date_1936\"\n\t\tdefault_country = \"NEW\"\n\t\t\"NEW\" = {\n\t\t\thistory = \"NEW_DESC\"\n\t\t\tideology = neutrality\n\t\t}\n\t\teffect = {\n\t\t\trandomize_weather = 22345\n\t\t}\n\t}\n}\n"
    );
    let mut bad = new_bookmark();
    bad.date = "soon".into();
    add.bookmark = Some(BookmarkSpec { create: Some(bad), ..bookmark(Some("NEW_BOOKMARK"), Some("neutrality"), None) });
    assert_eq!(code(None, &add), "COUNTRY_WRITE_VALUE_INVALID");
}

#[test]
fn keeps_the_encoding_of_the_file() {
    let mut add = input(Operation::Add, Target::Tags);
    add.country_file = Some("countries/NEW.txt".into());
    // Windows-1252 with a byte that is not UTF-8, and UTF-8 with a byte order mark.
    let mut latin = b"# Caf\xe9\nONE = \"countries/One.txt\"\n".to_vec();
    let plan = plan_country_write(Some(&latin), "t.txt", &add).unwrap();
    latin.extend_from_slice(b"NEW = \"countries/NEW.txt\"\n");
    assert_eq!(plan.bytes, latin);
    let bom = "\u{FEFF}ONE = \"countries/One.txt\"\n";
    let plan = plan_country_write(Some(bom.as_bytes()), "t.txt", &add).unwrap();
    assert_eq!(plan.bytes, format!("{bom}NEW = \"countries/NEW.txt\"\n").as_bytes());
}

#[test]
fn updates_history_blocks_key_by_key() {
    let file = "set_politics = {\n\truling_party = neutrality # who rules\n\tlast_election = \"1932.1.1\"\n\telection_frequency = 48\n\telections_allowed = no\n\tunknown_key = 3\n}\nset_popularities = {\n\tneutrality = 70 # most\n\tdemocratic = 30\n}\nset_technology = {\n\tinfantry_weapons = 1\n\t# kept\n\ttech_support = 1\n}\n";
    let mut update = input(Operation::Update, Target::History);
    update.history = Some(HistorySpec {
        politics: Some(Politics { ruling_party: "democratic".into(), last_election: None, election_frequency: None, elections_allowed: None }),
        popularities: Some(vec![Popularity { ideology: "democratic".into(), value: 60 }, Popularity { ideology: "fascism".into(), value: 40 }]),
        technology: Some(vec![TechnologyLevel { id: "tech_support".into(), level: 2 }, TechnologyLevel { id: "tech_recon".into(), level: 1 }]),
        ..HistorySpec::default()
    });
    assert_eq!(
        text(Some(file), &update),
        "set_politics = {\n\truling_party = democratic # who rules\n\tlast_election = \"1932.1.1\"\n\telection_frequency = 48\n\telections_allowed = no\n\tunknown_key = 3\n}\nset_popularities = {\n\tneutrality = 0 # most\n\tdemocratic = 60\n\tfascism = 40\n}\nset_technology = {\n\tinfantry_weapons = 1\n\t# kept\n\ttech_support = 2\n\ttech_recon = 1\n}\n"
    );
    // One-line blocks take the new keys on their line.
    let mut politics = input(Operation::Update, Target::History);
    politics.history = Some(HistorySpec {
        politics: Some(Politics { ruling_party: "fascism".into(), last_election: None, election_frequency: Some(60), elections_allowed: None }),
        ..HistorySpec::default()
    });
    assert_eq!(
        text(Some("set_politics = { ruling_party = neutrality }\n"), &politics),
        "set_politics = { ruling_party = fascism election_frequency = 60 }\n"
    );
    assert_eq!(code(Some("set_politics = { ruling_party = a ruling_party = b }\n"), &politics), "COUNTRY_WRITE_LAYOUT_UNSUPPORTED");
    assert_eq!(code(Some("set_politics = yes\n"), &politics), "COUNTRY_WRITE_LAYOUT_UNSUPPORTED");
}

#[test]
fn passes_the_history_helpers_refusals_through() {
    let mut update = input(Operation::Update, Target::History);
    update.history = Some(HistorySpec { capital: Some(4), ..HistorySpec::default() });
    assert_eq!(code(Some("1939.1.1 = {\n\tcapital = 2\n}\n"), &update), "HISTORY_WRITE_KEY_IN_BLOCK");
    assert_eq!(code(Some("capital = { 2 }\n"), &update), "HISTORY_WRITE_KEY_NOT_SCALAR");
    assert_eq!(code(Some("CAPITAL = 1\ncapital = 2\n"), &update), "HISTORY_WRITE_KEY_DUPLICATE");
}
