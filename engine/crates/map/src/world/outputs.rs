//! Ported from `src/hoi4_agent_tools/map/world-outputs.ts`: the managed outputs of a generated
//! world (`WORLD_OUTPUT_MANIFEST`, `isWorldCountryOutput`, `reconcileWorldOutputs`,
//! `refreshWorldOutputs`, `worldOutputPermits`, `planWorldOutputs`).
//!
//! The inventory logic itself is `hoi4_artifacts::managed` (a port of `core/managed-outputs.ts`),
//! which takes its path predicates as data ([`PathRule`]) instead of closures. This module owns the
//! world's rules: [`WorldOutputPermits`] answers `worldOutputPermits(roots)(name)` natively (no
//! regular expression is compiled per path) and [`WorldOutputPermits::rule`] gives the same rule as
//! data for the inventory functions. A test checks that both agree on a corpus of paths.

use hoi4_artifacts::error::StoreResult;
use hoi4_artifacts::managed::{
    DirRule, ManagedOutputPlan, ManagedOutputRefresh, PathRule, PlanInput, ProposedChange, RefreshInput, SourceFile, plan_managed_outputs,
    refresh_managed_outputs,
};
use hoi4_core::files::{RootKind, ScannedFile};

/// The inventory file a generated world records its outputs in.
pub const WORLD_OUTPUT_MANIFEST: &str = ".hoi4-agent-world.json";

/// `WorldOutputOptions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorldOutputOptions {
    /// The workspace owns the countries: edited recorded country outputs pass to it (ADR 0069).
    pub release_country_outputs: bool,
}

/// `WorldOutputRoots`: where a world's outputs live, the map folder and the state and
/// localisation roots.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorldOutputRoots {
    pub map_root: String,
    pub state_roots: Vec<String>,
    pub localisation_roots: Vec<String>,
}

/// The files of `map_root` a generated world records (`WORLD_MAP_FILES`).
const WORLD_MAP_FILES: [&str; 19] = [
    "provinces.bmp",
    "definition.csv",
    "default.map",
    "continent.txt",
    "adjacencies.csv",
    "adjacency_rules.txt",
    "positions.txt",
    "ambient_object.txt",
    "heightmap.bmp",
    "terrain.bmp",
    "rivers.bmp",
    "trees.bmp",
    "cities.bmp",
    "world_normal.bmp",
    "buildings.txt",
    "unitstacks.txt",
    "weatherpositions.txt",
    "supply_nodes.txt",
    "railways.txt",
];

/// The fixed single files a world also records.
const WORLD_SCRIPT_FILES: [&str; 3] = ["common/on_actions/world.txt", "common/ai_areas/world.txt", "common/ai_strategy_plans/world.txt"];

/// The fixed country files (`isWorldCountryOutput`, last alternative).
const WORLD_COUNTRY_FILES: [&str; 3] = ["common/countries/colors.txt", "common/country_tags/zz_world_countries.txt", "common/bookmarks/world.txt"];

/// `path.posix.dirname` for a relative path with forward slashes.
fn dirname(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        None => {
            if path.starts_with('/') {
                "/"
            } else {
                "."
            }
        }
        Some(0) => "/",
        Some(index) => &trimmed[..index],
    }
}

/// `path.posix.basename` for a relative path with forward slashes.
fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or("")
}

/// A tag the way country files name it: an upper-case letter, then two upper-case letters or digits.
fn tag_at_start(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 3 && bytes[0].is_ascii_uppercase() && bytes[1..3].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// `/^[A-Z][A-Z0-9]{2} - [^/]+\.txt$/u`.
fn tag_named_text_file(name: &str) -> bool {
    tag_at_start(name)
        && name.get(3..).and_then(|rest| rest.strip_prefix(" - ")).is_some_and(|stem| stem.len() > 4 && stem.ends_with(".txt") && !stem.contains('/'))
}

/// `/^[A-Z][A-Z0-9]{2}\.tga$/u`.
fn tag_flag_file(name: &str) -> bool {
    tag_at_start(name) && name.get(3..) == Some(".tga")
}

/// `/^[A-Z][A-Z0-9]{2}_world\.txt$/u`.
fn tag_units_file(name: &str) -> bool {
    tag_at_start(name) && name.get(3..) == Some("_world.txt")
}

/// `/^\d+.*\.txt$/u`: a leading digit, anything without a line terminator (the JavaScript `.`),
/// then `.txt`.
fn numbered_text_file(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".txt") else { return false };
    let mut chars = stem.chars();
    chars.next().is_some_and(|first| first.is_ascii_digit()) && chars.all(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

/// `/^colormap_[a-z0-9_]+\.dds$/u`.
fn colormap_file(name: &str) -> bool {
    name.strip_prefix("colormap_")
        .and_then(|rest| rest.strip_suffix(".dds"))
        .is_some_and(|stem| !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
}

/// `isWorldCountryOutput`: tags, country files, histories, units, flags and the bookmark of a
/// generated world.
pub fn is_world_country_output(relative_path: &str) -> bool {
    let (dir, file) = (dirname(relative_path), basename(relative_path));
    (matches!(dir, "common/countries" | "history/countries") && tag_named_text_file(file))
        || (dir == "history/units" && tag_units_file(file))
        || (matches!(dir, "gfx/flags" | "gfx/flags/medium" | "gfx/flags/small") && tag_flag_file(file))
        || WORLD_COUNTRY_FILES.contains(&relative_path)
}

/// `worldOutputPermits(roots)`: the paths a generated world records as its outputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldOutputPermits {
    roots: WorldOutputRoots,
}

/// `worldOutputPermits`.
pub fn world_output_permits(roots: &WorldOutputRoots) -> WorldOutputPermits {
    WorldOutputPermits { roots: roots.clone() }
}

impl WorldOutputPermits {
    /// The predicate itself: whether a generated world records `name` as an output.
    pub fn matches(&self, name: &str) -> bool {
        let (dir, file) = (dirname(name), basename(name));
        let roots = &self.roots;
        (dir == roots.map_root && WORLD_MAP_FILES.contains(&file))
            || (dir.strip_prefix(roots.map_root.as_str()).and_then(|rest| rest.strip_prefix("/terrain")).is_some_and(str::is_empty) && colormap_file(file))
            || (dir.strip_prefix(roots.map_root.as_str()).and_then(|rest| rest.strip_prefix("/strategicregions")).is_some_and(str::is_empty)
                && numbered_text_file(file))
            || (roots.state_roots.iter().any(|root| root == dir) && numbered_text_file(file))
            || is_world_country_output(name)
            || WORLD_SCRIPT_FILES.contains(&name)
            || roots.localisation_roots.iter().any(|root| {
                name.strip_prefix(root.as_str()).is_some_and(|rest| rest == "/english/world_l_english.yml" || rest == "/replace/world_l_english.yml")
            })
    }

    /// The same predicate as data, for `hoi4_artifacts::managed`.
    pub fn rule(&self) -> PathRule {
        let roots = &self.roots;
        let mut rules = vec![
            PathRule::Dir(DirRule { dirs: vec![roots.map_root.clone()], files: WORLD_MAP_FILES.iter().map(ToString::to_string).collect(), pattern: None }),
            PathRule::Dir(DirRule {
                dirs: vec![format!("{}/terrain", roots.map_root)],
                files: Vec::new(),
                pattern: Some("^colormap_[a-z0-9_]+\\.dds$".to_string()),
            }),
            PathRule::Dir(DirRule { dirs: vec![format!("{}/strategicregions", roots.map_root)], files: Vec::new(), pattern: Some(NUMBERED_TEXT.to_string()) }),
            PathRule::Dir(DirRule { dirs: roots.state_roots.clone(), files: Vec::new(), pattern: Some(NUMBERED_TEXT.to_string()) }),
            world_country_rule(),
        ];
        rules.extend(WORLD_SCRIPT_FILES.iter().map(|name| PathRule::Path((*name).to_string())));
        for root in &roots.localisation_roots {
            rules.push(PathRule::Path(format!("{root}/english/world_l_english.yml")));
            rules.push(PathRule::Path(format!("{root}/replace/world_l_english.yml")));
        }
        PathRule::Any(rules)
    }
}

/// `/^\d+.*\.txt$/u` with the JavaScript meaning of `\d` and `.`.
const NUMBERED_TEXT: &str = "^[0-9][^\\n\\r\\x{2028}\\x{2029}]*\\.txt$";

/// `isWorldCountryOutput` as data.
pub fn world_country_rule() -> PathRule {
    PathRule::Any(vec![
        PathRule::Dir(DirRule {
            dirs: vec!["common/countries".into(), "history/countries".into()],
            files: Vec::new(),
            pattern: Some("^[A-Z][A-Z0-9]{2} - [^/]+\\.txt$".into()),
        }),
        PathRule::Dir(DirRule { dirs: vec!["history/units".into()], files: Vec::new(), pattern: Some("^[A-Z][A-Z0-9]{2}_world\\.txt$".into()) }),
        PathRule::Dir(DirRule {
            dirs: vec!["gfx/flags".into(), "gfx/flags/medium".into(), "gfx/flags/small".into()],
            files: Vec::new(),
            pattern: Some("^[A-Z][A-Z0-9]{2}\\.tga$".into()),
        }),
        PathRule::Any(WORLD_COUNTRY_FILES.iter().map(|name| PathRule::Path((*name).to_string())).collect()),
    ])
}

/// What the inventory functions read of the scan: each scanned file as its path, root kind and
/// hash, and the text of the recorded inventory when the scan holds it.
#[derive(Debug, Clone, Default)]
pub struct WorldOutputSources {
    pub files: Vec<SourceFile>,
    pub manifest_text: Option<String>,
}

fn root_kind_text(kind: RootKind) -> &'static str {
    crate::model::root_kind_name(kind)
}

impl WorldOutputSources {
    /// The scan as the inventory functions see it. The inventory text is the bytes of the scanned
    /// file at `WORLD_OUTPUT_MANIFEST` (root kind `mod`, compared in lower case), read as UTF-8
    /// with the replacement character, as `Buffer.toString('utf8')` does.
    pub fn from_scan(sources: &[ScannedFile]) -> Self {
        let files = sources
            .iter()
            .map(|file| SourceFile {
                relative_path: file.relative_path.clone(),
                root_kind: root_kind_text(file.root_kind).to_string(),
                sha256: file.sha256.clone(),
            })
            .collect();
        let manifest_key = WORLD_OUTPUT_MANIFEST.to_lowercase();
        let manifest_text = sources
            .iter()
            .filter(|file| file.root_kind == RootKind::Mod)
            .filter(|file| file.relative_path.replace('\\', "/").to_lowercase() == manifest_key)
            .next_back()
            .map(|file| String::from_utf8_lossy(&file.bytes).into_owned());
        Self { files, manifest_text }
    }
}

/// One change `reconcileWorldOutputs` returns: a retired output's deletion or the new inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldOutputChange {
    pub relative_path: String,
    /// The new bytes, `None` for a deletion.
    pub content: Option<Vec<u8>>,
    pub operation_ids: Vec<String>,
    pub media_type: Option<String>,
}

/// `planWorldOutputs`: the world's inventory plan. `proposed` holds every change of the request.
pub fn plan_world_outputs(
    sources: &WorldOutputSources,
    proposed: &[ProposedChange],
    operation_id: &str,
    roots: &WorldOutputRoots,
    options: &WorldOutputOptions,
) -> StoreResult<ManagedOutputPlan> {
    let permits = world_output_permits(roots).rule();
    let releasable = world_country_rule();
    plan_managed_outputs(&PlanInput {
        manifest_path: WORLD_OUTPUT_MANIFEST,
        sources: &sources.files,
        manifest_text: sources.manifest_text.as_deref(),
        proposed,
        operation_id,
        permits: &permits,
        releasable: options.release_country_outputs.then_some(&releasable),
    })
}

/// `reconcileWorldOutputs`: the deletions of retired outputs, then the new inventory, as changes.
pub fn reconcile_world_outputs(
    sources: &WorldOutputSources,
    proposed: &[ProposedChange],
    operation_id: &str,
    roots: &WorldOutputRoots,
) -> StoreResult<Vec<WorldOutputChange>> {
    let plan = plan_world_outputs(sources, proposed, operation_id, roots, &WorldOutputOptions::default())?;
    Ok(plan_changes(&plan, operation_id))
}

/// The changes of a plan: `ManagedOutputPlan.changes` of the TypeScript, the deletions first.
pub fn plan_changes(plan: &ManagedOutputPlan, operation_id: &str) -> Vec<WorldOutputChange> {
    let mut changes: Vec<WorldOutputChange> = plan
        .deletions
        .iter()
        .map(|deletion| WorldOutputChange {
            relative_path: deletion.relative_path.clone(),
            content: None,
            operation_ids: deletion.operation_ids.clone(),
            media_type: None,
        })
        .collect();
    changes.push(WorldOutputChange {
        relative_path: WORLD_OUTPUT_MANIFEST.to_string(),
        content: Some(plan.manifest.clone().into_bytes()),
        operation_ids: vec![operation_id.to_string()],
        media_type: Some("application/json".to_string()),
    });
    changes
}

/// The `options` of `refreshWorldOutputs`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorldRefreshOptions {
    pub adopt_all: bool,
    pub adopt_unrecorded: bool,
}

/// `refreshWorldOutputs`: the inventory brought up to date with the bytes a request leaves behind.
/// `manifest_written` is the text of the inventory when the request writes it itself, and
/// `manifest_deleted` is true when the request deletes it. `None` when the workspace has no world
/// inventory (or the request deletes it).
pub fn refresh_world_outputs(
    sources: &WorldOutputSources,
    proposed: &[ProposedChange],
    manifest_written: Option<&str>,
    manifest_deleted: bool,
    roots: &WorldOutputRoots,
    options: &WorldRefreshOptions,
) -> StoreResult<Option<ManagedOutputRefresh>> {
    let permits = world_output_permits(roots);
    // New files join the record where the world keeps its map outputs; country files stay out,
    // since a workspace may own its countries (ADR 0069).
    let addable = PathRule::All(vec![permits.rule(), PathRule::Not(Box::new(world_country_rule()))]);
    // States and strategic regions are in every map scan; bitmaps, colour maps and the world
    // scripts only in some, so only the first can be known to be gone.
    let always_scanned = PathRule::Any(vec![
        PathRule::Dir(DirRule { dirs: roots.state_roots.clone(), files: Vec::new(), pattern: Some("(?s)^.*$".to_string()) }),
        PathRule::Dir(DirRule { dirs: vec![format!("{}/strategicregions", roots.map_root)], files: Vec::new(), pattern: Some("(?s)^.*$".to_string()) }),
    ]);
    refresh_managed_outputs(&RefreshInput {
        manifest_path: WORLD_OUTPUT_MANIFEST,
        sources: &sources.files,
        manifest_text: sources.manifest_text.as_deref(),
        proposed,
        manifest_written,
        manifest_deleted,
        adopt_all: options.adopt_all,
        addable: Some(&addable),
        adopt_unrecorded: options.adopt_unrecorded,
        always_scanned: Some(&always_scanned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> WorldOutputRoots {
        WorldOutputRoots { map_root: "map".into(), state_roots: vec!["history/states".into()], localisation_roots: vec!["localisation".into()] }
    }

    fn hash(byte: char) -> String {
        byte.to_string().repeat(64)
    }

    fn source(path: &str, byte: char) -> SourceFile {
        SourceFile { relative_path: path.into(), root_kind: "mod".into(), sha256: hash(byte) }
    }

    fn change(path: &str, byte: Option<char>) -> ProposedChange {
        ProposedChange { relative_path: path.into(), sha256: byte.map(hash), operation_ids: vec!["world".into()] }
    }

    fn manifest(entries: &[(&str, char)]) -> String {
        let files: Vec<String> = entries.iter().map(|(path, byte)| format!("{{\"relativePath\":\"{path}\",\"sha256\":\"{}\"}}", hash(*byte))).collect();
        format!("{{\"files\":[{}],\"version\":1}}\n", files.join(","))
    }

    #[test]
    fn country_outputs_are_tags_files_histories_units_flags_and_the_bookmark() {
        for yes in [
            "common/countries/AAA - Aster.txt",
            "history/countries/B2C - Name with spaces.txt",
            "history/units/AAA_world.txt",
            "gfx/flags/AAA.tga",
            "gfx/flags/medium/AAA.tga",
            "gfx/flags/small/Z99.tga",
            "common/countries/colors.txt",
            "common/country_tags/zz_world_countries.txt",
            "common/bookmarks/world.txt",
        ] {
            assert!(is_world_country_output(yes), "{yes}");
        }
        for no in [
            "common/countries/aaa - Aster.txt",
            "common/countries/AAA - .txt",
            "common/countries/AAA-Aster.txt",
            "common/countries/AAA - Aster.TXT",
            "history/units/AAA.txt",
            "gfx/flags/large/AAA.tga",
            "gfx/flags/AAAA.tga",
            "gfx/flags/AA.tga",
            "common/countries/sub/AAA - Aster.txt",
            "history/states/1-AAA - Aster.txt",
            "common/bookmarks/other.txt",
        ] {
            assert!(!is_world_country_output(no), "{no}");
        }
    }

    #[test]
    fn permits_list_the_map_outputs_of_a_world() {
        let permits = world_output_permits(&roots());
        for yes in [
            "map/provinces.bmp",
            "map/definition.csv",
            "map/railways.txt",
            "map/terrain/colormap_spring.dds",
            "map/terrain/colormap_rgb_cityemissivemask_a.dds",
            "map/strategicregions/12-Region.txt",
            "map/strategicregions/1.txt",
            "history/states/3-Somewhere.txt",
            "common/on_actions/world.txt",
            "common/ai_areas/world.txt",
            "common/ai_strategy_plans/world.txt",
            "localisation/english/world_l_english.yml",
            "localisation/replace/world_l_english.yml",
            "common/countries/AAA - Aster.txt",
        ] {
            assert!(permits.matches(yes), "{yes}");
        }
        for no in [
            "map/provinces.png",
            "map/terrain/colormap_Spring.dds",
            "map/terrain/colormap_.dds",
            "map/strategicregions/Region.txt",
            "map/strategicregions/sub/1.txt",
            "history/states/Somewhere.txt",
            "history/states/sub/1.txt",
            "localisation/french/world_l_english.yml",
            "localisation/world_l_english.yml",
            "other/map/provinces.bmp",
            "common/ideas/mine.txt",
            "notes/readme.txt",
        ] {
            assert!(!permits.matches(no), "{no}");
        }
        // Roots are compared exactly, as the TypeScript does.
        assert!(!permits.matches("Map/provinces.bmp"));
        let other = world_output_permits(&WorldOutputRoots {
            map_root: "mod/map".into(),
            state_roots: vec!["mod/history/states".into(), "mod/history/other".into()],
            localisation_roots: vec!["mod/localisation".into(), "mod/localisation_synced".into()],
        });
        assert!(other.matches("mod/map/provinces.bmp"));
        assert!(other.matches("mod/history/other/9-X.txt"));
        assert!(other.matches("mod/localisation_synced/replace/world_l_english.yml"));
        assert!(!other.matches("map/provinces.bmp"));
    }

    #[test]
    fn the_rule_as_data_agrees_with_the_predicate() {
        let permits = world_output_permits(&roots());
        let rule = permits.rule();
        let mut corpus: Vec<String> = Vec::new();
        for dir in [
            "map",
            "map/terrain",
            "map/strategicregions",
            "history/states",
            "history/countries",
            "common/countries",
            "history/units",
            "gfx/flags",
            "gfx/flags/small",
            "common/on_actions",
            "localisation/english",
            "localisation/replace",
            "localisation",
            "elsewhere",
        ] {
            for file in [
                "provinces.bmp",
                "definition.csv",
                "colormap_a1_.dds",
                "colormap_A.dds",
                "7-Name.txt",
                "7.txt",
                "x7.txt",
                "AAA - Name.txt",
                "AAA_world.txt",
                "AAA.tga",
                "world.txt",
                "world_l_english.yml",
                "colors.txt",
                "zz_world_countries.txt",
            ] {
                corpus.push(format!("{dir}/{file}"));
            }
        }
        corpus.extend(["notes.txt".to_string(), "map".to_string(), "history/states/a\nb/1.txt".to_string()]);
        for path in &corpus {
            assert_eq!(rule.matches(path), permits.matches(path), "{path}");
            assert_eq!(world_country_rule().matches(path), is_world_country_output(path), "{path}");
        }
    }

    #[test]
    fn a_world_records_its_outputs_and_deletes_the_ones_it_no_longer_writes() {
        let sources = WorldOutputSources {
            files: vec![
                source("map/provinces.bmp", 'a'),
                source("history/states/1-Old.txt", 'b'),
                source(WORLD_OUTPUT_MANIFEST, 'c'),
                source("notes/own.txt", 'd'),
            ],
            manifest_text: Some(manifest(&[("history/states/1-Old.txt", 'b'), ("map/provinces.bmp", 'a')])),
        };
        let proposed = vec![change("map/provinces.bmp", Some('e')), change("history/states/2-New.txt", Some('f')), change("notes/ignored.txt", Some('g'))];
        let changes = reconcile_world_outputs(&sources, &proposed, "world", &roots()).unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].relative_path, "history/states/1-Old.txt");
        assert_eq!(changes[0].content, None);
        assert_eq!(changes[0].operation_ids, ["world"]);
        assert_eq!(changes[1].relative_path, WORLD_OUTPUT_MANIFEST);
        assert_eq!(changes[1].media_type.as_deref(), Some("application/json"));
        let text = String::from_utf8(changes[1].content.clone().unwrap()).unwrap();
        assert_eq!(
            text,
            format!(
                "{{\"files\":[{{\"relativePath\":\"history/states/2-New.txt\",\"sha256\":\"{}\"}},{{\"relativePath\":\"map/provinces.bmp\",\"sha256\":\"{}\"}}],\"version\":1}}\n",
                hash('f'),
                hash('e')
            )
        );
    }

    #[test]
    fn a_hand_edited_output_blocks_regeneration_unless_the_countries_are_released() {
        let country = "history/countries/AAA - Aster.txt";
        let sources = WorldOutputSources {
            files: vec![source(country, 'x'), source("map/provinces.bmp", 'y'), source(WORLD_OUTPUT_MANIFEST, 'c')],
            manifest_text: Some(manifest(&[(country, 'a'), ("map/provinces.bmp", 'y')])),
        };
        let proposed = vec![change("map/provinces.bmp", Some('z'))];
        let blocked = plan_world_outputs(&sources, &proposed, "world", &roots(), &WorldOutputOptions::default()).unwrap_err();
        assert_eq!(blocked.code, "MANAGED_OUTPUT_EDITED");
        assert_eq!(blocked.details.as_ref().unwrap()["relativePath"], country);
        let released = plan_world_outputs(&sources, &proposed, "world", &roots(), &WorldOutputOptions { release_country_outputs: true }).unwrap();
        assert_eq!(released.released, [country]);
        assert!(released.deletions.is_empty());
        // A map output stays protected even then.
        let edited_map = WorldOutputSources {
            files: vec![source("map/provinces.bmp", 'x'), source(WORLD_OUTPUT_MANIFEST, 'c')],
            manifest_text: Some(manifest(&[("map/provinces.bmp", 'y')])),
        };
        let still = plan_world_outputs(&edited_map, &proposed, "world", &roots(), &WorldOutputOptions { release_country_outputs: true }).unwrap_err();
        assert_eq!(still.code, "MANAGED_OUTPUT_EDITED");
    }

    #[test]
    fn refresh_records_new_bytes_adopts_on_request_and_keeps_unscanned_outputs() {
        let state = "history/states/1-A.txt";
        let sources = WorldOutputSources {
            files: vec![source(state, 'a'), source("map/provinces.bmp", 'b'), source(WORLD_OUTPUT_MANIFEST, 'c')],
            manifest_text: Some(manifest(&[(state, 'a'), ("map/provinces.bmp", 'b'), ("map/rivers.bmp", 'r'), ("history/states/2-Gone.txt", 'g')])),
        };
        let none = WorldRefreshOptions::default();
        // A write of a recorded state records its new hash; the others stay.
        let refresh = refresh_world_outputs(&sources, &[change(state, Some('n'))], None, false, &roots(), &none).unwrap().unwrap();
        assert_eq!(refresh.refreshed, [state]);
        assert!(refresh.dropped.is_empty());
        let content = refresh.content.unwrap();
        assert!(content.contains(&hash('n')));
        // Adopting every output drops the state files the scan lacks but keeps the unscanned bitmap.
        let adopt =
            refresh_world_outputs(&sources, &[], None, false, &roots(), &WorldRefreshOptions { adopt_all: true, adopt_unrecorded: false }).unwrap().unwrap();
        assert_eq!(adopt.dropped, ["history/states/2-Gone.txt"]);
        assert_eq!(adopt.unscanned, ["map/rivers.bmp"]);
        // A state file the request creates joins the inventory, a country file does not.
        let created = refresh_world_outputs(
            &sources,
            &[change("history/states/9-New.txt", Some('q')), change("history/countries/BBB - Boreal.txt", Some('w'))],
            None,
            false,
            &roots(),
            &none,
        )
        .unwrap()
        .unwrap();
        assert_eq!(created.added, ["history/states/9-New.txt"]);
        // No inventory, no refresh; a deleted inventory, no refresh.
        let bare = WorldOutputSources { files: vec![source(state, 'a')], manifest_text: None };
        assert!(refresh_world_outputs(&bare, &[], None, false, &roots(), &none).unwrap().is_none());
        assert!(refresh_world_outputs(&sources, &[], None, true, &roots(), &none).unwrap().is_none());
    }

    #[test]
    fn the_inventory_text_is_read_from_the_scanned_mod_file() {
        let scanned = |root_kind: RootKind, bytes: &[u8]| ScannedFile {
            absolute_path: "/synthetic/x".into(),
            display_path: "mod:x".into(),
            relative_path: WORLD_OUTPUT_MANIFEST.to_uppercase(),
            root_kind,
            load_order: 1,
            size: bytes.len() as u64,
            modified_ms: 0,
            sha256: hash('a'),
            bytes: bytes.to_vec(),
            shadowed_by: None,
        };
        let from_mod = WorldOutputSources::from_scan(&[scanned(RootKind::Mod, b"{}")]);
        assert_eq!(from_mod.manifest_text.as_deref(), Some("{}"));
        assert_eq!(from_mod.files[0].root_kind, "mod");
        let from_game = WorldOutputSources::from_scan(&[scanned(RootKind::Game, b"{}")]);
        assert_eq!(from_game.manifest_text, None);
    }

    #[test]
    fn posix_helpers_follow_node() {
        assert_eq!(dirname("a/b/c.txt"), "a/b");
        assert_eq!(dirname("c.txt"), ".");
        assert_eq!(dirname("a/b/"), "a");
        assert_eq!(basename("a/b/c.txt"), "c.txt");
        assert_eq!(basename("a/b/"), "b");
    }
}
