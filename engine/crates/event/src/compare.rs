//! The semantic hash of an event graph and the comparison of two graphs.
//!
//! Adapted from `src/hoi4_agent_tools/event/compare.ts` (`eventGraphHash`, `compareEventGraphs`)
//! at the port branch. Source locations are reduced to their file path before hashing, so moving
//! a block inside a file does not change a hash; every other field takes part. The graphs are the
//! compact [`Value`] the build made.
//!
//! One difference from the source, none visible in the output: the TypeScript hashes each distinct
//! condition object once (a `WeakMap` keyed by identity). Conditions are separate values here, so
//! a digest cache keyed by the condition's canonical text does the same job.

use std::collections::{BTreeMap, HashMap, HashSet};

use hoi4_core::canonical::{compare_code_units as cmp, sha256_hex};
use serde::Serialize;

use crate::algorithms::Direction;
use crate::graph_build::{list, text, text_opt};
use crate::queries::{Failed, Query, discover_event_roots};
use crate::val::{Key, Map, Value, canonical_json, hash_canonical, json};

/// `{ path }` of a location, or nothing when there is none.
fn path_only(location: Option<&Value>) -> Option<Value> {
    let location = location.filter(|value| !value.is_null())?;
    let mut map = Map::new();
    if let Some(path) = location.get("path").filter(|value| !value.is_null()) {
        map.insert("path".into(), path.clone());
    }
    Some(Value::Object(map))
}

fn set_or_remove(map: &mut Map, key: &str, value: Option<Value>) {
    match value {
        Some(value) => {
            map.insert(Key::from(key), value);
        }
        None => {
            map.remove(key);
        }
    }
}

fn object_of(value: &Value) -> Map {
    value.as_object().cloned().unwrap_or_default()
}

fn semantic_node(node: &Value) -> Value {
    let mut map = object_of(node);
    map.remove("location");
    Value::Object(map)
}

fn semantic_condition(condition: &Value) -> Value {
    let mut map = object_of(condition);
    let location = path_only(condition.get("location")).unwrap_or_else(|| Value::Object(Map::new()));
    map.insert("location".into(), location);
    Value::Object(map)
}

fn provenance_paths(edge: &Value) -> Value {
    Value::Array(
        list(edge, "provenance")
            .iter()
            .map(|item| {
                let mut map = Map::new();
                if let Some(role) = item.get("role").filter(|value| !value.is_null()) {
                    map.insert("role".into(), role.clone());
                }
                map.insert("location".into(), path_only(item.get("location")).unwrap_or_else(|| Value::Object(Map::new())));
                Value::Object(map)
            })
            .collect(),
    )
}

fn weight_with(edge: &Value, modifiers: impl Fn(&Value) -> Value) -> Option<Value> {
    let weight = edge.get("weight").filter(|value| !value.is_null())?;
    let mut map = object_of(weight);
    map.insert("modifiers".into(), Value::Array(list(weight, "modifiers").iter().map(modifiers).collect()));
    Some(Value::Object(map))
}

fn semantic_edge(edge: &Value) -> Value {
    let mut map = object_of(edge);
    map.insert("location".into(), path_only(edge.get("location")).unwrap_or_else(|| Value::Object(Map::new())));
    map.insert("conditions".into(), Value::Array(list(edge, "conditions").iter().map(semantic_condition).collect()));
    map.insert("provenance".into(), provenance_paths(edge));
    set_or_remove(&mut map, "weight", weight_with(edge, semantic_condition));
    Value::Object(map)
}

fn semantic_state_access(access: &Value) -> Value {
    let mut map = object_of(access);
    map.insert("location".into(), path_only(access.get("location")).unwrap_or_else(|| Value::Object(Map::new())));
    map.insert("conditions".into(), Value::Array(list(access, "conditions").iter().map(semantic_condition).collect()));
    Value::Object(map)
}

fn semantic_with_blockers(value: &Value) -> Map {
    let mut map = object_of(value);
    set_or_remove(&mut map, "location", path_only(value.get("location")));
    let blockers: Vec<Value> = list(value, "blockers")
        .iter()
        .map(|blocker| {
            let mut copy = object_of(blocker);
            set_or_remove(&mut copy, "location", path_only(blocker.get("location")));
            Value::Object(copy)
        })
        .collect();
    map.insert("blockers".into(), Value::Array(blockers));
    map
}

fn semantic_issue(issue: &Value) -> Value {
    let mut map = semantic_with_blockers(issue);
    if let Some(related) = issue.get("related").and_then(Value::as_array) {
        let paths: Vec<Value> = related
            .iter()
            .map(|item| {
                let mut entry = Map::new();
                if let Some(path) = item.get("path").filter(|value| !value.is_null()) {
                    entry.insert("path".into(), path.clone());
                }
                Value::Object(entry)
            })
            .collect();
        map.insert("related".into(), Value::Array(paths));
    }
    Value::Object(map)
}

fn semantic_unresolved(item: &Value) -> Value {
    Value::Object(semantic_with_blockers(item))
}

fn issue_id(issue: &Value) -> String {
    format!("issue:{}:{}", text(issue, "code"), &hash_canonical(&semantic_issue(issue))[..24])
}

/// Hashes each distinct condition once.
#[derive(Default)]
struct Digests {
    cache: HashMap<String, String>,
}

impl Digests {
    fn digest(&mut self, condition: &Value) -> Value {
        let semantic = semantic_condition(condition);
        let key = canonical_json(&semantic);
        let digest = self.cache.entry(key).or_insert_with_key(|key| sha256_hex(key.as_bytes())).clone();
        Value::String(digest)
    }
}

fn edge_hash(edge: &Value, digests: &mut Digests) -> String {
    let mut map = object_of(edge);
    map.insert("location".into(), path_only(edge.get("location")).unwrap_or_else(|| Value::Object(Map::new())));
    map.insert("conditions".into(), Value::Array(list(edge, "conditions").iter().map(|c| digests.digest(c)).collect()));
    map.insert("provenance".into(), provenance_paths(edge));
    let weight = edge.get("weight").filter(|value| !value.is_null()).map(|weight| {
        let mut copy = object_of(weight);
        copy.insert("modifiers".into(), Value::Array(list(weight, "modifiers").iter().map(|c| digests.digest(c)).collect()));
        Value::Object(copy)
    });
    set_or_remove(&mut map, "weight", weight);
    hash_canonical(&Value::Object(map))
}

fn state_access_hash(access: &Value, digests: &mut Digests) -> String {
    let mut map = object_of(access);
    map.insert("location".into(), path_only(access.get("location")).unwrap_or_else(|| Value::Object(Map::new())));
    map.insert("conditions".into(), Value::Array(list(access, "conditions").iter().map(|c| digests.digest(c)).collect()));
    hash_canonical(&Value::Object(map))
}

fn collection_hash(domain: &str, records: Vec<(String, String)>) -> String {
    let mut records = records;
    records.sort_by(|left, right| cmp(&left.0, &right.0).then_with(|| cmp(&left.1, &right.1)));
    let mut bytes: Vec<u8> = Vec::new();
    let mut append = |value: &str| {
        bytes.extend_from_slice(value.len().to_string().as_bytes());
        bytes.push(b':');
        bytes.extend_from_slice(value.as_bytes());
    };
    append(domain);
    for (id, hash) in &records {
        append(id);
        append(hash);
    }
    sha256_hex(&bytes)
}

/// `eventGraphHash`.
pub fn event_graph_hash(graph: &Value) -> String {
    let mut digests = Digests::default();
    let nodes =
        collection_hash("nodes", list(graph, "nodes").iter().map(|node| (text(node, "id").to_string(), hash_canonical(&semantic_node(node)))).collect());
    let edges = collection_hash("edges", list(graph, "edges").iter().map(|edge| (text(edge, "id").to_string(), edge_hash(edge, &mut digests))).collect());
    let accesses = collection_hash(
        "state-accesses",
        list(graph, "stateAccesses").iter().map(|access| (text(access, "id").to_string(), state_access_hash(access, &mut digests))).collect(),
    );
    let links = collection_hash("state-links", list(graph, "stateLinks").iter().map(|link| (text(link, "id").to_string(), hash_canonical(link))).collect());
    let issues = collection_hash("issues", list(graph, "issues").iter().map(|issue| (issue_id(issue), hash_canonical(&semantic_issue(issue)))).collect());
    let unresolved = collection_hash(
        "unresolved",
        list(graph, "unresolved").iter().map(|item| (text(item, "id").to_string(), hash_canonical(&semantic_unresolved(item)))).collect(),
    );
    hash_canonical(&json!({
        "schema": "event-semantic-graph-hash.v3",
        "nodes": nodes,
        "edges": edges,
        "stateAccesses": accesses,
        "stateLinks": links,
        "issues": issues,
        "unresolved": unresolved,
    }))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub id: String,
    pub kind: &'static str,
    pub subject_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_hash: Option<String>,
    pub related_ids: Vec<String>,
}

/// `EventGraphComparison`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    pub schema_version: &'static str,
    pub before_revision: String,
    pub after_revision: String,
    pub before_graph_hash: String,
    pub after_graph_hash: String,
    pub changes: Vec<Change>,
    pub added_node_ids: Vec<String>,
    pub removed_node_ids: Vec<String>,
    pub changed_node_ids: Vec<String>,
    pub added_edge_ids: Vec<String>,
    pub removed_edge_ids: Vec<String>,
    pub changed_edge_ids: Vec<String>,
    pub added_state_access_ids: Vec<String>,
    pub removed_state_access_ids: Vec<String>,
    pub changed_state_access_ids: Vec<String>,
    pub added_state_link_ids: Vec<String>,
    pub removed_state_link_ids: Vec<String>,
    pub changed_state_link_ids: Vec<String>,
    pub added_issue_ids: Vec<String>,
    pub resolved_issue_ids: Vec<String>,
    pub added_unresolved_ids: Vec<String>,
    pub resolved_unresolved_ids: Vec<String>,
    pub newly_disconnected_root_ids: Vec<String>,
    pub newly_disconnected_branch_ids: Vec<String>,
    pub newly_disconnected_terminal_ids: Vec<String>,
}

fn by_id(values: &[Value]) -> BTreeMap<&str, &Value> {
    values.iter().map(|value| (text(value, "id"), value)).collect()
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort_by(|a, b| cmp(a, b));
    ids
}

/// Ids present in `to` and not in `from`.
fn missing_from<'a, T>(to: &BTreeMap<&'a str, T>, from: &BTreeMap<&'a str, T>) -> Vec<String> {
    sorted(to.keys().filter(|id| !from.contains_key(*id)).map(|id| (*id).to_string()).collect())
}

/// Ids present in both whose hashes differ.
fn changed_in<'a, T>(before: &BTreeMap<&'a str, T>, after: &BTreeMap<&'a str, T>, mut differs: impl FnMut(&T, &T) -> bool) -> Vec<String> {
    sorted(before.iter().filter(|(id, value)| after.get(*id).is_some_and(|current| differs(value, current))).map(|(id, _)| (*id).to_string()).collect())
}

fn incoming_callers(graph: &Value) -> BTreeMap<String, Vec<String>> {
    let mut callers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for edge in list(graph, "edges") {
        if edge.get("derived").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        callers.entry(text(edge, "to").to_string()).or_default().push(text(edge, "from").to_string());
    }
    for values in callers.values_mut() {
        values.sort_by(|a, b| cmp(a, b));
    }
    callers
}

fn root_node_ids(query: &Query<'_>) -> Result<Vec<String>, Failed> {
    let roots = discover_event_roots(query, None)?;
    Ok(roots.entry_points.iter().chain(roots.automatic_events.iter()).map(|node| text(node, "id").to_string()).collect())
}

fn disconnected_by_kind(before: &Query<'_>, after: &Query<'_>, kind: &str) -> Result<Vec<String>, Failed> {
    let reach = |query: &Query<'_>| -> Result<HashSet<String>, Failed> {
        let roots = root_node_ids(query)?;
        Ok(crate::algorithms::reachable(&query.typed, &roots, Direction::Downstream, false).into_iter().collect())
    };
    let before_reachable = reach(before)?;
    let after_reachable = reach(after)?;
    let after_ids: HashSet<&str> = after.nodes().iter().map(|node| text(node, "id")).collect();
    Ok(sorted(
        before
            .nodes()
            .iter()
            .filter(|node| text(node, "kind") == kind && after_ids.contains(text(node, "id")))
            .map(|node| text(node, "id").to_string())
            .filter(|id| before_reachable.contains(id) && !after_reachable.contains(id))
            .collect(),
    ))
}

/// `compareEventGraphs`.
pub fn compare_event_graphs(before: &Value, after: &Value) -> Result<Comparison, Failed> {
    let before_query = Query::new(before).map_err(|_| crate::algorithms::WorkBlocked { label: "compare_graph_malformed", spent: 0 })?;
    let after_query = Query::new(after).map_err(|_| crate::algorithms::WorkBlocked { label: "compare_graph_malformed", spent: 0 })?;
    let mut digests = Digests::default();

    let before_nodes = by_id(list(before, "nodes"));
    let after_nodes = by_id(list(after, "nodes"));
    let before_edges = by_id(list(before, "edges"));
    let after_edges = by_id(list(after, "edges"));
    let before_accesses = by_id(list(before, "stateAccesses"));
    let after_accesses = by_id(list(after, "stateAccesses"));
    let before_links = by_id(list(before, "stateLinks"));
    let after_links = by_id(list(after, "stateLinks"));
    let issue_map = |graph: &Value| -> BTreeMap<String, Value> { list(graph, "issues").iter().map(|issue| (issue_id(issue), issue.clone())).collect() };
    let before_issues = issue_map(before);
    let after_issues = issue_map(after);
    let before_unresolved = by_id(list(before, "unresolved"));
    let after_unresolved = by_id(list(after, "unresolved"));

    let added_node_ids = missing_from(&after_nodes, &before_nodes);
    let removed_node_ids = missing_from(&before_nodes, &after_nodes);
    let changed_node_ids = changed_in(&before_nodes, &after_nodes, |a, b| hash_canonical(&semantic_node(a)) != hash_canonical(&semantic_node(b)));
    let added_edge_ids = missing_from(&after_edges, &before_edges);
    let removed_edge_ids = missing_from(&before_edges, &after_edges);
    let changed_edge_ids = changed_in(&before_edges, &after_edges, |a, b| edge_hash(a, &mut digests) != edge_hash(b, &mut digests));
    let added_state_access_ids = missing_from(&after_accesses, &before_accesses);
    let removed_state_access_ids = missing_from(&before_accesses, &after_accesses);
    let changed_state_access_ids = {
        let mut digests = Digests::default();
        changed_in(&before_accesses, &after_accesses, |a, b| state_access_hash(a, &mut digests) != state_access_hash(b, &mut digests))
    };
    let added_state_link_ids = missing_from(&after_links, &before_links);
    let removed_state_link_ids = missing_from(&before_links, &after_links);
    let changed_state_link_ids = changed_in(&before_links, &after_links, |a, b| hash_canonical(a) != hash_canonical(b));
    let added_issue_ids = sorted(after_issues.keys().filter(|id| !before_issues.contains_key(*id)).cloned().collect());
    let resolved_issue_ids = sorted(before_issues.keys().filter(|id| !after_issues.contains_key(*id)).cloned().collect());
    let added_unresolved_ids = missing_from(&after_unresolved, &before_unresolved);
    let resolved_unresolved_ids = missing_from(&before_unresolved, &after_unresolved);

    let before_callers = incoming_callers(before);
    let after_callers = incoming_callers(after);
    let caller_removed = sorted(
        after_nodes
            .keys()
            .filter(|id| before_callers.get(**id).map_or(0, Vec::len) > after_callers.get(**id).map_or(0, Vec::len))
            .map(|id| (*id).to_string())
            .collect(),
    );
    let before_roots: HashSet<String> = discover_event_roots(&before_query, None)?.known_root_event_ids.into_iter().collect();
    let after_roots: HashSet<String> = discover_event_roots(&after_query, None)?.known_root_event_ids.into_iter().collect();
    let newly_disconnected_root_ids = sorted(
        before_query
            .nodes()
            .iter()
            .filter(|node| text(node, "kind") == "event")
            .filter(|node| text_opt(node, "eventId").is_some_and(|event_id| before_roots.contains(event_id) && !after_roots.contains(event_id)))
            .map(|node| text(node, "id").to_string())
            .collect(),
    );
    let newly_disconnected_branch_ids = disconnected_by_kind(&before_query, &after_query, "option")?;
    let newly_disconnected_terminal_ids = disconnected_by_kind(&before_query, &after_query, "terminal")?;

    let mut changes: Vec<Change> = Vec::new();
    let mut add = |kind: &'static str, subject: &str, before_value: Option<Value>, after_value: Option<Value>, related: Vec<String>| {
        changes.push(Change {
            id: format!("{kind}:{subject}"),
            kind,
            subject_id: subject.to_string(),
            before_hash: before_value.map(|value| hash_canonical(&value)),
            after_hash: after_value.map(|value| hash_canonical(&value)),
            related_ids: sorted(related),
        });
    };
    for id in &added_node_ids {
        add("node_added", id, None, Some(semantic_node(after_nodes[id.as_str()])), Vec::new());
    }
    for id in &removed_node_ids {
        add("node_removed", id, Some(semantic_node(before_nodes[id.as_str()])), None, Vec::new());
    }
    for id in &changed_node_ids {
        add("node_changed", id, Some(semantic_node(before_nodes[id.as_str()])), Some(semantic_node(after_nodes[id.as_str()])), Vec::new());
    }
    for id in &added_edge_ids {
        add("edge_added", id, None, Some(semantic_edge(after_edges[id.as_str()])), Vec::new());
    }
    for id in &removed_edge_ids {
        add("edge_removed", id, Some(semantic_edge(before_edges[id.as_str()])), None, Vec::new());
    }
    for id in &changed_edge_ids {
        add("edge_changed", id, Some(semantic_edge(before_edges[id.as_str()])), Some(semantic_edge(after_edges[id.as_str()])), Vec::new());
    }
    for id in &added_state_access_ids {
        add("state_access_added", id, None, Some(semantic_state_access(after_accesses[id.as_str()])), Vec::new());
    }
    for id in &removed_state_access_ids {
        add("state_access_removed", id, Some(semantic_state_access(before_accesses[id.as_str()])), None, Vec::new());
    }
    for id in &changed_state_access_ids {
        add(
            "state_access_changed",
            id,
            Some(semantic_state_access(before_accesses[id.as_str()])),
            Some(semantic_state_access(after_accesses[id.as_str()])),
            Vec::new(),
        );
    }
    for id in &added_state_link_ids {
        add("state_link_added", id, None, Some(after_links[id.as_str()].clone()), Vec::new());
    }
    for id in &removed_state_link_ids {
        add("state_link_removed", id, Some(before_links[id.as_str()].clone()), None, Vec::new());
    }
    for id in &changed_state_link_ids {
        add("state_link_changed", id, Some(before_links[id.as_str()].clone()), Some(after_links[id.as_str()].clone()), Vec::new());
    }
    for id in &added_issue_ids {
        add("diagnostic_added", id, None, Some(semantic_issue(&after_issues[id])), Vec::new());
    }
    for id in &resolved_issue_ids {
        add("diagnostic_resolved", id, Some(semantic_issue(&before_issues[id])), None, Vec::new());
    }
    for id in &added_unresolved_ids {
        add("unresolved_added", id, None, Some(semantic_unresolved(after_unresolved[id.as_str()])), Vec::new());
    }
    for id in &resolved_unresolved_ids {
        add("unresolved_resolved", id, Some(semantic_unresolved(before_unresolved[id.as_str()])), None, Vec::new());
    }
    for id in &caller_removed {
        let before_list = before_callers.get(id);
        let after_list = after_callers.get(id);
        let related: Vec<String> = before_list.into_iter().chain(after_list).flatten().cloned().collect();
        add("caller_removed", id, before_list.map(crate::val::to_value), after_list.map(crate::val::to_value), related);
    }
    for id in &newly_disconnected_root_ids {
        add("root_disconnected", id, None, None, Vec::new());
    }
    for id in &newly_disconnected_branch_ids {
        add("branch_disconnected", id, None, None, Vec::new());
    }
    for id in &newly_disconnected_terminal_ids {
        add("terminal_disconnected", id, None, None, Vec::new());
    }
    changes.sort_by(|left, right| cmp(left.kind, right.kind).then_with(|| cmp(&left.subject_id, &right.subject_id)));

    Ok(Comparison {
        schema_version: "event-comparison.v1",
        before_revision: text(before, "revision").to_string(),
        after_revision: text(after, "revision").to_string(),
        before_graph_hash: event_graph_hash(before),
        after_graph_hash: event_graph_hash(after),
        changes,
        added_node_ids,
        removed_node_ids,
        changed_node_ids,
        added_edge_ids,
        removed_edge_ids,
        changed_edge_ids,
        added_state_access_ids,
        removed_state_access_ids,
        changed_state_access_ids,
        added_state_link_ids,
        removed_state_link_ids,
        changed_state_link_ids,
        added_issue_ids,
        resolved_issue_ids,
        added_unresolved_ids,
        resolved_unresolved_ids,
        newly_disconnected_root_ids,
        newly_disconnected_branch_ids,
        newly_disconnected_terminal_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location(path: &str, offset: u64) -> Value {
        json!({ "path": path, "start": { "offset": offset, "line": 1, "column": 1 }, "end": { "offset": offset + 5, "line": 1, "column": 6 } })
    }

    fn graph(extra_edge: bool, shift: u64) -> Value {
        let mut edges = vec![json!({
            "id": "edge:a-b", "from": "event:a", "to": "event:b", "reason": "immediate", "confidence": "high", "derived": false,
            "location": location("mod:events/a.txt", 10 + shift), "conditions": [], "provenance": [{ "role": "call", "location": location("mod:events/a.txt", 10 + shift) }],
        })];
        if extra_edge {
            edges.push(json!({
                "id": "edge:b-c", "from": "event:b", "to": "event:c", "reason": "immediate", "confidence": "high", "derived": false,
                "location": location("mod:events/a.txt", 40), "conditions": [], "provenance": [],
            }));
        }
        let nodes: Vec<Value> = ["a", "b", "c"]
            .iter()
            .map(|name| json!({ "id": format!("event:{name}"), "kind": "event", "eventId": format!("t.{name}"), "sourcePath": "mod:events/a.txt", "location": location("mod:events/a.txt", 1), "metadata": { "isTriggeredOnly": true } }))
            .collect();
        json!({ "revision": "r", "nodes": nodes, "edges": edges, "stateAccesses": [], "stateLinks": [], "issues": [], "unresolved": [] })
    }

    #[test]
    fn moving_a_block_inside_a_file_does_not_change_the_hash() {
        assert_eq!(event_graph_hash(&graph(false, 0)), event_graph_hash(&graph(false, 100)));
        assert_ne!(event_graph_hash(&graph(false, 0)), event_graph_hash(&graph(true, 0)));
    }

    #[test]
    fn a_hash_is_a_sha256() {
        let hash = event_graph_hash(&graph(true, 0));
        assert_eq!(hash.len(), 64);
        assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn compares_an_added_edge_and_no_other_change() {
        let comparison = compare_event_graphs(&graph(false, 0), &graph(true, 0)).unwrap();
        assert_eq!(comparison.added_edge_ids, vec!["edge:b-c".to_string()]);
        assert!(comparison.removed_edge_ids.is_empty());
        assert!(comparison.changed_edge_ids.is_empty());
        assert!(comparison.added_node_ids.is_empty());
        assert_eq!(comparison.changes.len(), 1);
        assert_eq!(comparison.changes[0].id, "edge_added:edge:b-c");
        assert!(comparison.changes[0].before_hash.is_none());
        assert!(comparison.changes[0].after_hash.is_some());
        assert_ne!(comparison.before_graph_hash, comparison.after_graph_hash);
    }

    #[test]
    fn comparing_a_graph_with_itself_changes_nothing() {
        let comparison = compare_event_graphs(&graph(true, 0), &graph(true, 0)).unwrap();
        assert!(comparison.changes.is_empty());
        assert_eq!(comparison.before_graph_hash, comparison.after_graph_hash);
    }

    #[test]
    fn a_removed_caller_is_reported_with_its_callers() {
        let comparison = compare_event_graphs(&graph(true, 0), &graph(false, 0)).unwrap();
        assert_eq!(comparison.removed_edge_ids, vec!["edge:b-c".to_string()]);
        let removed: Vec<&Change> = comparison.changes.iter().filter(|change| change.kind == "caller_removed").collect();
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].subject_id, "event:c");
        assert_eq!(removed[0].related_ids, vec!["event:b".to_string()]);
    }
}
