//! Tests of `source_analysis.rs`, ported from the source-discovery cases of
//! `tests/unit/probability.test.ts` and `tests/unit/probability-requested-outputs.test.ts`, on
//! synthetic Clausewitz text.

use hoi4_core::canonical::sha256_hex;
use hoi4_core::files::{RootKind, ScannedFile};
use serde_json::{Value, json};

use super::*;
use crate::corpus::TextStore;

fn scanned(relative: &str, text: &str) -> ScannedFile {
    let bytes = text.as_bytes().to_vec();
    ScannedFile {
        absolute_path: format!("C:/synthetic/{relative}"),
        display_path: format!("mod:{relative}"),
        relative_path: relative.to_string(),
        root_kind: RootKind::Mod,
        load_order: 1,
        size: bytes.len() as u64,
        modified_ms: 0,
        sha256: sha256_hex(&bytes),
        bytes,
        shadowed_by: None,
    }
}

fn shadowed(relative: &str, text: &str) -> ScannedFile {
    ScannedFile { shadowed_by: Some("mod:other.txt".to_string()), ..scanned(relative, text) }
}

fn empty_store() -> TextStore {
    TextStore::new(Vec::new())
}

fn ids(surface: &WeightedSurface<'_>) -> Vec<String> {
    surface.candidates.iter().map(|candidate| candidate.id.clone()).collect()
}

fn pool(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_string()).collect()
}

fn path_source(path: &str) -> SourceInput {
    SourceInput { path: Some(path.to_string()), ..SourceInput::default() }
}

fn inline_source(text: &str) -> SourceInput {
    SourceInput { inline_clausewitz: Some(text.to_string()), ..SourceInput::default() }
}

const DECISIONS: &str = "
death_decisions = {
  death_consume_another_island = {
    days_remove = -1
    available = { check_variable = { var = death_souls value = 5 compare = greater_than } }
    ai_will_do = { base = 1 modifier = { factor = 3 check_variable = { var = death_souls value = 8 compare = greater_than } } }
    complete_effect = { add_political_power = 1 }
  }
  death_timed_mission = {
    days_mission_timeout = 30
    ai_will_do = { base = 2 }
    timeout_effect = { add_political_power = -1 }
  }
}
";

const EVENTS: &str = "
add_namespace = chaos
country_event = {
  id = chaos.1
  trigger = { always = yes }
  mean_time_to_happen = { days = 10 modifier = { factor = 2 check_variable = { var = pressure value = 5 compare = greater_than } } }
  option = { name = chaos.1.a trigger = { always = no } ai_chance = { base = 1 } }
  option = { name = chaos.1.b ai_chance = { base = 3 } }
  option = { ai_chance = { base = 5 } }
}
news_event = {
  id = chaos.2
  option = { name = chaos.2.a ai_chance = { base = 1 } }
}
";

fn discover<'a, 't: 'a>(
    corpus: &'a Corpus<'t>,
    adapter: AdapterId,
    source: &SourceInput,
    inline: Option<&'a SourceDocument<'a>>,
    pool: &[String],
) -> Result<WeightedSurface<'a>, ServiceError> {
    discover_weighted_surface(corpus, "rev-1", adapter, source, inline, pool)
}

#[test]
fn discovers_the_event_mtth_and_option_pools_of_a_file() {
    let store = TextStore::new(vec![scanned("events/chaos.txt", EVENTS)]);
    let corpus = Corpus::new(&store);
    let mtth = discover(&corpus, AdapterId::EventMeanTimeToHappen, &path_source("events/chaos.txt"), None, &[]).unwrap();
    assert_eq!(ids(&mtth), vec!["chaos.1".to_string()]);
    let candidate = &mtth.candidates[0];
    assert!(candidate.weight_block.is_some() && candidate.eligibility_block.is_some());
    assert_eq!((candidate.source_kind.as_str(), candidate.default_value.as_str()), ("country_event", "0"));
    assert_eq!(candidate.metadata.get("eventId"), Some(&json!("chaos.1")));
    assert!(mtth.pool_complete);
    assert_eq!(mtth.source_revision, "rev-1");
    assert_eq!(mtth.files_scanned, vec!["mod:events/chaos.txt".to_string()]);
    let provenance = &candidate.provenance[0];
    assert_eq!((provenance.path.as_str(), provenance.root_kind.as_str(), provenance.symbol.as_deref()), ("mod:events/chaos.txt", "mod", Some("chaos.1")));
    assert_eq!(provenance.source_hash, store.files()[0].sha256);
    assert_eq!(provenance.location.as_ref().unwrap()["start"]["line"], json!(3));

    let options =
        discover(&corpus, AdapterId::EventOptionAiChance, &SourceInput { identifier: Some("chaos.1".into()), ..path_source("events/chaos.txt") }, None, &[])
            .unwrap();
    // Options sort by id; the unnamed option takes a positional id.
    assert_eq!(ids(&options), vec!["chaos.1.a".to_string(), "chaos.1.b".to_string(), "chaos.1.option.3".to_string()]);
    assert!(options.pool_complete);
    assert!(options.candidates[0].eligibility_block.is_some() && options.candidates[1].eligibility_block.is_none());
    assert_eq!(options.candidates[2].metadata.get("optionIndex"), Some(&json!(2)));
    assert_eq!(options.id, "chaos.1");
}

#[test]
fn a_declared_subset_of_an_event_option_pool_is_not_complete() {
    let store = TextStore::new(vec![scanned("events/chaos.txt", EVENTS)]);
    let corpus = Corpus::new(&store);
    let source = SourceInput { identifier: Some("chaos.1".into()), ..path_source("events/chaos.txt") };
    let partial = discover(&corpus, AdapterId::EventOptionAiChance, &source, None, &pool(&["chaos.1.a", "chaos.1.b"])).unwrap();
    assert_eq!(ids(&partial), vec!["chaos.1.a".to_string(), "chaos.1.b".to_string()]);
    assert!(!partial.pool_complete);
    // Naming the event stands for every option of it.
    let by_event = discover(&corpus, AdapterId::EventOptionAiChance, &source, None, &pool(&["chaos.1"])).unwrap();
    assert_eq!(by_event.candidates.len(), 3);
    assert!(by_event.pool_complete);
}

#[test]
fn reports_a_declared_candidate_that_is_missing_and_keeps_the_pool_incomplete() {
    let store = TextStore::new(vec![scanned("common/decisions/d.txt", DECISIONS)]);
    let corpus = Corpus::new(&store);
    let surface = discover(
        &corpus,
        AdapterId::DecisionAiWillDo,
        &path_source("common/decisions/d.txt"),
        None,
        &pool(&["death_consume_another_island", "missing_decision"]),
    )
    .unwrap();
    assert_eq!(ids(&surface), vec!["death_consume_another_island".to_string()]);
    assert!(!surface.pool_complete);
    assert_eq!(surface.unsupported.len(), 1);
    assert_eq!(surface.unsupported[0].code, "CANDIDATE_NOT_FOUND");
    assert_eq!(surface.unsupported[0].candidate_id.as_deref(), Some("missing_decision"));
    let complete =
        discover(&corpus, AdapterId::DecisionAiWillDo, &path_source("common/decisions/d.txt"), None, &pool(&["death_consume_another_island"])).unwrap();
    assert!(complete.pool_complete && complete.unsupported.is_empty());
    let unpooled = discover(&corpus, AdapterId::DecisionAiWillDo, &path_source("common/decisions/d.txt"), None, &[]).unwrap();
    assert!(!unpooled.pool_complete);
}

#[test]
fn several_event_pools_without_an_identifier_are_not_normalizable() {
    let store = TextStore::new(vec![scanned("events/chaos.txt", EVENTS)]);
    let corpus = Corpus::new(&store);
    let surface = discover(&corpus, AdapterId::EventOptionAiChance, &path_source("events/chaos.txt"), None, &[]).unwrap();
    assert_eq!(surface.candidates.len(), 4);
    assert!(!surface.pool_complete);
    assert_eq!(surface.unsupported[0].code, "MULTIPLE_CATEGORICAL_POOLS");
}

#[test]
fn an_unknown_identifier_and_an_empty_surface_are_refused() {
    let store = TextStore::new(vec![scanned("events/chaos.txt", EVENTS)]);
    let corpus = Corpus::new(&store);
    let error = discover(
        &corpus,
        AdapterId::EventMeanTimeToHappen,
        &SourceInput { identifier: Some("nothing.9".into()), ..path_source("events/chaos.txt") },
        None,
        &[],
    )
    .err()
    .unwrap();
    assert_eq!(error.code, "PROBABILITY_IDENTIFIER_NOT_FOUND");
    assert_eq!(error.details.as_ref().unwrap()["identifier"], json!("nothing.9"));
    let error = discover(&corpus, AdapterId::DirectRandom, &path_source("events/chaos.txt"), None, &[]).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_SURFACE_EMPTY");
    assert_eq!(error.details.as_ref().unwrap()["adapterId"], json!("direct_random"));
}

#[test]
fn an_identifier_matches_a_candidate_id_or_any_string_metadata_value() {
    let store = TextStore::new(vec![scanned("events/chaos.txt", EVENTS)]);
    let corpus = Corpus::new(&store);
    // chaos.2 is an event id (metadata), not an option id.
    let surface =
        discover(&corpus, AdapterId::EventOptionAiChance, &SourceInput { identifier: Some("chaos.2".into()), ..path_source("events/chaos.txt") }, None, &[])
            .unwrap();
    assert_eq!(ids(&surface), vec!["chaos.2.a".to_string()]);
    // An option id selects its whole event pool.
    let surface =
        discover(&corpus, AdapterId::EventOptionAiChance, &SourceInput { identifier: Some("chaos.1.b".into()), ..path_source("events/chaos.txt") }, None, &[])
            .unwrap();
    assert_eq!(surface.candidates.len(), 3);
    assert!(surface.pool_complete);
}

#[test]
fn treats_days_remove_minus_one_as_a_decision_and_keeps_a_timed_mission_on_the_mission_adapter() {
    let store = TextStore::new(vec![scanned("common/decisions/010_death.txt", DECISIONS)]);
    let corpus = Corpus::new(&store);
    let source = path_source("common/decisions/010_death.txt");
    let decisions = discover(&corpus, AdapterId::DecisionAiWillDo, &source, None, &[]).unwrap();
    assert_eq!(ids(&decisions), vec!["death_consume_another_island".to_string()]);
    assert_eq!(decisions.candidates[0].source_kind, "decision");
    assert_eq!(decisions.candidates[0].metadata.get("category"), Some(&json!("death_decisions")));
    assert!(decisions.candidates[0].eligibility_block.is_some());
    let missions = discover(&corpus, AdapterId::MissionAiWillDo, &source, None, &[]).unwrap();
    assert_eq!(ids(&missions), vec!["death_timed_mission".to_string()]);
    assert_eq!(missions.candidates[0].source_kind, "mission");
    let flagged = inline_source("cat = { m = { is_mission = yes ai_will_do = { base = 1 } } d = { is_mission = no ai_will_do = { base = 1 } } }");
    let inline = InlineSource::from_input(&flagged).unwrap();
    let doc = inline.document();
    let missions = discover(&corpus, AdapterId::MissionAiWillDo, &flagged, Some(&doc), &[]).unwrap();
    assert_eq!(ids(&missions), vec!["m".to_string()]);
}

#[test]
fn refuses_an_explicit_adapter_that_matches_nothing_and_names_the_adapters_that_do() {
    let store = TextStore::new(vec![scanned("common/decisions/010_death.txt", "death_decisions = { death_a = { ai_will_do = { base = 1 } } }")]);
    let corpus = Corpus::new(&store);
    let source = path_source("common/decisions/010_death.txt");
    let error = resolve_source_backed_adapter(&corpus, "rev-1", &source, None, &pool(&["death_a"]), Some(AdapterId::MissionAiWillDo)).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_SURFACE_EMPTY");
    assert!(error.message.contains("decision_ai_will_do"), "{}", error.message);
    assert!(error.message.starts_with("Adapter mission_ai_will_do found no matching weighted blocks in this source; adapters with weighted blocks here: "));
    let details = error.details.as_ref().unwrap();
    assert_eq!(details["requestedAdapter"], json!("mission_ai_will_do"));
    assert_eq!(details["availableAdapters"][0]["adapterId"], json!("decision_ai_will_do"));
    // The honoured explicit adapter and the unique inferred adapter both resolve.
    assert_eq!(resolve_source_backed_adapter(&corpus, "rev-1", &source, None, &[], Some(AdapterId::DecisionAiWillDo)).unwrap(), AdapterId::DecisionAiWillDo);
    assert_eq!(resolve_source_backed_adapter(&corpus, "rev-1", &source, None, &[], None).unwrap(), AdapterId::DecisionAiWillDo);
}

#[test]
fn an_explicit_adapter_with_no_alternatives_names_none() {
    let store = TextStore::new(vec![scanned("common/decisions/e.txt", "x = { y = { icon = foo } }")]);
    let corpus = Corpus::new(&store);
    let error =
        resolve_source_backed_adapter(&corpus, "rev", &path_source("common/decisions/e.txt"), None, &[], Some(AdapterId::DecisionAiWillDo)).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_SURFACE_EMPTY");
    assert_eq!(error.message, "Adapter decision_ai_will_do found no matching weighted blocks in this source");
    let inferred = resolve_source_backed_adapter(&corpus, "rev", &path_source("common/decisions/e.txt"), None, &[], None).err().unwrap();
    assert_eq!(inferred.code, "PROBABILITY_SURFACE_EMPTY");
    assert_eq!(inferred.message, "No weighted blocks matched this request");
    assert_eq!(inferred.details.as_ref().unwrap()["availableAdapters"], json!([]));
}

#[test]
fn several_matching_adapters_are_ambiguous_until_the_identifier_narrows_them() {
    let text = "
country_event = {
  id = mix.1
  mean_time_to_happen = { days = 5 }
  option = { name = mix.1.a ai_chance = { base = 1 } }
}
";
    let store = TextStore::new(vec![scanned("events/mix.txt", text)]);
    let corpus = Corpus::new(&store);
    let source = path_source("events/mix.txt");
    let error = resolve_source_backed_adapter(&corpus, "rev", &source, None, &[], None).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_ADAPTER_AMBIGUOUS");
    let matching = error.details.as_ref().unwrap()["matchingAdapters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["adapterId"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    // Equal counts fall back to the adapter name in code-unit order.
    assert_eq!(matching, vec!["event_mean_time_to_happen".to_string(), "event_option_ai_chance".to_string()]);
    // The identifier `mix.1.a` is an option id and only the option adapter lists it.
    let narrowed =
        resolve_source_backed_adapter(&corpus, "rev", &SourceInput { identifier: Some("mix.1.a".into()), ..source.clone() }, None, &[], None).unwrap();
    assert_eq!(narrowed, AdapterId::EventOptionAiChance);
    // A requested custom pool is not source-backed and falls through to inference.
    let error = resolve_source_backed_adapter(&corpus, "rev", &source, None, &[], Some(AdapterId::CustomWeightedPool)).err().unwrap();
    assert_eq!(error.details.as_ref().unwrap()["requestedAdapter"], json!("custom_weighted_pool"));
}

#[test]
fn selects_a_complete_random_list_pool_from_the_parent_block_line() {
    let source = SourceInput { line: Some(1), ..inline_source("random_list = {\n 1 = { add_stability = 0.1 }\n 99 = { add_war_support = 0.1 }\n}") };
    let inline = InlineSource::from_input(&source).unwrap();
    let doc = inline.document();
    let store = empty_store();
    let corpus = Corpus::new(&store);
    let surface = discover(&corpus, AdapterId::RandomList, &source, Some(&doc), &[]).unwrap();
    assert_eq!(surface.candidates.len(), 2);
    assert!(surface.pool_complete);
    assert_eq!(surface.files_scanned, vec!["proposed:inline-probability-source.txt".to_string()]);
    assert_eq!(surface.candidates[0].id, "proposed/inline-probability-source.txt:1.entry.1");
    assert_eq!(surface.candidates[0].default_value, "1");
    assert_eq!(surface.candidates[0].provenance[0].root_kind, "fixture");
    assert_eq!(surface.candidates[0].metadata.get("poolStartLine"), Some(&json!(1)));
    assert_eq!(surface.candidates[0].metadata.get("poolEndLine"), Some(&json!(4)));
    assert_eq!(surface.id, "random_list-workspace-scan");
    // An inline source the caller did not parse is refused, not read as empty.
    let all = discover(&corpus, AdapterId::RandomList, &inline_source("random_list = { 1 = { } 2 = { } }"), None, &[]);
    assert_eq!(all.err().unwrap().code, "PROBABILITY_INLINE_SOURCE_MISSING");
}

#[test]
fn retains_the_enclosing_random_lists_of_a_nested_pool() {
    let text = "random_list = {\n 25 = { add_stability = 0.1 }\n 75 = {\n  random_list = {\n   1 = { add_war_support = 0.1 }\n   3 = { add_political_power = 10 }\n  }\n }\n}";
    let source = SourceInput { line: Some(4), ..inline_source(text) };
    let inline = InlineSource::from_input(&source).unwrap();
    let doc = inline.document();
    let store = empty_store();
    let corpus = Corpus::new(&store);
    let surface = discover(&corpus, AdapterId::RandomList, &source, Some(&doc), &[]).unwrap();
    // The inner pool is the smallest pool containing line 4.
    assert_eq!(
        ids(&surface),
        vec!["proposed/inline-probability-source.txt:4.entry.1".to_string(), "proposed/inline-probability-source.txt:4.entry.2".to_string()]
    );
    assert!(surface.pool_complete);
    for candidate in &surface.candidates {
        let parents = candidate.parent_random_pools.as_ref().unwrap();
        assert_eq!(parents.len(), 1);
        assert_eq!(parents[0].id, "proposed/inline-probability-source.txt:1");
        assert_eq!(parents[0].selected_entry_index, 1);
        assert_eq!(parents[0].candidates.len(), 2);
        assert!(parents[0].candidates.iter().all(|parent| parent.parent_random_pools.is_none()));
        assert!(candidate.provenance[0].ast_path.is_some() || candidate.provenance[0].location.is_some());
    }
    // The outer pool has no parents.
    let outer = discover(&corpus, AdapterId::RandomList, &SourceInput { line: Some(1), ..inline_source(text) }, Some(&doc), &[]).unwrap();
    assert_eq!(outer.candidates.len(), 2);
    assert!(outer.candidates.iter().all(|candidate| candidate.parent_random_pools.is_none()));
}

#[test]
fn an_event_line_selects_the_pool_of_the_event_it_falls_in() {
    let store = TextStore::new(vec![scanned("events/chaos.txt", EVENTS)]);
    let corpus = Corpus::new(&store);
    // Line 13 is the option of chaos.2.
    let surface = discover(&corpus, AdapterId::EventOptionAiChance, &SourceInput { line: Some(13), ..path_source("events/chaos.txt") }, None, &[]).unwrap();
    assert_eq!(ids(&surface), vec!["chaos.2.a".to_string()]);
    assert!(surface.pool_complete);
    // A line outside every block selects nothing.
    let error = discover(&corpus, AdapterId::EventOptionAiChance, &SourceInput { line: Some(2), ..path_source("events/chaos.txt") }, None, &[]).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_SURFACE_EMPTY");
}

#[test]
fn discovers_focuses_only_inside_a_focus_tree() {
    let text = "focus_tree = { id = t focus = { id = first available = { always = yes } prerequisite = { focus = a } prerequisite = { focus = b } bypass = { always = no } ai_will_do = { factor = 2 } } }\nfocus = { id = stray ai_will_do = { factor = 1 } }";
    let store = TextStore::new(vec![scanned("common/national_focus/t.txt", text)]);
    let corpus = Corpus::new(&store);
    let surface = discover(&corpus, AdapterId::NationalFocusAiWillDo, &SourceInput::default(), None, &pool(&["first"])).unwrap();
    assert_eq!(ids(&surface), vec!["first".to_string()]);
    assert!(surface.pool_complete);
    let candidate = &surface.candidates[0];
    assert!(candidate.weight_block.is_some() && candidate.eligibility_block.is_some());
    assert_eq!(candidate.metadata.get("prerequisiteBlocks"), Some(&json!(2)));
    assert_eq!(candidate.metadata.get("hasBypass"), Some(&json!(true)));
    assert_eq!(candidate.source_kind, "focus");
    assert_eq!(surface.id, "national_focus_ai_will_do-workspace-scan");
    let all = discover(&corpus, AdapterId::NationalFocusAiWillDo, &SourceInput::default(), None, &[]).unwrap();
    assert_eq!(all.candidates.len(), 1);
}

#[test]
fn technologies_and_doctrines_need_their_own_folders() {
    let tech = "technologies = { gwtank = { allow = { always = yes } ai_will_do = { factor = 2 } } @macro = { ai_will_do = { factor = 1 } } plain = { start_year = 1936 } }";
    let doctrine = "grand_battle_plan = { ai_will_do = { factor = 3 } available = { always = yes } }";
    let store = TextStore::new(vec![
        scanned("common/technologies/armor.txt", tech),
        scanned("common/doctrines/land.txt", doctrine),
        scanned("common/other/armor.txt", tech),
    ]);
    let corpus = Corpus::new(&store);
    let techs = discover(&corpus, AdapterId::TechnologyAiWillDo, &SourceInput::default(), None, &[]).unwrap();
    assert_eq!(ids(&techs), vec!["gwtank".to_string()]);
    assert_eq!(techs.candidates[0].source_kind, "technology");
    assert!(techs.candidates[0].eligibility_block.is_some());
    assert_eq!(techs.candidates[0].metadata.get("sourcePath"), Some(&json!("common/technologies/armor.txt")));
    let doctrines = discover(&corpus, AdapterId::DoctrineAiWillDo, &SourceInput::default(), None, &[]).unwrap();
    assert_eq!(ids(&doctrines), vec!["grand_battle_plan".to_string()]);
    assert_eq!(doctrines.candidates[0].source_kind, "doctrine");
    // The technology walker does not read the doctrine folder and the doctrine walker not the technology folder.
    assert_eq!(
        discover(&corpus, AdapterId::DoctrineAiWillDo, &path_source("common/technologies/armor.txt"), None, &[]).err().unwrap().code,
        "PROBABILITY_SURFACE_EMPTY"
    );
    assert_eq!(
        discover(&corpus, AdapterId::TechnologyAiWillDo, &path_source("common/doctrines/land.txt"), None, &[]).err().unwrap().code,
        "PROBABILITY_SURFACE_EMPTY"
    );
}

#[test]
fn decisions_outside_the_decision_folder_are_ignored_unless_the_source_is_inline() {
    let body = "policy = { transfer = { ai_will_do = { base = 55 } } }";
    let store = TextStore::new(vec![scanned("common/other/transfer.txt", body)]);
    let corpus = Corpus::new(&store);
    assert_eq!(discover(&corpus, AdapterId::DecisionAiWillDo, &SourceInput::default(), None, &[]).err().unwrap().code, "PROBABILITY_SURFACE_EMPTY");
    let source = inline_source(body);
    let inline = InlineSource::from_input(&source).unwrap();
    let doc = inline.document();
    let found = discover(&corpus, AdapterId::DecisionAiWillDo, &source, Some(&doc), &[]).unwrap();
    assert_eq!(ids(&found), vec!["transfer".to_string()]);
}

#[test]
fn a_decision_ignores_its_own_trigger_blocks_and_event_namespaces() {
    let text = "
cat = { allowed = { ai_will_do = { base = 1 } } real = { ai_will_do = { base = 1 } } }
country_event = { id = e.1 ai_will_do = { base = 1 } }
focus_tree = { f = { ai_will_do = { base = 1 } } }
";
    let store = TextStore::new(vec![scanned("common/decisions/x.txt", text)]);
    let corpus = Corpus::new(&store);
    let surface = discover(&corpus, AdapterId::DecisionAiWillDo, &SourceInput::default(), None, &[]).unwrap();
    assert_eq!(ids(&surface), vec!["real".to_string()]);
}

#[test]
fn discovers_direct_random_and_ai_strategy_blocks_with_their_line_ids() {
    let text = "effect = {\n random = { chance = 30 add_stability = 1 }\n random = { add_war_support = 1 }\n}\nai_strategy = { type = research_tech id = jet_aircraft value = 50 }\nai_strategy = { type = ignore value = 1 }\nai_strategy = { type = focus value = 10 }\n";
    let store = TextStore::new(vec![scanned("events/r.txt", text)]);
    let corpus = Corpus::new(&store);
    let random = discover(&corpus, AdapterId::DirectRandom, &SourceInput::default(), None, &[]).unwrap();
    assert_eq!(ids(&random), vec!["events/r.txt:2".to_string()]);
    assert_eq!(random.candidates[0].value_expression.as_deref(), Some("30"));
    assert!(random.pool_complete);
    assert_eq!(random.candidates[0].metadata.get("randomBlockId"), Some(&json!("events/r.txt:2")));
    let strategy = discover(&corpus, AdapterId::AiStrategyFactor, &SourceInput::default(), None, &[]).unwrap();
    assert_eq!(ids(&strategy), vec!["focus:unspecified:events/r.txt:7".to_string(), "research_tech:jet_aircraft:events/r.txt:5".to_string()]);
    assert_eq!(strategy.candidates[1].value_expression.as_deref(), Some("50"));
    assert_eq!(strategy.candidates[1].metadata.get("strategyType"), Some(&json!("research_tech")));
    assert_eq!(strategy.candidates[1].default_value, "0");
}

#[test]
fn a_path_selects_active_text_files_by_suffix_and_refuses_an_unknown_path() {
    let store = TextStore::new(vec![
        scanned("common/decisions/a.txt", "c = { one = { ai_will_do = { base = 1 } } }"),
        shadowed("common/decisions/b.txt", "c = { two = { ai_will_do = { base = 1 } } }"),
        scanned("common/decisions/c.md", "c = { three = { ai_will_do = { base = 1 } } }"),
        scanned("Common\\decisions\\D.TXT", "c = { four = { ai_will_do = { base = 1 } } }"),
    ]);
    let corpus = Corpus::new(&store);
    let all = discover(&corpus, AdapterId::DecisionAiWillDo, &SourceInput::default(), None, &[]).unwrap();
    assert_eq!(ids(&all), vec!["four".to_string(), "one".to_string()]);
    assert_eq!(all.files_scanned, vec!["mod:common/decisions/a.txt".to_string(), "mod:Common\\decisions\\D.TXT".to_string()]);
    let suffix = discover(&corpus, AdapterId::DecisionAiWillDo, &path_source("./Decisions/A.txt"), None, &[]).unwrap();
    assert_eq!(ids(&suffix), vec!["one".to_string()]);
    assert_eq!(suffix.id, "./Decisions/A.txt");
    let error = discover(&corpus, AdapterId::DecisionAiWillDo, &path_source("decisions/b.txt"), None, &[]).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_SOURCE_NOT_FOUND");
    let error = discover(&corpus, AdapterId::DecisionAiWillDo, &path_source("decisions/c.md"), None, &[]).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_SOURCE_NOT_FOUND");
}

#[test]
fn an_expected_hash_must_match_every_selected_file() {
    let store = TextStore::new(vec![scanned("common/decisions/a.txt", "c = { one = { ai_will_do = { base = 1 } } }")]);
    let corpus = Corpus::new(&store);
    let good = store.files()[0].sha256.clone();
    let source = SourceInput { expected_source_hash: Some(good.clone()), ..path_source("common/decisions/a.txt") };
    assert!(discover(&corpus, AdapterId::DecisionAiWillDo, &source, None, &[]).is_ok());
    let stale = SourceInput { expected_source_hash: Some("0".repeat(64)), ..source };
    let error = discover(&corpus, AdapterId::DecisionAiWillDo, &stale, None, &[]).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_SOURCE_STALE");
    assert_eq!(error.details.as_ref().unwrap()["actualSourceHashes"], json!([good]));
}

#[test]
fn a_frozen_snapshot_is_hash_bound_and_read_at_its_logical_domain_path() {
    let before = "policy = { transfer = { ai_will_do = { base = 55 modifier = { factor = 0 capped = yes } } } }";
    let store = TextStore::new(vec![scanned("docs/evidence/transfer-before.txt", before), shadowed("docs/evidence/gone.txt", before)]);
    let corpus = Corpus::new(&store);
    let hash = store.files()[0].sha256.clone();
    let frozen = SourceInput {
        path: Some("common/decisions/transfer.txt".into()),
        snapshot_path: Some("docs/evidence/transfer-before.txt".into()),
        expected_source_hash: Some(hash.clone()),
        identifier: Some("transfer".into()),
        ..SourceInput::default()
    };
    let surface = discover(&corpus, AdapterId::DecisionAiWillDo, &frozen, None, &pool(&["transfer"])).unwrap();
    assert_eq!(ids(&surface), vec!["transfer".to_string()]);
    assert!(surface.pool_complete);
    // The file keeps its own display path and hash while the logical path decides the domain.
    assert_eq!(surface.files_scanned, vec!["mod:docs/evidence/transfer-before.txt".to_string()]);
    assert_eq!(surface.candidates[0].provenance[0].source_hash, hash);
    // The same file read as an ordinary path is not a decision file.
    let plain = SourceInput {
        snapshot_path: None,
        expected_source_hash: None,
        identifier: None,
        path: Some("docs/evidence/transfer-before.txt".into()),
        ..frozen.clone()
    };
    assert_eq!(discover(&corpus, AdapterId::DecisionAiWillDo, &plain, None, &[]).err().unwrap().code, "PROBABILITY_SURFACE_EMPTY");

    let stale = SourceInput { expected_source_hash: Some("0".repeat(64)), ..frozen.clone() };
    assert_eq!(discover(&corpus, AdapterId::DecisionAiWillDo, &stale, None, &[]).err().unwrap().code, "PROBABILITY_SOURCE_STALE");
    for contract in [
        SourceInput { path: None, ..frozen.clone() },
        SourceInput { expected_source_hash: None, ..frozen.clone() },
        SourceInput { inline_clausewitz: Some("x = {}".into()), ..frozen.clone() },
        SourceInput { virtual_patch: Some("x = {}".into()), ..frozen.clone() },
    ] {
        assert_eq!(discover(&corpus, AdapterId::DecisionAiWillDo, &contract, None, &[]).err().unwrap().code, "PROBABILITY_SNAPSHOT_CONTRACT_REQUIRED");
    }
    for missing in ["docs/evidence/absent.txt", "docs/evidence/gone.txt"] {
        let source = SourceInput { snapshot_path: Some(missing.into()), ..frozen.clone() };
        let error = discover(&corpus, AdapterId::DecisionAiWillDo, &source, None, &[]).err().unwrap();
        assert_eq!(error.code, "PROBABILITY_SNAPSHOT_NOT_FOUND");
    }
}

#[test]
fn a_virtual_patch_replaces_inline_text_and_hashes_the_text() {
    let both = SourceInput {
        virtual_patch: Some("random = { chance = 7 }".into()),
        inline_clausewitz: Some("random = { chance = 9 }".into()),
        ..SourceInput::default()
    };
    let inline = InlineSource::from_input(&both).unwrap();
    let doc = inline.document();
    let store = empty_store();
    let corpus = Corpus::new(&store);
    let surface = discover(&corpus, AdapterId::DirectRandom, &both, Some(&doc), &[]).unwrap();
    assert_eq!(surface.candidates[0].value_expression.as_deref(), Some("7"));
    assert_eq!(
        surface.source_hash,
        hash_canonical(&json!({ "proposed:inline-probability-source.txt": hash_canonical(&json!({ "text": "random = { chance = 7 }" })) }))
    );
    assert!(InlineSource::from_input(&SourceInput::default()).is_none());
}

#[test]
fn the_inventory_counts_every_adapter_and_sorts_by_adapter_name() {
    let text = "
country_event = {
  id = mix.1
  mean_time_to_happen = { days = 5 }
  option = { name = mix.1.a ai_chance = { base = 1 } }
  option = { name = mix.1.b ai_chance = { base = 1 } }
}
";
    let store = TextStore::new(vec![scanned("events/mix.txt", text)]);
    let corpus = Corpus::new(&store);
    let inventory = inventory_weighted_surfaces(&corpus, "rev-9", &path_source("events/mix.txt"), None, &[], None).unwrap();
    assert_eq!(inventory.source_revision, "rev-9");
    assert_eq!(inventory.files_scanned, vec!["mod:events/mix.txt".to_string()]);
    let names: Vec<&str> = inventory.adapters.iter().map(|entry| entry.adapter_id.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
    assert_eq!(names.len(), 10);
    let options = inventory.adapters.iter().find(|entry| entry.adapter_id == AdapterId::EventOptionAiChance).unwrap();
    assert_eq!((options.candidate_count, options.identifier_match_count, options.candidate_pool_match_count), (2, 2, 2));
    assert_eq!(options.example_candidate_ids, vec!["mix.1.a".to_string(), "mix.1.b".to_string()]);
    assert_eq!(options.source_paths, vec!["mod:events/mix.txt".to_string()]);
    assert_eq!(options.candidate_catalog[0].id, "mix.1.a");
    assert_eq!(options.candidate_catalog[0].provenance[0].symbol.as_deref(), Some("mix.1.a"));
    let wire = serde_json::to_value(options).unwrap();
    assert_eq!(wire["adapterId"], json!("event_option_ai_chance"));
    assert_eq!(wire["candidateCatalog"][0]["id"], json!("mix.1.a"));
    // Identifier and candidate pool counts narrow the match counts, not the candidate counts.
    let narrowed = inventory_weighted_surfaces(
        &corpus,
        "rev-9",
        &SourceInput { identifier: Some("mix.1.a".into()), ..path_source("events/mix.txt") },
        None,
        &pool(&["mix.1.b"]),
        None,
    )
    .unwrap();
    let options = narrowed.adapters.iter().find(|entry| entry.adapter_id == AdapterId::EventOptionAiChance).unwrap();
    assert_eq!((options.candidate_count, options.identifier_match_count, options.candidate_pool_match_count), (2, 1, 1));
    let mtth = narrowed.adapters.iter().find(|entry| entry.adapter_id == AdapterId::EventMeanTimeToHappen).unwrap();
    assert_eq!((mtth.candidate_count, mtth.identifier_match_count, mtth.candidate_pool_match_count), (1, 0, 0));
    // A restricted adapter list is honoured and the custom pool never appears.
    let only =
        inventory_weighted_surfaces(&corpus, "r", &path_source("events/mix.txt"), None, &[], Some(&[AdapterId::RandomList, AdapterId::CustomWeightedPool]))
            .unwrap();
    assert_eq!(only.adapters.len(), 1);
    assert_eq!(only.adapters[0].adapter_id, AdapterId::RandomList);
}

#[test]
fn a_changed_file_is_refused_instead_of_analysed() {
    let mut file = scanned("common/decisions/a.txt", "c = { one = { ai_will_do = { base = 1 } } }");
    file.sha256 = "f".repeat(64);
    let store = TextStore::new(vec![file]);
    let corpus = Corpus::new(&store);
    let error = discover(&corpus, AdapterId::DecisionAiWillDo, &SourceInput::default(), None, &[]).err().unwrap();
    assert_eq!(error.code, "PROBABILITY_SOURCE_UNREADABLE");
    assert!(error.message.contains("changed since it was scanned"), "{}", error.message);
}

#[test]
fn expands_pool_entries_that_name_an_event_or_a_random_list() {
    let store = TextStore::new(vec![scanned("events/chaos.txt", EVENTS)]);
    let corpus = Corpus::new(&store);
    let surface =
        discover(&corpus, AdapterId::EventOptionAiChance, &SourceInput { identifier: Some("chaos.1".into()), ..path_source("events/chaos.txt") }, None, &[])
            .unwrap();
    let expanded = expand_candidate_pool(&surface.candidates, &pool(&["chaos.1", "chaos.1.a", "unknown"]));
    assert_eq!(expanded, vec!["chaos.1.a".to_string(), "chaos.1.b".to_string(), "chaos.1.option.3".to_string(), "unknown".to_string()]);
    assert!(expand_candidate_pool(&surface.candidates, &[]).is_empty());
}

#[test]
fn collects_the_scenario_inputs_that_unresolved_items_ask_for() {
    let item = |code: &str, path: Option<&str>, scenario_input: Option<&str>| Unresolved {
        code: code.to_string(),
        message: String::new(),
        path: path.map(str::to_string),
        candidate_id: None,
        provenance: None,
        details: scenario_input.map(|input| [("scenarioInput".to_string(), Value::from(input))].into_iter().collect()),
    };
    let unresolved = vec![
        item("VALUE_UNRESOLVED", Some("variable.b"), None),
        item("VALUE_UNRESOLVED", Some("variable.a"), None),
        item("VALUE_UNRESOLVED", Some("variable.a"), None),
        item("VALUE_UNRESOLVED", Some("@macro"), None),
        item("VALUE_UNRESOLVED", Some("constant:x"), None),
        item("VALUE_UNRESOLVED", None, None),
        item("OTHER", Some("variable.ignored"), None),
        item("FOCUS_EXTERNAL_FACTORS_UNDECLARED", Some("focus.external"), None),
        item("TECHNOLOGY_EXTERNAL_FACTORS_UNDECLARED", Some("research.external"), None),
        item("ANY", Some("variable.z"), Some("state.declared")),
    ];
    assert_eq!(
        missing_scenario_inputs(&unresolved),
        vec!["focus.external".to_string(), "research.external".to_string(), "state.declared".to_string(), "variable.a".to_string(), "variable.b".to_string()]
    );
}

#[test]
fn blocking_inspection_unresolved_follows_the_eligibility() {
    let one = |code: &str| vec![Unresolved { code: code.to_string(), message: String::new(), path: None, candidate_id: None, provenance: None, details: None }];
    let codes = |list: Vec<Unresolved>| list.into_iter().map(|item| item.code).collect::<Vec<_>>();
    assert!(blocking_inspection_unresolved(TriState::False, &one("E"), &one("V"), &one("X")).is_empty());
    assert_eq!(codes(blocking_inspection_unresolved(TriState::Unresolved, &one("E"), &one("V"), &one("X"))), vec!["E".to_string(), "X".to_string()]);
    assert_eq!(codes(blocking_inspection_unresolved(TriState::True, &one("E"), &one("V"), &one("X"))), vec!["V".to_string(), "X".to_string()]);
}

#[test]
fn service_errors_serialise_with_their_details() {
    let error = ServiceError::new("CODE", "message", details(vec![("a", json!(1))]));
    assert_eq!(error.to_json(), json!({ "code": "CODE", "message": "message", "details": { "a": 1 } }));
    assert_eq!(ServiceError::new("CODE", "message", None).to_json(), json!({ "code": "CODE", "message": "message" }));
    assert_eq!(error.to_string(), "CODE: message");
}
