//! The text of a new country's files: the tag line, the country file, the colours entry, the
//! history file and the bookmark, as `create_world` writes them.
//!
//! Ported from `src/hoi4_agent_tools/map/world.ts` (`slug` and the country block of
//! `generateWorld`: the tag line, `common/countries/<file>.txt`, the `colors.txt` entry,
//! `history/countries/<TAG> - <name>.txt`, the flag paths and `common/bookmarks/world.txt`), commit
//! `a21e67d8`. `create_world` passes its fixed values (three research slots, 0.6 stability, 0.2 war
//! support, its starting technologies) and gets its own bytes back; every optional part a caller
//! leaves out is omitted, never defaulted. The flag drawing stays with `create_world`; this module
//! only names the files the game reads.

use serde::Deserialize;

/// An RGB colour, each channel 0 to 255.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// The two graphical cultures of a country file: the 3D one (`*_gfx`) and the 2D one (`*_2d`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GraphicalCulture {
    pub gfx: String,
    pub two_d: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TechnologyLevel {
    pub id: String,
    pub level: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Popularity {
    pub ideology: String,
    pub value: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Politics {
    pub ruling_party: String,
    /// A date, `1932.1.1`, written quoted.
    pub last_election: Option<String>,
    pub election_frequency: Option<u32>,
    pub elections_allowed: Option<bool>,
}

/// The `create_country_leader` line `create_world` writes for a starting scenario.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CountryLeader {
    pub name: String,
    pub picture: String,
    pub ideology: String,
    pub expire: String,
}

/// Every line a new history file may hold. `None` and empty lists are left out.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HistorySpec {
    pub capital: Option<u32>,
    /// The order of battle file name without `.txt`, written quoted.
    pub oob: Option<String>,
    pub ideas: Option<Vec<String>>,
    pub research_slots: Option<u32>,
    pub stability: Option<f64>,
    pub war_support: Option<f64>,
    pub technology: Option<Vec<TechnologyLevel>>,
    pub politics: Option<Politics>,
    pub popularities: Option<Vec<Popularity>>,
    pub leader: Option<CountryLeader>,
    pub recruit_characters: Option<Vec<String>>,
}

/// `slug`: the name with every character but letters, digits, space, `_` and `-` removed.
pub fn slug(name: &str) -> String {
    let kept: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-')).collect();
    let trimmed = kept.trim_matches(|c: char| c.is_whitespace());
    if trimmed.is_empty() { "Country".to_string() } else { trimmed.to_string() }
}

/// `<TAG> - <slug>`, the stem of the country and history files.
pub fn country_file_stem(tag: &str, name: &str) -> String {
    format!("{tag} - {}", slug(name))
}

/// `TAG = "countries/<stem>.txt"`. `country_file` is the path under `common/`.
pub fn tag_line(tag: &str, country_file: &str) -> String {
    format!("{tag} = \"{country_file}\"")
}

/// A number as JavaScript's `String(number)` writes it for the values history files hold.
pub fn number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 { format!("{}", value as i64) } else { format!("{value}") }
}

pub fn rgb_block(color: Rgb) -> String {
    format!("{{ {} {} {} }}", color.r, color.g, color.b)
}

/// The country file: both graphical cultures and the map colour.
pub fn country_file(culture: &GraphicalCulture, color: Rgb) -> String {
    format!("graphical_culture = {}\ngraphical_culture_2d = {}\n\ncolor = {}\n", culture.gfx, culture.two_d, rgb_block(color))
}

/// One `colors.txt` entry on one line.
pub fn colors_entry(tag: &str, color: Rgb, color_ui: Rgb) -> String {
    format!("{tag} = {{ color = rgb {} color_ui = rgb {} }}", rgb_block(color), rgb_block(color_ui))
}

/// The body lines of `set_technology`, `set_politics` and `set_popularities`, without braces.
pub fn technology_lines(technology: &[TechnologyLevel]) -> Vec<String> {
    technology.iter().map(|t| format!("{} = {}", t.id, t.level)).collect()
}

pub fn politics_lines(politics: &Politics) -> Vec<String> {
    let mut lines = vec![format!("ruling_party = {}", politics.ruling_party)];
    if let Some(date) = &politics.last_election {
        lines.push(format!("last_election = \"{date}\""));
    }
    if let Some(frequency) = politics.election_frequency {
        lines.push(format!("election_frequency = {frequency}"));
    }
    if let Some(allowed) = politics.elections_allowed {
        lines.push(format!("elections_allowed = {}", if allowed { "yes" } else { "no" }));
    }
    lines
}

pub fn popularity_lines(popularities: &[Popularity]) -> Vec<String> {
    popularities.iter().map(|p| format!("{} = {}", p.ideology, p.value)).collect()
}

/// `key = {` the lines indented by `indent` `}` with `newline` between lines.
pub fn block_text(key: &str, lines: &[String], indent: &str, unit: &str, newline: &str) -> String {
    let mut out = format!("{key} = {{");
    for line in lines {
        out.push_str(newline);
        out.push_str(indent);
        out.push_str(unit);
        out.push_str(line);
    }
    out.push_str(newline);
    out.push_str(indent);
    out.push('}');
    out
}

pub fn leader_line(leader: &CountryLeader) -> String {
    format!(
        "create_country_leader = {{ name = \"{}\" picture = \"{}\" ideology = {} expire = \"{}\" traits = {{ }} }}",
        leader.name, leader.picture, leader.ideology, leader.expire
    )
}

/// The history file, in `create_world`'s order and spacing: the capital group, the research and
/// stability group, `set_technology`, then politics, popularities, the leader and the recruited
/// characters, a blank line between groups.
pub fn history_file(spec: &HistorySpec) -> String {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut first = Vec::new();
    if let Some(capital) = spec.capital {
        first.push(format!("capital = {capital}"));
    }
    if let Some(oob) = &spec.oob {
        first.push(format!("oob = \"{oob}\""));
    }
    if let Some(ideas) = spec.ideas.as_ref().filter(|ideas| !ideas.is_empty()) {
        first.push(format!("add_ideas = {{ {} }}", ideas.join(" ")));
    }
    groups.push(first);
    let mut stats = Vec::new();
    if let Some(slots) = spec.research_slots {
        stats.push(format!("set_research_slots = {slots}"));
    }
    if let Some(stability) = spec.stability {
        stats.push(format!("set_stability = {}", number(stability)));
    }
    if let Some(war_support) = spec.war_support {
        stats.push(format!("set_war_support = {}", number(war_support)));
    }
    groups.push(stats);
    if let Some(technology) = spec.technology.as_ref().filter(|t| !t.is_empty()) {
        groups.push(vec![block_text("set_technology", &technology_lines(technology), "", "\t", "\n")]);
    }
    let mut politics = Vec::new();
    if let Some(p) = &spec.politics {
        politics.push(block_text("set_politics", &politics_lines(p), "", "\t", "\n"));
    }
    if let Some(p) = spec.popularities.as_ref().filter(|p| !p.is_empty()) {
        politics.push(block_text("set_popularities", &popularity_lines(p), "", "\t", "\n"));
    }
    if let Some(leader) = &spec.leader {
        politics.push(leader_line(leader));
    }
    for character in spec.recruit_characters.iter().flatten() {
        politics.push(format!("recruit_character = {character}"));
    }
    groups.push(politics);
    let lines: Vec<String> = groups.into_iter().filter(|g| !g.is_empty()).map(|g| g.join("\n")).collect();
    format!("{}\n", lines.join("\n\n"))
}

/// One country of a bookmark, at `indent` with one more `unit` inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookmarkCountry {
    pub tag: String,
    pub history: Option<String>,
    pub ideology: String,
    pub minor: bool,
}

pub fn bookmark_country_block(country: &BookmarkCountry, indent: &str, unit: &str, newline: &str) -> String {
    let mut lines = Vec::new();
    if let Some(history) = &country.history {
        lines.push(format!("history = \"{history}\""));
    }
    lines.push(format!("ideology = {}", country.ideology));
    if country.minor {
        lines.push("minor = yes".to_string());
    }
    block_text(&format!("\"{}\"", country.tag), &lines, indent, unit, newline)
}

/// A new bookmark file holding one bookmark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookmarkFile {
    pub name: String,
    pub desc: String,
    /// `1936.1.1.12`.
    pub date: String,
    pub picture: String,
    pub default_country: String,
    pub default: bool,
    pub countries: Vec<BookmarkCountry>,
    /// The `"---"` entry's history key, the text of every country the list does not name.
    pub other_history: Option<String>,
}

/// The bookmark file: the header, the majors, `"---"`, the minors and the weather effect the game
/// requires of every bookmark.
pub fn bookmark_file(file: &BookmarkFile) -> String {
    let mut lines = vec![
        "bookmarks = {".to_string(),
        "\tbookmark = {".to_string(),
        format!("\t\tname = \"{}\"", file.name),
        format!("\t\tdesc = \"{}\"", file.desc),
        format!("\t\tdate = {}", file.date),
        format!("\t\tpicture = \"{}\"", file.picture),
        format!("\t\tdefault_country = \"{}\"", file.default_country),
    ];
    if file.default {
        lines.push("\t\tdefault = yes".to_string());
    }
    for country in file.countries.iter().filter(|c| !c.minor) {
        lines.push(format!("\t\t{}", bookmark_country_block(country, "\t\t", "\t", "\n")));
    }
    if let Some(other) = &file.other_history {
        lines.push(format!("\t\t\"---\" = {{\n\t\t\thistory = \"{other}\"\n\t\t}}"));
    }
    for country in file.countries.iter().filter(|c| c.minor) {
        lines.push(format!("\t\t{}", bookmark_country_block(country, "\t\t", "\t", "\n")));
    }
    lines.push("\t\teffect = {\n\t\t\trandomize_weather = 22345\n\t\t}".to_string());
    lines.push("\t}".to_string());
    lines.push("}".to_string());
    lines.push(String::new());
    lines.join("\n")
}

/// The flag files the game reads for a tag: the plain flag and one per ideology, each in the
/// large, medium and small folder.
pub fn flag_paths(tag: &str, ideologies: &[String]) -> Vec<String> {
    let mut names = vec![tag.to_string()];
    names.extend(ideologies.iter().map(|ideology| format!("{tag}_{ideology}")));
    let mut paths = Vec::new();
    for name in &names {
        for folder in ["", "medium/", "small/"] {
            paths.push(format!("gfx/flags/{folder}{name}.tga"));
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    /// create_world's history file for a starting scenario, written by hand from `world.ts`.
    #[test]
    fn writes_create_worlds_history_file() {
        let spec = HistorySpec {
            capital: Some(4),
            oob: Some("AAA_world".into()),
            ideas: Some(vec!["limited_conscription".into(), "civilian_economy".into(), "export_focus".into()]),
            research_slots: Some(3),
            stability: Some(0.6),
            war_support: Some(0.2),
            technology: Some(
                ["infantry_weapons", "infantry_weapons1", "basic_train", "tech_support", "tech_recon"]
                    .iter()
                    .map(|id| TechnologyLevel { id: (*id).into(), level: 1 })
                    .collect(),
            ),
            politics: Some(Politics {
                ruling_party: "neutrality".into(),
                last_election: Some("1932.1.1".into()),
                election_frequency: Some(48),
                elections_allowed: Some(false),
            }),
            popularities: Some(
                [("democratic", 10), ("communism", 10), ("fascism", 10), ("neutrality", 70)]
                    .iter()
                    .map(|(i, v)| Popularity { ideology: (*i).into(), value: *v })
                    .collect(),
            ),
            leader: Some(CountryLeader {
                name: "AAA_WORLD_LEADER".into(),
                picture: "gfx/leaders/leader_unknown.dds".into(),
                ideology: "despotism".into(),
                expire: "1965.1.1".into(),
            }),
            recruit_characters: None,
        };
        assert_eq!(
            history_file(&spec),
            "capital = 4\noob = \"AAA_world\"\nadd_ideas = { limited_conscription civilian_economy export_focus }\n\nset_research_slots = 3\nset_stability = 0.6\nset_war_support = 0.2\n\nset_technology = {\n\tinfantry_weapons = 1\n\tinfantry_weapons1 = 1\n\tbasic_train = 1\n\ttech_support = 1\n\ttech_recon = 1\n}\n\nset_politics = {\n\truling_party = neutrality\n\tlast_election = \"1932.1.1\"\n\telection_frequency = 48\n\telections_allowed = no\n}\nset_popularities = {\n\tdemocratic = 10\n\tcommunism = 10\n\tfascism = 10\n\tneutrality = 70\n}\ncreate_country_leader = { name = \"AAA_WORLD_LEADER\" picture = \"gfx/leaders/leader_unknown.dds\" ideology = despotism expire = \"1965.1.1\" traits = { } }\n"
        );
    }

    #[test]
    fn leaves_out_what_the_caller_does_not_give() {
        let spec = HistorySpec {
            capital: Some(7),
            politics: Some(Politics { ruling_party: "democratic".into(), last_election: None, election_frequency: None, elections_allowed: None }),
            popularities: Some(vec![Popularity { ideology: "democratic".into(), value: 100 }]),
            recruit_characters: Some(vec!["ONE_leader".into()]),
            ..HistorySpec::default()
        };
        assert_eq!(
            history_file(&spec),
            "capital = 7\n\nset_politics = {\n\truling_party = democratic\n}\nset_popularities = {\n\tdemocratic = 100\n}\nrecruit_character = ONE_leader\n"
        );
        assert_eq!(number(1.0), "1");
        assert_eq!(number(0.35), "0.35");
    }

    #[test]
    fn writes_the_small_files_as_create_world_does() {
        let color = Rgb { r: 10, g: 20, b: 30 };
        let culture = GraphicalCulture { gfx: "western_european_gfx".into(), two_d: "western_european_2d".into() };
        assert_eq!(
            country_file(&culture, color),
            "graphical_culture = western_european_gfx\ngraphical_culture_2d = western_european_2d\n\ncolor = { 10 20 30 }\n"
        );
        assert_eq!(colors_entry("AAA", color, color), "AAA = { color = rgb { 10 20 30 } color_ui = rgb { 10 20 30 } }");
        assert_eq!(tag_line("AAA", "countries/AAA - Alpha.txt"), "AAA = \"countries/AAA - Alpha.txt\"");
        assert_eq!(slug("Ålpha (North)!"), "lpha North");
        assert_eq!(slug("??"), "Country");
        assert_eq!(country_file_stem("AAA", " New Land "), "AAA - New Land");
        assert_eq!(flag_paths("AAA", &["democratic".into()]).len(), 6);
        assert_eq!(flag_paths("AAA", &[])[2], "gfx/flags/small/AAA.tga");
    }

    #[test]
    fn writes_create_worlds_bookmark_file() {
        let file = BookmarkFile {
            name: "WORLD_BOOKMARK_NAME".into(),
            desc: "WORLD_BOOKMARK_DESC".into(),
            date: "1936.1.1.12".into(),
            picture: "GFX_select_date_1936".into(),
            default_country: "AAA".into(),
            default: true,
            countries: vec![BookmarkCountry { tag: "AAA".into(), history: Some("AAA_WORLD_DESC".into()), ideology: "neutrality".into(), minor: false }],
            other_history: Some("WORLD_OTHER_DESC".into()),
        };
        assert_eq!(
            bookmark_file(&file),
            "bookmarks = {\n\tbookmark = {\n\t\tname = \"WORLD_BOOKMARK_NAME\"\n\t\tdesc = \"WORLD_BOOKMARK_DESC\"\n\t\tdate = 1936.1.1.12\n\t\tpicture = \"GFX_select_date_1936\"\n\t\tdefault_country = \"AAA\"\n\t\tdefault = yes\n\t\t\"AAA\" = {\n\t\t\thistory = \"AAA_WORLD_DESC\"\n\t\t\tideology = neutrality\n\t\t}\n\t\t\"---\" = {\n\t\t\thistory = \"WORLD_OTHER_DESC\"\n\t\t}\n\t\teffect = {\n\t\t\trandomize_weather = 22345\n\t\t}\n\t}\n}\n"
        );
    }
}
