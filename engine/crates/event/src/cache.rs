//! The engine-held event graph cache.
//!
//! A built graph is large (a big total conversion mod has millions of nodes and edges), so it is
//! built once and held here as the compact [`Value`] with its typed view, keyed by workspace and
//! the options that shape it. A later `inspect`, trace, compare or render of the same revision
//! reads the held graph instead of sending it over the wire or building it again. The cache keeps
//! the last [`PER_WORKSPACE`] graphs of a workspace (the current one and the one a comparison
//! needs) and at most [`WORKSPACES`] workspaces, least recently used first out.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::compare::event_graph_hash;
use crate::graph::Graph;
use crate::queries::Query;
use crate::val::Value;

/// Graphs kept per workspace: the current one and the previous one for `compare`.
pub const PER_WORKSPACE: usize = 2;
/// Workspaces kept at once.
pub const WORKSPACES: usize = 3;

/// What shapes a graph besides the files: the analysis mode and whether helpers are projected.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Shape {
    pub analysis_mode: String,
    pub project_helpers: bool,
}

/// One held graph.
pub struct CachedGraph {
    pub revision: String,
    pub shape: Shape,
    pub graph: Value,
    typed: OnceLock<Arc<Graph>>,
    hash: OnceLock<String>,
}

impl CachedGraph {
    /// Holds `graph`; its typed view is read on the first query that needs it.
    pub fn new(revision: String, shape: Shape, graph: Value) -> CachedGraph {
        CachedGraph { revision, shape, graph, typed: OnceLock::new(), hash: OnceLock::new() }
    }

    /// A query over the held graph.
    pub fn query(&self) -> Result<Query<'_>, serde_json::Error> {
        if let Some(typed) = self.typed.get() {
            return Ok(Query::with_typed(&self.graph, typed.clone()));
        }
        let typed = Query::typed_view(&self.graph)?;
        let typed = self.typed.get_or_init(|| typed).clone();
        Ok(Query::with_typed(&self.graph, typed))
    }

    /// The semantic graph hash, computed once.
    pub fn graph_hash(&self) -> &str {
        self.hash.get_or_init(|| event_graph_hash(&self.graph))
    }
}

struct Workspace {
    used: u64,
    /// Newest first.
    graphs: Vec<Arc<CachedGraph>>,
}

#[derive(Default)]
struct Store {
    clock: u64,
    workspaces: HashMap<String, Workspace>,
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Store::default()))
}

fn lock() -> std::sync::MutexGuard<'static, Store> {
    store().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The held graph of this workspace, revision and shape.
pub fn get(workspace_id: &str, revision: &str, shape: &Shape) -> Option<Arc<CachedGraph>> {
    let mut store = lock();
    store.clock += 1;
    let clock = store.clock;
    let workspace = store.workspaces.get_mut(workspace_id)?;
    let found = workspace.graphs.iter().find(|held| held.revision == revision && &held.shape == shape).cloned()?;
    workspace.used = clock;
    Some(found)
}

/// Holds a graph and returns the held copy. A graph of the same revision and shape is replaced.
pub fn put(workspace_id: &str, graph: CachedGraph) -> Arc<CachedGraph> {
    let held = Arc::new(graph);
    hold(workspace_id, held.clone());
    held
}

/// Holds an already shared graph.
pub fn hold(workspace_id: &str, held: Arc<CachedGraph>) {
    let mut store = lock();
    store.clock += 1;
    let clock = store.clock;
    let workspace = store.workspaces.entry(workspace_id.to_string()).or_insert_with(|| Workspace { used: clock, graphs: Vec::new() });
    workspace.used = clock;
    workspace.graphs.retain(|other| !(other.revision == held.revision && other.shape == held.shape));
    workspace.graphs.insert(0, held);
    workspace.graphs.truncate(PER_WORKSPACE);
    while store.workspaces.len() > WORKSPACES {
        let oldest = store.workspaces.iter().min_by_key(|(_, workspace)| workspace.used).map(|(id, _)| id.clone());
        match oldest {
            Some(id) => store.workspaces.remove(&id),
            None => break,
        };
    }
}

/// The held graph of a workspace by revision alone, newest shape first (a comparison names the
/// revision it compares against).
pub fn by_revision(workspace_id: &str, revision: &str) -> Option<Arc<CachedGraph>> {
    let store = lock();
    store.workspaces.get(workspace_id)?.graphs.iter().find(|held| held.revision == revision).cloned()
}

/// Drops every graph of a workspace (its files changed).
pub fn invalidate(workspace_id: &str) {
    lock().workspaces.remove(workspace_id);
}

/// Drops everything (tests).
pub fn clear() {
    lock().workspaces.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::val::json;

    fn graph(revision: &str) -> Value {
        json!({ "revision": revision, "nodes": [], "edges": [], "stateAccesses": [], "stateLinks": [], "issues": [], "unresolved": [] })
    }

    fn shape(mode: &str) -> Shape {
        Shape { analysis_mode: mode.to_string(), project_helpers: true }
    }

    fn hold(workspace: &str, revision: &str, mode: &str) -> Arc<CachedGraph> {
        put(workspace, CachedGraph::new(revision.to_string(), shape(mode), graph(revision)))
    }

    #[test]
    fn a_workspace_keeps_its_two_newest_graphs() {
        hold("cache-keep", "r1", "full");
        hold("cache-keep", "r2", "full");
        hold("cache-keep", "r3", "full");
        assert!(get("cache-keep", "r1", &shape("full")).is_none());
        assert!(get("cache-keep", "r2", &shape("full")).is_some());
        assert!(get("cache-keep", "r3", &shape("full")).is_some());
        assert!(by_revision("cache-keep", "r2").is_some());
    }

    #[test]
    fn shape_and_revision_both_select_the_graph() {
        hold("cache-shape", "r1", "full");
        assert!(get("cache-shape", "r1", &shape("focused")).is_none());
        assert!(get("cache-shape", "r2", &shape("full")).is_none());
        assert!(get("cache-other", "r1", &shape("full")).is_none());
    }

    #[test]
    fn invalidating_a_workspace_drops_its_graphs_only() {
        hold("cache-inv-a", "r1", "full");
        hold("cache-inv-b", "r1", "full");
        invalidate("cache-inv-a");
        assert!(get("cache-inv-a", "r1", &shape("full")).is_none());
        assert!(get("cache-inv-b", "r1", &shape("full")).is_some());
    }

    #[test]
    fn the_hash_is_computed_once_and_the_query_reads_the_held_graph() {
        let held = hold("cache-hash", "r1", "full");
        let first = held.graph_hash().to_string();
        assert_eq!(first, held.graph_hash());
        assert!(held.query().unwrap().nodes().is_empty());
    }
}
