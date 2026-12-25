//! The revision-pinned reverse consumer walk over the shared typed symbol index, and the
//! comparison of two such walks.
//!
//! Ported from `src/hoi4_agent_tools/core/impact-graph.ts` (`inspectImpactGraph`,
//! `reachedCycleEdges`) and `core/impact-comparison.ts` (`compareImpactGraphs`), commit
//! `ef3d2215`. The report values are built as JSON with the TypeScript field names, because the
//! linked report is hashed from their canonical form.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use hoi4_core::canonical::{compare_code_units, hash_canonical};
use hoi4_core::files::RootKind;
use hoi4_engine::symbol_index::SymbolKind as K;
use serde_json::{Map, Value, json};

use crate::semantic::{DynamicReference, Semantic, scan_semantic_references};
use crate::snapshot::{Loc, Ref, Snapshot};
use crate::wire::{Outcome, internal_error};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    pub kind: K,
    pub id: String,
}

#[derive(Clone, Debug, Default)]
pub struct Query {
    pub symbols: Vec<Selector>,
    pub changed_files: Vec<String>,
    pub max_nodes: Option<usize>,
    pub max_edges: Option<usize>,
    pub max_depth: Option<usize>,
}

fn root_kind_name(kind: RootKind) -> &'static str {
    match kind {
        RootKind::Mod => "mod",
        RootKind::Game => "game",
        RootKind::Dlc => "dlc",
        RootKind::Dependency => "dependency",
        RootKind::Artifact => "artifact",
        RootKind::Cache => "cache",
        RootKind::Fixture => "fixture",
    }
}

fn position(point: &[u32]) -> Value {
    json!({ "line": point[0], "column": point[1], "offset": point[2] })
}

/// A TypeScript `SourceLocation`.
pub fn location_value(path: &str, loc: &Loc, symbol: Option<&str>) -> Value {
    let mut location = Map::new();
    location.insert("path".into(), json!(path));
    location.insert("start".into(), position(&loc[0..3]));
    location.insert("end".into(), position(&loc[3..6]));
    if let Some(symbol) = symbol {
        location.insert("symbol".into(), json!(symbol));
    }
    Value::Object(location)
}

/// One reached edge (`ImpactEdge`).
#[derive(Clone, Debug)]
pub struct Edge {
    /// The enclosing symbol, an index into the index's symbols.
    pub source: usize,
    pub target_kind: K,
    pub target_id: String,
    /// The active definition of the target, an index into the index's symbols.
    pub target_definition: Option<usize>,
    pub reference_kind: String,
    pub access_role: &'static str,
    pub file: u32,
    pub from: String,
    pub loc: Option<Loc>,
    pub target_status: &'static str,
}

#[derive(Clone, Debug)]
pub struct Cycle {
    pub from: (K, String),
    pub to: (K, String),
    pub path: u32,
}

#[derive(Clone, Debug)]
pub struct Unresolved {
    pub reference: Ref,
    pub reason: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct Coverage {
    pub scanned_symbols: usize,
    pub scanned_references: usize,
    pub reached_nodes: usize,
    pub reached_edges: usize,
    pub omitted_nodes: usize,
    pub omitted_edges: usize,
    pub omitted_cycles: usize,
    pub stopped_at_depth: bool,
    pub source_complete: bool,
    pub skipped_source_count: usize,
}

/// `ImpactGraphResult`.
pub struct Graph {
    pub source_revision: String,
    pub complete: bool,
    /// Indexes into the index's symbols.
    pub definitions: Vec<usize>,
    pub missing_symbols: Vec<Selector>,
    pub direct_consumers: Vec<Edge>,
    pub transitive_consumers: Vec<Edge>,
    pub affected_files: Vec<String>,
    pub unresolved: Vec<Unresolved>,
    pub dynamic_references: Vec<DynamicReference>,
    pub cycles: Vec<Cycle>,
    pub coverage: Coverage,
}

type Key<'a> = (K, &'a str);

fn compare_keys(left: &Key<'_>, right: &Key<'_>) -> Ordering {
    compare_code_units(left.0.as_str(), right.0.as_str()).then_with(|| compare_code_units(left.1, right.1))
}

fn edge_order(snapshot: &Snapshot, left: &Edge, right: &Edge) -> Ordering {
    let (left_source, right_source) = (&snapshot.index.symbols[left.source], &snapshot.index.symbols[right.source]);
    compare_code_units(left.target_kind.as_str(), right.target_kind.as_str())
        .then_with(|| compare_code_units(&left.target_id, &right.target_id))
        .then_with(|| compare_code_units(left_source.kind.as_str(), right_source.kind.as_str()))
        .then_with(|| compare_code_units(&left_source.id, &right_source.id))
        .then_with(|| compare_code_units(snapshot.path(left.file), snapshot.path(right.file)))
        .then_with(|| compare_code_units(&left.reference_kind, &right.reference_kind))
}

fn bounded(value: Option<usize>, fallback: usize, maximum: usize) -> Outcome<usize> {
    match value {
        None => Ok(fallback),
        Some(value) if (1..=maximum).contains(&value) => Ok(value),
        Some(_) => Err(internal_error("RangeError", &format!("Impact limit must be an integer between 1 and {maximum}"))),
    }
}

fn is_state_key(kind: K) -> bool {
    matches!(kind, K::Variable | K::Flag | K::EventTarget)
}

/// `reachedCycleEdges`: every reached edge inside a strongly connected component.
fn reached_cycle_edges(snapshot: &Snapshot, reached: &[Key<'_>], edges: &[&Edge]) -> (Vec<Cycle>, usize) {
    let mut order_index: HashMap<Key<'_>, usize> = HashMap::new();
    let mut sorted: Vec<Key<'_>> = reached.to_vec();
    sorted.sort_by(compare_keys);
    for (position, key) in sorted.iter().enumerate() {
        order_index.insert(*key, position);
    }
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); sorted.len()];
    let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); sorted.len()];
    for edge in edges {
        let source = &snapshot.index.symbols[edge.source];
        let (Some(&from), Some(&to)) = (order_index.get(&(edge.target_kind, edge.target_id.as_str())), order_index.get(&(source.kind, source.id.as_str())))
        else {
            continue;
        };
        outgoing[from].push(to);
        incoming[to].push(from);
    }
    let mut visited = vec![false; sorted.len()];
    let mut order: Vec<usize> = Vec::new();
    for root in 0..sorted.len() {
        if visited[root] {
            continue;
        }
        visited[root] = true;
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        while let Some(frame) = stack.last_mut() {
            match outgoing[frame.0].get(frame.1).copied() {
                None => {
                    order.push(frame.0);
                    stack.pop();
                }
                Some(next) => {
                    frame.1 += 1;
                    if !visited[next] {
                        visited[next] = true;
                        stack.push((next, 0));
                    }
                }
            }
        }
    }
    let mut component: Vec<Option<usize>> = vec![None; sorted.len()];
    let mut sizes: Vec<usize> = Vec::new();
    for &root in order.iter().rev() {
        if component[root].is_some() {
            continue;
        }
        let id = sizes.len();
        let mut size = 0usize;
        let mut stack = vec![root];
        component[root] = Some(id);
        while let Some(key) = stack.pop() {
            size += 1;
            for &previous in &incoming[key] {
                if component[previous].is_some() {
                    continue;
                }
                component[previous] = Some(id);
                stack.push(previous);
            }
        }
        sizes.push(size);
    }
    let mut cycles = Vec::new();
    let mut recorded: HashSet<(usize, usize, u32)> = HashSet::new();
    let mut omitted = 0usize;
    let mut sorted_edges: Vec<&Edge> = edges.to_vec();
    sorted_edges.sort_by(|left, right| edge_order(snapshot, left, right));
    for edge in sorted_edges {
        let source = &snapshot.index.symbols[edge.source];
        let (Some(&from), Some(&to)) = (order_index.get(&(edge.target_kind, edge.target_id.as_str())), order_index.get(&(source.kind, source.id.as_str())))
        else {
            continue;
        };
        let (Some(left), Some(right)) = (component[from], component[to]) else { continue };
        if left != right || (sizes[left] == 1 && from != to) {
            continue;
        }
        if !recorded.insert((from, to, source.file)) {
            continue;
        }
        if cycles.len() < 1_000 {
            cycles.push(Cycle { from: (edge.target_kind, edge.target_id.clone()), to: (source.kind, source.id.clone()), path: source.file });
        } else {
            omitted += 1;
        }
    }
    (cycles, omitted)
}

/// `inspectImpactGraph`.
pub fn inspect_impact_graph(snapshot: &Snapshot, query: &Query) -> Outcome<Graph> {
    let max_nodes = bounded(query.max_nodes, 5_000, 50_000)?;
    let max_edges = bounded(query.max_edges, 10_000, 100_000)?;
    let max_depth = bounded(query.max_depth, 12, 64)?;
    let semantic: Semantic = scan_semantic_references(snapshot, crate::semantic::IMPACT_SEMANTIC_MAX_REFERENCES, false);
    let index = &snapshot.index;
    let mut active_by_source: HashMap<(u32, &str), Vec<usize>> = HashMap::new();
    let mut active_by_key: HashMap<Key<'_>, usize> = HashMap::new();
    let mut active_by_path: HashMap<u32, Vec<usize>> = HashMap::new();
    for (position, symbol) in index.symbols.iter().enumerate() {
        if symbol.overridden {
            continue;
        }
        active_by_source.entry((symbol.file, symbol.id.as_str())).or_default().push(position);
        active_by_key.insert((symbol.kind, symbol.id.as_str()), position);
        active_by_path.entry(symbol.file).or_default().push(position);
    }
    let asset_references: Vec<Ref> = index
        .symbols
        .iter()
        .filter(|symbol| symbol.kind == K::Sprite && !symbol.overridden)
        .filter_map(|symbol| {
            let texture = symbol.metadata.get("texture")?.as_str()?;
            Some(Ref {
                kind: "sprite_texture".into(),
                from: symbol.id.clone(),
                to_kind: K::Texture,
                to: texture.to_string(),
                file: symbol.file,
                loc: symbol.loc,
            })
        })
        .collect();
    let mut reverse: HashMap<Key<'_>, Vec<Edge>> = HashMap::new();
    let mut unresolved_by_target: HashMap<Key<'_>, Vec<Unresolved>> = HashMap::new();
    for reference in index.references.iter().chain(semantic.references.iter()).chain(asset_references.iter()) {
        let sources = active_by_source.get(&(reference.file, reference.from.as_str()));
        let target_key = (reference.to_kind, reference.to.as_str());
        let source = match sources {
            Some(list) if list.len() == 1 => list[0],
            other => {
                unresolved_by_target.entry(target_key).or_default().push(Unresolved {
                    reference: reference.clone(),
                    reason: if other.is_none() {
                        "Reference has no active enclosing symbol in the shared index"
                    } else {
                        "Reference has more than one active enclosing symbol kind"
                    },
                });
                continue;
            }
        };
        let target = active_by_key.get(&target_key).copied();
        let access_role = if reference.kind.ends_with("_read") {
            "read"
        } else if reference.kind.ends_with("_write") {
            "write"
        } else {
            "reference"
        };
        let target_status = if is_state_key(reference.to_kind) {
            "state_key"
        } else if target.is_none() {
            if index.has_skipped_source_for_kind(reference.to_kind) { "partial" } else { "missing" }
        } else {
            "active"
        };
        reverse.entry(target_key).or_default().push(Edge {
            source,
            target_kind: reference.to_kind,
            target_id: reference.to.clone(),
            target_definition: target,
            reference_kind: reference.kind.clone(),
            access_role,
            file: reference.file,
            from: reference.from.clone(),
            loc: reference.loc,
            target_status,
        });
    }
    for edges in reverse.values_mut() {
        edges.sort_by(|left, right| edge_order(snapshot, left, right));
    }
    let selector_keys: HashSet<Key<'_>> = query.symbols.iter().map(|selector| (selector.kind, selector.id.as_str())).collect();
    let mut changed_files: Vec<&String> = query.changed_files.iter().collect::<BTreeSet<_>>().into_iter().collect();
    changed_files.sort_by(|left, right| compare_code_units(left, right));
    let mut seeds: Vec<Key<'_>> = Vec::new();
    let mut seed_set: HashSet<Key<'_>> = HashSet::new();
    fn add_seed<'k>(key: Key<'k>, seeds: &mut Vec<Key<'k>>, seed_set: &mut HashSet<Key<'k>>) {
        if seed_set.insert(key) {
            seeds.push(key);
        }
    }
    for selector in &query.symbols {
        add_seed((selector.kind, selector.id.as_str()), &mut seeds, &mut seed_set);
    }
    let file_by_display: HashMap<&str, u32> = snapshot.files.iter().enumerate().map(|(position, file)| (file.display_path.as_str(), position as u32)).collect();
    for changed in &changed_files {
        if let Some(file) = file_by_display.get(changed.as_str()) {
            for &position in active_by_path.get(file).map(Vec::as_slice).unwrap_or(&[]) {
                let symbol = &index.symbols[position];
                add_seed((symbol.kind, symbol.id.as_str()), &mut seeds, &mut seed_set);
            }
        }
    }
    let mut definitions: Vec<usize> =
        (0..index.symbols.len()).filter(|&position| selector_keys.contains(&(index.symbols[position].kind, index.symbols[position].id.as_str()))).collect();
    definitions.sort_by(|&a, &b| {
        let (left, right) = (&index.symbols[a], &index.symbols[b]);
        let (left_file, right_file) = (&snapshot.files[left.file as usize], &snapshot.files[right.file as usize]);
        compare_code_units(left.kind.as_str(), right.kind.as_str())
            .then_with(|| compare_code_units(&left.id, &right.id))
            .then_with(|| right_file.load_order.cmp(&left_file.load_order))
            .then_with(|| compare_code_units(&left_file.display_path, &right_file.display_path))
    });
    let missing_symbols: Vec<Selector> = query
        .symbols
        .iter()
        .filter(|selector| {
            let key = (selector.kind, selector.id.as_str());
            !active_by_key.contains_key(&key) && !(is_state_key(selector.kind) && reverse.contains_key(&key))
        })
        .cloned()
        .collect();
    let mut seed_keys = seeds.clone();
    seed_keys.sort_by(compare_keys);
    let mut visited: Vec<Key<'_>> = Vec::new();
    let mut visited_set: HashSet<Key<'_>> = HashSet::new();
    for key in seed_keys.iter().take(max_nodes) {
        if visited_set.insert(*key) {
            visited.push(*key);
        }
    }
    let mut queue: Vec<(Key<'_>, usize)> = visited.iter().map(|key| (*key, 0)).collect();
    let mut direct: Vec<Edge> = Vec::new();
    let mut transitive: Vec<Edge> = Vec::new();
    let mut affected: BTreeSet<String> = changed_files.iter().map(|file| (*file).clone()).collect();
    for key in &seeds {
        if let Some(&position) = active_by_key.get(key) {
            affected.insert(snapshot.path(index.symbols[position].file).to_string());
        }
    }
    let mut unresolved: Vec<Unresolved> = Vec::new();
    let mut reached_edges = 0usize;
    let mut omitted_edges = 0usize;
    let mut omitted_nodes = seed_keys.len().saturating_sub(visited.len());
    let mut stopped_at_depth = false;
    let mut cursor = 0usize;
    while cursor < queue.len() {
        let (key, depth) = queue[cursor];
        cursor += 1;
        if let Some(list) = unresolved_by_target.get(&key) {
            unresolved.extend(list.iter().cloned());
        }
        let consumers: &[Edge] = reverse.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        if depth >= max_depth {
            if !consumers.is_empty() {
                stopped_at_depth = true;
            }
            omitted_edges += consumers.len();
            continue;
        }
        for edge in consumers {
            if reached_edges >= max_edges {
                omitted_edges += 1;
                continue;
            }
            reached_edges += 1;
            affected.insert(snapshot.path(index.symbols[edge.source].file).to_string());
            if depth == 0 {
                direct.push(edge.clone());
            } else {
                transitive.push(edge.clone());
            }
            let source = &index.symbols[edge.source];
            let consumer_key = (source.kind, source.id.as_str());
            if visited_set.contains(&consumer_key) {
                continue;
            }
            if visited_set.len() >= max_nodes {
                omitted_nodes += 1;
                continue;
            }
            visited_set.insert(consumer_key);
            visited.push(consumer_key);
            queue.push((consumer_key, depth + 1));
        }
    }
    let traversed_kinds: HashSet<K> = visited.iter().map(|key| key.0).collect();
    let dynamic_references: Vec<DynamicReference> = semantic.unresolved.iter().filter(|entry| traversed_kinds.contains(&entry.to_kind)).cloned().collect();
    let all_edges: Vec<&Edge> = direct.iter().chain(transitive.iter()).collect();
    let (cycles, omitted_cycles) = reached_cycle_edges(snapshot, &visited, &all_edges);
    direct.sort_by(|left, right| edge_order(snapshot, left, right));
    transitive.sort_by(|left, right| edge_order(snapshot, left, right));
    let mut affected_files: Vec<String> = affected.into_iter().collect();
    affected_files.sort_by(|left, right| compare_code_units(left, right));
    let complete = snapshot.complete
        && semantic.complete
        && omitted_nodes == 0
        && omitted_edges == 0
        && omitted_cycles == 0
        && !stopped_at_depth
        && unresolved.is_empty()
        && dynamic_references.is_empty();
    Ok(Graph {
        source_revision: snapshot.revision.clone(),
        complete,
        definitions,
        missing_symbols,
        direct_consumers: direct,
        transitive_consumers: transitive,
        affected_files,
        unresolved,
        dynamic_references,
        cycles,
        coverage: Coverage {
            scanned_symbols: index.symbols.len(),
            scanned_references: index.references.len() + semantic.references.len() + asset_references.len(),
            reached_nodes: visited.len(),
            reached_edges,
            omitted_nodes,
            omitted_edges,
            omitted_cycles,
            stopped_at_depth,
            source_complete: snapshot.complete,
            skipped_source_count: snapshot.skipped_source_count,
        },
    })
}

/// A symbol as `SymbolRecord` serialises (`overridden` and `sourceShadowed` included).
pub fn symbol_value(snapshot: &Snapshot, position: usize) -> Value {
    let symbol = &snapshot.index.symbols[position];
    let file = &snapshot.files[symbol.file as usize];
    let mut record = Map::new();
    record.insert("kind".into(), json!(symbol.kind.as_str()));
    record.insert("id".into(), json!(symbol.id));
    record.insert("path".into(), json!(file.display_path));
    record.insert("rootKind".into(), json!(root_kind_name(file.root_kind)));
    record.insert("loadOrder".into(), json!(file.load_order));
    if let Some(loc) = &symbol.loc {
        let named = if symbol.kind == K::Localisation { None } else { Some(symbol.id.as_str()) };
        record.insert("location".into(), location_value(&file.display_path, loc, named));
    }
    record.insert("metadata".into(), if symbol.metadata.is_object() { symbol.metadata.clone() } else { json!({}) });
    record.insert("overridden".into(), json!(symbol.overridden));
    record.insert("sourceShadowed".into(), json!(symbol.source_shadowed));
    Value::Object(record)
}

impl Edge {
    pub fn source_selector(&self, snapshot: &Snapshot) -> Selector {
        let symbol = &snapshot.index.symbols[self.source];
        Selector { kind: symbol.kind, id: symbol.id.clone() }
    }

    pub fn to_value(&self, snapshot: &Snapshot) -> Value {
        let source = &snapshot.index.symbols[self.source];
        let source_file = &snapshot.files[source.file as usize];
        let mut edge = Map::new();
        edge.insert(
            "source".into(),
            json!({
                "kind": source.kind.as_str(),
                "id": source.id,
                "path": source_file.display_path,
                "rootKind": root_kind_name(source_file.root_kind),
                "loadOrder": source_file.load_order,
            }),
        );
        edge.insert("target".into(), json!({ "kind": self.target_kind.as_str(), "id": self.target_id }));
        if let Some(position) = self.target_definition {
            let target = &snapshot.index.symbols[position];
            let file = &snapshot.files[target.file as usize];
            let mut definition = Map::new();
            definition.insert("path".into(), json!(file.display_path));
            definition.insert("rootKind".into(), json!(root_kind_name(file.root_kind)));
            definition.insert("loadOrder".into(), json!(file.load_order));
            if let Some(loc) = &target.loc {
                let named = if target.kind == K::Localisation { None } else { Some(target.id.as_str()) };
                definition.insert("location".into(), location_value(&file.display_path, loc, named));
            }
            edge.insert("targetDefinition".into(), Value::Object(definition));
        }
        edge.insert("referenceKind".into(), json!(self.reference_kind));
        edge.insert("accessRole".into(), json!(self.access_role));
        edge.insert("path".into(), json!(snapshot.path(self.file)));
        if let Some(loc) = &self.loc {
            edge.insert("location".into(), location_value(snapshot.path(self.file), loc, Some(&self.from)));
        }
        edge.insert("targetStatus".into(), json!(self.target_status));
        Value::Object(edge)
    }
}

impl Unresolved {
    pub fn to_value(&self, snapshot: &Snapshot) -> Value {
        let mut reference = Map::new();
        reference.insert("kind".into(), json!(self.reference.kind));
        reference.insert("from".into(), json!(self.reference.from));
        reference.insert("toKind".into(), json!(self.reference.to_kind.as_str()));
        reference.insert("to".into(), json!(self.reference.to));
        reference.insert("path".into(), json!(snapshot.path(self.reference.file)));
        if let Some(loc) = &self.reference.loc {
            reference.insert("location".into(), location_value(snapshot.path(self.reference.file), loc, Some(&self.reference.from)));
        }
        json!({ "reference": Value::Object(reference), "reason": self.reason })
    }
}

pub fn dynamic_value(snapshot: &Snapshot, entry: &DynamicReference) -> Value {
    json!({
        "path": snapshot.path(entry.file),
        "location": location_value(snapshot.path(entry.file), &entry.loc, Some(&entry.symbol)),
        "reason": entry.reason,
        "toKind": entry.to_kind.as_str(),
    })
}

impl Graph {
    /// The `ImpactGraphResult` object of the report.
    pub fn to_value(&self, snapshot: &Snapshot) -> Value {
        let edges = |list: &[Edge]| Value::Array(list.iter().map(|edge| edge.to_value(snapshot)).collect());
        json!({
            "sourceRevision": self.source_revision,
            "complete": self.complete,
            "definitions": self.definitions.iter().map(|&position| symbol_value(snapshot, position)).collect::<Vec<_>>(),
            "missingSymbols": self.missing_symbols.iter().map(|selector| json!({ "kind": selector.kind.as_str(), "id": selector.id })).collect::<Vec<_>>(),
            "directConsumers": edges(&self.direct_consumers),
            "transitiveConsumers": edges(&self.transitive_consumers),
            "affectedFiles": self.affected_files,
            "unresolved": self.unresolved.iter().map(|entry| entry.to_value(snapshot)).collect::<Vec<_>>(),
            "dynamicReferences": self.dynamic_references.iter().map(|entry| dynamic_value(snapshot, entry)).collect::<Vec<_>>(),
            "cycles": self.cycles.iter().map(|cycle| json!({
                "from": { "kind": cycle.from.0.as_str(), "id": cycle.from.1 },
                "to": { "kind": cycle.to.0.as_str(), "id": cycle.to.1 },
                "path": snapshot.path(cycle.path),
            })).collect::<Vec<_>>(),
            "coverage": {
                "scannedSymbols": self.coverage.scanned_symbols,
                "scannedReferences": self.coverage.scanned_references,
                "reachedNodes": self.coverage.reached_nodes,
                "reachedEdges": self.coverage.reached_edges,
                "omittedNodes": self.coverage.omitted_nodes,
                "omittedEdges": self.coverage.omitted_edges,
                "omittedCycles": self.coverage.omitted_cycles,
                "stoppedAtDepth": self.coverage.stopped_at_depth,
                "sourceComplete": self.coverage.source_complete,
                "skippedSourceCount": self.coverage.skipped_source_count,
            },
        })
    }
}

/// `ImpactGraphComparison`.
pub struct Comparison {
    pub before_revision: String,
    pub after_revision: String,
    pub complete: bool,
    pub before: Graph,
    pub after: Graph,
    pub added_consumers: Vec<Value>,
    pub removed_consumers: Vec<Value>,
    pub newly_affected_files: Vec<String>,
    pub no_longer_affected_files: Vec<String>,
}

/// `edgeIdentity`: the hash of the parts of an edge that make it the same consumer.
fn edge_identity(snapshot: &Snapshot, edge: &Edge) -> String {
    let source = &snapshot.index.symbols[edge.source];
    let source_file = &snapshot.files[source.file as usize];
    let target_definition = edge.target_definition.map(|position| {
        let target = &snapshot.index.symbols[position];
        let file = &snapshot.files[target.file as usize];
        json!({ "path": file.display_path, "rootKind": root_kind_name(file.root_kind), "loadOrder": file.load_order })
    });
    hash_canonical(&json!({
        "source": {
            "kind": source.kind.as_str(),
            "id": source.id,
            "path": source_file.display_path,
            "rootKind": root_kind_name(source_file.root_kind),
            "loadOrder": source_file.load_order,
        },
        "target": { "kind": edge.target_kind.as_str(), "id": edge.target_id },
        "targetDefinition": target_definition.unwrap_or(Value::Null),
        "referenceKind": edge.reference_kind,
        "accessRole": edge.access_role,
    }))
}

/// `compareImpactGraphs`.
pub fn compare_impact_graphs(before_snapshot: &Snapshot, after_snapshot: &Snapshot, query: &Query) -> Outcome<Comparison> {
    if before_snapshot.workspace_id != after_snapshot.workspace_id {
        return Err(internal_error("Error", "Impact comparison crosses workspace boundaries"));
    }
    let before = inspect_impact_graph(before_snapshot, query)?;
    let after = inspect_impact_graph(after_snapshot, query)?;
    let before_edges: Vec<&Edge> = before.direct_consumers.iter().chain(before.transitive_consumers.iter()).collect();
    let after_edges: Vec<&Edge> = after.direct_consumers.iter().chain(after.transitive_consumers.iter()).collect();
    let before_keys: HashSet<String> = before_edges.iter().map(|edge| edge_identity(before_snapshot, edge)).collect();
    let after_keys: HashSet<String> = after_edges.iter().map(|edge| edge_identity(after_snapshot, edge)).collect();
    let before_files: HashSet<&String> = before.affected_files.iter().collect();
    let after_files: HashSet<&String> = after.affected_files.iter().collect();
    let added: Vec<Value> =
        after_edges.iter().filter(|edge| !before_keys.contains(&edge_identity(after_snapshot, edge))).map(|edge| edge.to_value(after_snapshot)).collect();
    let removed: Vec<Value> =
        before_edges.iter().filter(|edge| !after_keys.contains(&edge_identity(before_snapshot, edge))).map(|edge| edge.to_value(before_snapshot)).collect();
    let mut newly: Vec<String> = after.affected_files.iter().filter(|file| !before_files.contains(file)).cloned().collect();
    newly.sort_by(|left, right| compare_code_units(left, right));
    let mut gone: Vec<String> = before.affected_files.iter().filter(|file| !after_files.contains(file)).cloned().collect();
    gone.sort_by(|left, right| compare_code_units(left, right));
    Ok(Comparison {
        before_revision: before.source_revision.clone(),
        after_revision: after.source_revision.clone(),
        complete: before.complete && after.complete,
        before,
        after,
        added_consumers: added,
        removed_consumers: removed,
        newly_affected_files: newly,
        no_longer_affected_files: gone,
    })
}

impl Comparison {
    /// The `ImpactGraphComparison` object of the report; `before` and `after` are graphs of the
    /// two snapshots.
    pub fn to_value(&self, before_snapshot: &Snapshot, after_snapshot: &Snapshot) -> Value {
        json!({
            "beforeRevision": self.before_revision,
            "afterRevision": self.after_revision,
            "complete": self.complete,
            "before": self.before.to_value(before_snapshot),
            "after": self.after.to_value(after_snapshot),
            "addedConsumers": self.added_consumers,
            "removedConsumers": self.removed_consumers,
            "newlyAffectedFiles": self.newly_affected_files,
            "noLongerAffectedFiles": self.no_longer_affected_files,
        })
    }
}
