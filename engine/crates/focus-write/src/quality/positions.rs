//! Resolves the grid coordinates of a plan whose focuses all carry a fixed or relative position,
//! the way the game reads them. Ported from `quality/positions.ts`.

use std::collections::{HashMap, HashSet};

use super::types::QualityNode;
use crate::model::{FocusNodePlan, FocusPosition};

/// Returns `None` when a focus is placed by the solver or an anchor is missing or circular, so the
/// caller falls back to the layout engine.
pub fn resolve_static_positions(focuses: &[FocusNodePlan]) -> Option<Vec<QualityNode>> {
    let by_id: HashMap<&str, &FocusNodePlan> = focuses.iter().map(|focus| (focus.id.as_str(), focus)).collect();
    let mut resolved: HashMap<String, (i64, i64)> = HashMap::new();
    let mut resolving: HashSet<String> = HashSet::new();
    fn resolve(
        id: &str,
        by_id: &HashMap<&str, &FocusNodePlan>,
        resolved: &mut HashMap<String, (i64, i64)>,
        resolving: &mut HashSet<String>,
    ) -> Option<(i64, i64)> {
        if let Some(known) = resolved.get(id) {
            return Some(*known);
        }
        let focus = by_id.get(id)?;
        if resolving.contains(id) {
            return None;
        }
        resolving.insert(id.to_string());
        let node = match &focus.position {
            FocusPosition::Fixed { x, y, .. } => Some((*x, *y)),
            FocusPosition::Relative { x, y, relative_to, .. } => resolve(relative_to, by_id, resolved, resolving).map(|anchor| (anchor.0 + x, anchor.1 + y)),
            FocusPosition::Auto { .. } => None,
        };
        resolving.remove(id);
        if let Some(node) = node {
            resolved.insert(id.to_string(), node);
        }
        node
    }
    let mut nodes = Vec::new();
    for focus in focuses {
        let (x, y) = resolve(&focus.id, &by_id, &mut resolved, &mut resolving)?;
        nodes.push(QualityNode { id: focus.id.clone(), x, y });
    }
    Some(nodes)
}
