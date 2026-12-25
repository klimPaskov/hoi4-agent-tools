//! A bounded, resumable depth-first walk over dependency edges, for the analyzers that follow
//! helper and event chains.
//!
//! Ported from this repository's `src/hoi4_agent_tools/core/dependency-walk.ts` (`DependencyWalk`,
//! `walkDependencies`) at commit `b55a8aad`. The state has the TypeScript wire shape, so a
//! checkpoint written by one side reads on the other, and its key is the same canonical hash of
//! the input. Not carried over: `walkDependenciesAsync`, which saves checkpoints through the
//! server's analysis-checkpoint store; a caller with a store saves [`DependencyWalk::checkpoint`]
//! itself.

use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::hash_canonical;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A refused walk, with the TypeScript `ServiceError` code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalkError {
    pub code: String,
    pub message: String,
}

fn fail<T>(code: &str, message: &str) -> Result<T, WalkError> {
    Err(WalkError { code: code.into(), message: message.into() })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyEdge {
    pub id: String,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VisitPolicy {
    Node,
    Path,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkLimit {
    Error,
    Truncate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyWalkInput {
    pub domain: String,
    pub source_revision: String,
    pub edges: Vec<DependencyEdge>,
    pub roots: Vec<String>,
    pub branches: Vec<String>,
    pub maximum_depth: u64,
    /// Structural graphs keep alternate routes when one proof per reachable helper suffices.
    pub visit_policy: VisitPolicy,
    pub reverse_edges: bool,
    pub maximum_steps: u64,
    /// `truncate` ends the walk at `maximum_steps` and keeps the records found so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_work_limit: Option<WorkLimit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalkPath {
    pub edge: usize,
    pub parent: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordKind {
    Visit,
    Terminal,
    Cycle,
    Depth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WalkRecord {
    pub kind: RecordKind,
    pub root: usize,
    pub path: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub path: usize,
    pub edge: usize,
}

/// `DependencyWalkState`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyWalkState {
    pub version: u8,
    pub key: String,
    pub root: usize,
    pub steps: u64,
    pub paths: Vec<WalkPath>,
    pub records: Vec<WalkRecord>,
    pub stack: Vec<usize>,
    pub visited: Vec<String>,
    pub current: Option<Cursor>,
    pub started: bool,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

/// `DependencyWalk`.
pub struct DependencyWalk {
    pub input: DependencyWalkInput,
    pub state: DependencyWalkState,
    pub key: String,
    edges: HashMap<String, usize>,
    outgoing: HashMap<String, Vec<usize>>,
    branches: HashSet<String>,
    visited: HashSet<String>,
    visited_order: Vec<String>,
}

/// The key of a walk: the canonical hash of its input under the algorithm name.
pub fn walk_key(input: &DependencyWalkInput) -> String {
    let mut value = serde_json::to_value(input).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut value {
        map.insert("algorithm".into(), json!("dependency-walk.v1"));
    }
    hash_canonical(&value)
}

impl DependencyWalk {
    pub fn new(input: DependencyWalkInput, restored: Option<Value>) -> Result<DependencyWalk, WalkError> {
        let key = walk_key(&input);
        let edges: HashMap<String, usize> = input.edges.iter().enumerate().map(|(i, e)| (e.id.clone(), i)).collect();
        if edges.len() != input.edges.len() || input.roots.iter().any(|id| !edges.contains_key(id)) {
            return fail("DEPENDENCY_WALK_INPUT_INVALID", "Dependency edge identities must be unique and roots must exist");
        }
        const SAFE: u64 = 9_007_199_254_740_991;
        if input.maximum_depth < 1 || input.maximum_depth > SAFE || input.maximum_steps < 1 || input.maximum_steps > SAFE {
            return fail("DEPENDENCY_WALK_INPUT_INVALID", "Dependency traversal requires finite positive bounds");
        }
        let branches = input.branches.iter().cloned().collect();
        let mut outgoing: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, edge) in input.edges.iter().enumerate() {
            outgoing.entry(edge.from.clone()).or_default().push(index);
        }
        if input.reverse_edges {
            for values in outgoing.values_mut() {
                values.reverse();
            }
        }
        let state = match restored {
            None => DependencyWalkState {
                version: 1,
                key: key.clone(),
                root: 0,
                steps: 0,
                paths: Vec::new(),
                records: Vec::new(),
                stack: Vec::new(),
                visited: Vec::new(),
                current: None,
                started: false,
                complete: input.roots.is_empty(),
                truncated: None,
            },
            Some(value) => match serde_json::from_value::<DependencyWalkState>(value) {
                Ok(state) if state.version == 1 => state,
                _ => return fail("DEPENDENCY_CHECKPOINT_INVALID", "Dependency checkpoint has an invalid state schema"),
            },
        };
        if state.key != key || state.root > input.roots.len() || state.steps > input.maximum_steps {
            return fail("DEPENDENCY_CHECKPOINT_STALE", "Dependency checkpoint does not match this exact source graph and traversal contract");
        }
        let visited_order = state.visited.clone();
        let visited = visited_order.iter().cloned().collect();
        let walk = DependencyWalk { input, state, key, edges, outgoing, branches, visited, visited_order };
        walk.validate_state()?;
        Ok(walk)
    }

    fn validate_state(&self) -> Result<(), WalkError> {
        let state = &self.state;
        let input = &self.input;
        let invalid = |message: &str| fail::<()>("DEPENDENCY_CHECKPOINT_INVALID", message);
        let truncated = state.truncated == Some(true);
        let unique = |list: &[usize]| list.iter().collect::<HashSet<_>>().len() == list.len();
        if (truncated && (input.on_work_limit != Some(WorkLimit::Truncate) || !state.complete))
            || state.complete != (state.root == input.roots.len() || truncated)
            || (!state.started && (state.current.is_some() || !state.stack.is_empty()))
            || (state.complete && state.started)
            || state.paths.len() as u64 > state.steps
            || state.records.len() as u64 > state.steps
            || !unique(&state.stack)
            || state.visited.iter().collect::<HashSet<_>>().len() != state.visited.len()
        {
            return invalid("Dependency checkpoint has inconsistent lifecycle or retained work");
        }
        let root_edges: HashSet<usize> = input.roots.iter().filter_map(|id| self.edges.get(id).copied()).collect();
        let mut roots: Vec<usize> = Vec::with_capacity(state.paths.len());
        for (index, path) in state.paths.iter().enumerate() {
            if path.edge >= input.edges.len() || path.parent.is_some_and(|p| p >= index) {
                return invalid("Dependency checkpoint contains an invalid path");
            }
            match path.parent {
                None => {
                    if !root_edges.contains(&path.edge) {
                        return invalid("Dependency path starts outside the requested roots");
                    }
                    roots.push(path.edge);
                }
                Some(parent) => {
                    let previous = &input.edges[state.paths[parent].edge];
                    if previous.to != input.edges[path.edge].from {
                        return invalid("Dependency checkpoint path is disconnected from its parent edge");
                    }
                    roots.push(roots[parent]);
                }
            }
        }
        let current_root = input.roots.get(state.root);
        for &index in state.stack.iter().chain(state.current.as_ref().map(|c| &c.path)) {
            if index >= state.paths.len() || Some(&input.edges[roots[index]].id) != current_root {
                return invalid("Dependency frontier points outside its retained paths");
            }
        }
        if let Some(Cursor { path, edge }) = state.current {
            let node = &input.edges[state.paths[path].edge].to;
            if edge > self.outgoing.get(node).map_or(0, Vec::len) || state.stack.contains(&path) {
                return invalid("Dependency adjacency cursor is outside its current node or duplicates the frontier");
            }
        }
        for record in &state.records {
            if record.root >= input.roots.len() || record.path >= state.paths.len() || input.edges[roots[record.path]].id != input.roots[record.root] {
                return invalid("Dependency evidence points outside its retained graph");
            }
        }
        Ok(())
    }

    /// The edges from the root to a retained path, in order.
    pub fn path(&self, index: usize) -> Result<Vec<&DependencyEdge>, WalkError> {
        if index >= self.state.paths.len() {
            return fail("DEPENDENCY_PATH_INVALID", "Dependency path ordinal is outside the retained frontier");
        }
        let mut values = Vec::new();
        let mut cursor = Some(index);
        while let Some(at) = cursor {
            let path = self.state.paths[at];
            values.push(&self.input.edges[path.edge]);
            cursor = path.parent;
        }
        values.reverse();
        Ok(values)
    }

    fn targets(&self, index: usize) -> Vec<String> {
        self.path(index).map(|edges| edges.into_iter().map(|e| e.to.clone()).collect()).unwrap_or_default()
    }

    fn add_path(&mut self, edge: usize, parent: Option<usize>) -> usize {
        self.state.paths.push(WalkPath { edge, parent });
        self.state.paths.len() - 1
    }

    fn record(&mut self, kind: RecordKind, path: usize) {
        let root = self.state.root;
        self.state.records.push(WalkRecord { kind, path, root });
    }

    fn visit(&mut self, key: String) -> bool {
        if self.visited.insert(key.clone()) {
            self.visited_order.push(key);
            true
        } else {
            false
        }
    }

    /// Advances at most this many elementary transitions; returns whether the walk is complete.
    pub fn advance(&mut self, maximum_steps: u64) -> Result<bool, WalkError> {
        if maximum_steps < 1 {
            return fail("DEPENDENCY_BATCH_INVALID", "Dependency batch size must be positive");
        }
        let end = self.state.steps + maximum_steps;
        while !self.state.complete && self.state.steps < end {
            if self.state.steps >= self.input.maximum_steps && self.input.on_work_limit == Some(WorkLimit::Truncate) {
                self.state.truncated = Some(true);
                self.state.complete = true;
                self.state.started = false;
                self.state.current = None;
                self.state.stack.clear();
                break;
            }
            if self.state.steps >= self.input.maximum_steps {
                return fail("DEPENDENCY_WORK_LIMIT", "Dependency expansion reached its explicit work ceiling");
            }
            self.state.steps += 1;
            if !self.state.started {
                let edge = self.edges[&self.input.roots[self.state.root]];
                let root_path = self.add_path(edge, None);
                self.state.stack.push(root_path);
                self.visited.clear();
                self.visited_order.clear();
                if self.input.visit_policy == VisitPolicy::Node {
                    let to = self.input.edges[edge].to.clone();
                    self.visit(to);
                }
                self.state.started = true;
                continue;
            }
            let Some(current) = self.state.current else {
                let Some(path) = self.state.stack.pop() else {
                    self.state.root += 1;
                    self.state.started = false;
                    self.state.complete = self.state.root == self.input.roots.len();
                    continue;
                };
                if self.input.visit_policy == VisitPolicy::Path {
                    let key = self.targets(path).join("\0");
                    if !self.visit(key) {
                        continue;
                    }
                }
                self.record(RecordKind::Visit, path);
                self.state.current = Some(Cursor { path, edge: 0 });
                continue;
            };
            let node = self.input.edges[self.state.paths[current.path].edge].to.clone();
            let edge_index = self.outgoing.get(&node).and_then(|c| c.get(current.edge)).copied();
            self.state.current = Some(Cursor { path: current.path, edge: current.edge + 1 });
            let Some(edge_index) = edge_index else {
                self.state.current = None;
                continue;
            };
            let to = self.input.edges[edge_index].to.clone();
            if !self.branches.contains(&to) {
                let path = self.add_path(edge_index, Some(current.path));
                self.record(RecordKind::Terminal, path);
                continue;
            }
            let ancestors = self.targets(current.path);
            if ancestors.contains(&to) {
                let path = self.add_path(edge_index, Some(current.path));
                self.record(RecordKind::Cycle, path);
                continue;
            }
            if ancestors.len() as u64 >= self.input.maximum_depth {
                let path = self.add_path(edge_index, Some(current.path));
                self.record(RecordKind::Depth, path);
                continue;
            }
            if self.input.visit_policy == VisitPolicy::Node && !self.visit(to) {
                continue;
            }
            let path = self.add_path(edge_index, Some(current.path));
            self.state.stack.push(path);
        }
        Ok(self.state.complete)
    }

    /// The state to save, with the visited set in the order it was filled.
    pub fn checkpoint(&mut self) -> &DependencyWalkState {
        self.state.visited = self.visited_order.clone();
        &self.state
    }
}

/// `walkDependencies`: the whole walk at once.
pub fn walk_dependencies(input: DependencyWalkInput) -> Result<DependencyWalk, WalkError> {
    let mut walk = DependencyWalk::new(input, None)?;
    while !walk.state.complete {
        walk.advance(256)?;
    }
    Ok(walk)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(id: &str, from: &str, to: &str) -> DependencyEdge {
        DependencyEdge { id: id.into(), from: from.into(), to: to.into() }
    }

    fn input(edges: Vec<DependencyEdge>, roots: &[&str], branches: &[&str]) -> DependencyWalkInput {
        DependencyWalkInput {
            domain: "test".into(),
            source_revision: "r".into(),
            edges,
            roots: roots.iter().map(|s| s.to_string()).collect(),
            branches: branches.iter().map(|s| s.to_string()).collect(),
            maximum_depth: 8,
            visit_policy: VisitPolicy::Node,
            reverse_edges: false,
            maximum_steps: 1_000,
            on_work_limit: None,
        }
    }

    fn kinds(walk: &DependencyWalk) -> Vec<(RecordKind, Vec<String>)> {
        walk.state.records.iter().map(|r| (r.kind, walk.path(r.path).unwrap().iter().map(|e| e.id.clone()).collect())).collect()
    }

    #[test]
    fn records_visits_terminals_and_cycles_with_their_paths() {
        let walk =
            walk_dependencies(input(vec![edge("r", "root", "a"), edge("ab", "a", "b"), edge("ba", "b", "a"), edge("bt", "b", "leaf")], &["r"], &["a", "b"]))
                .unwrap();
        assert!(walk.state.complete);
        let records = kinds(&walk);
        assert!(records.contains(&(RecordKind::Visit, vec!["r".into()])));
        assert!(records.contains(&(RecordKind::Cycle, vec!["r".into(), "ab".into(), "ba".into()])));
        assert!(records.contains(&(RecordKind::Terminal, vec!["r".into(), "ab".into(), "bt".into()])));
    }

    #[test]
    fn depth_and_work_ceilings_hold() {
        let mut deep = input(vec![edge("r", "s", "a"), edge("ab", "a", "b"), edge("bc", "b", "c")], &["r"], &["a", "b", "c"]);
        deep.maximum_depth = 1;
        let walk = walk_dependencies(deep).unwrap();
        assert!(kinds(&walk).iter().any(|(k, _)| *k == RecordKind::Depth));
        let mut bounded = input(vec![edge("r", "s", "a"), edge("ab", "a", "b"), edge("ba", "b", "a")], &["r"], &["a", "b"]);
        bounded.maximum_steps = 2;
        assert_eq!(walk_dependencies(bounded.clone()).err().unwrap().code, "DEPENDENCY_WORK_LIMIT");
        bounded.on_work_limit = Some(WorkLimit::Truncate);
        let walk = walk_dependencies(bounded).unwrap();
        assert_eq!(walk.state.truncated, Some(true));
    }

    #[test]
    fn a_checkpoint_resumes_and_a_stale_or_tampered_one_is_refused() {
        let graph = input(vec![edge("r", "s", "a"), edge("ab", "a", "b"), edge("bt", "b", "t")], &["r"], &["a", "b"]);
        let mut walk = DependencyWalk::new(graph.clone(), None).unwrap();
        walk.advance(3).unwrap();
        let saved = serde_json::to_value(walk.checkpoint()).unwrap();
        let mut resumed = DependencyWalk::new(graph.clone(), Some(saved.clone())).unwrap();
        while !resumed.advance(256).unwrap() {}
        let whole = walk_dependencies(graph.clone()).unwrap();
        assert_eq!(resumed.state.records, whole.state.records);
        let mut other = graph.clone();
        other.source_revision = "changed".into();
        assert_eq!(DependencyWalk::new(other, Some(saved.clone())).err().unwrap().code, "DEPENDENCY_CHECKPOINT_STALE");
        let mut tampered = saved.clone();
        tampered["paths"][0]["parent"] = json!(5);
        assert_eq!(DependencyWalk::new(graph.clone(), Some(tampered)).err().unwrap().code, "DEPENDENCY_CHECKPOINT_INVALID");
        let mut unknown = saved;
        unknown["extra"] = json!(1);
        assert_eq!(DependencyWalk::new(graph, Some(unknown)).err().unwrap().code, "DEPENDENCY_CHECKPOINT_INVALID");
    }

    #[test]
    fn input_must_name_unique_edges_and_existing_roots() {
        let duplicate = input(vec![edge("r", "s", "a"), edge("r", "a", "b")], &["r"], &[]);
        assert_eq!(DependencyWalk::new(duplicate, None).err().unwrap().code, "DEPENDENCY_WALK_INPUT_INVALID");
        let missing = input(vec![edge("r", "s", "a")], &["x"], &[]);
        assert_eq!(DependencyWalk::new(missing, None).err().unwrap().code, "DEPENDENCY_WALK_INPUT_INVALID");
        let mut zero = input(vec![edge("r", "s", "a")], &["r"], &[]);
        zero.maximum_depth = 0;
        assert_eq!(DependencyWalk::new(zero, None).err().unwrap().code, "DEPENDENCY_WALK_INPUT_INVALID");
    }

    #[test]
    fn the_key_is_the_canonical_hash_of_the_input_and_algorithm() {
        let graph = input(vec![edge("r", "s", "a")], &["r"], &[]);
        let expected = hash_canonical(&json!({
            "algorithm": "dependency-walk.v1", "domain": "test", "sourceRevision": "r",
            "edges": [{ "id": "r", "from": "s", "to": "a" }], "roots": ["r"], "branches": [],
            "maximumDepth": 8, "visitPolicy": "node", "reverseEdges": false, "maximumSteps": 1000
        }));
        assert_eq!(walk_key(&graph), expected);
    }
}
