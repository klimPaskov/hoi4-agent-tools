//! The GUI inspection artifact: graph projection for large inventories and gzip encoding.
//!
//! Adapted from `src/hoi4_agent_tools/gui/inspection-artifact.ts` (main b55a8aad).

use std::collections::{BTreeMap, HashSet};
use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;

use crate::error::GuiError;
use crate::types::{GuiSourceEdge, GuiSourceGraph, GuiSourceNode};

pub const GUI_INSPECTION_COMPRESSION_THRESHOLD: usize = 134_217_728;
pub const GUI_INSPECTION_FULL_GRAPH_NODE_LIMIT: usize = 50_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectionMode {
    WorkspaceOverlayAndSelected,
    SelectedWindow,
}

impl ProjectionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProjectionMode::WorkspaceOverlayAndSelected => "workspace-overlay-and-selected",
            ProjectionMode::SelectedWindow => "selected-window",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuiInspectionGraphProjection {
    pub mode: ProjectionMode,
    pub full_counts: BTreeMap<String, usize>,
    pub returned_counts: BTreeMap<String, usize>,
}

impl GuiInspectionGraphProjection {
    /// The `graphProjection` object of the artifact JSON.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "mode": self.mode.as_str(),
            "fullCounts": self.full_counts,
            "returnedCounts": self.returned_counts,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GuiInspectionGraphArtifact {
    pub graph: GuiSourceGraph,
    pub projection: Option<GuiInspectionGraphProjection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedGuiInspectionArtifact {
    pub name: String,
    pub mime_type: &'static str,
    pub content: Vec<u8>,
    pub compressed: bool,
    pub uncompressed_bytes: usize,
}

fn is_workspace_source(path: &str) -> bool {
    path.starts_with("mod:") || path.starts_with("fixture:")
}

const WORKSPACE_SEED_KINDS: [&str; 12] = [
    "gui_file",
    "gfx_file",
    "scripted_gui_file",
    "scripted_localisation_file",
    "gui_element",
    "sprite",
    "texture",
    "font",
    "scripted_gui",
    "scripted_localisation",
    "animation_source_manifest",
    "animation_source_frame",
];

fn is_workspace_graph_seed(node: &GuiSourceNode) -> bool {
    is_workspace_source(&node.path) && WORKSPACE_SEED_KINDS.contains(&node.kind.as_str())
}

fn graph_counts(graph: &GuiSourceGraph) -> BTreeMap<String, usize> {
    [
        ("nodes", graph.nodes.len()),
        ("edges", graph.edges.len()),
        ("elements", graph.elements.len()),
        ("sprites", graph.sprites.len()),
        ("fonts", graph.fonts.len()),
        ("scriptedGuis", graph.scripted_guis.len()),
        ("animationSources", graph.animation_sources.len()),
        ("scriptedLocalisation", graph.scripted_localisation.len()),
        ("localisation", graph.localisation.len()),
    ]
    .into_iter()
    .map(|(key, count)| (key.to_string(), count))
    .collect()
}

/// A complete vanilla GUI inventory is useful for linking but wasteful to repeat in every
/// artifact. Large reports retain the workspace overlay, the selected scene, and every directly
/// connected node while recording exact full-inventory counts.
pub fn project_gui_graph_for_artifact(
    graph: &GuiSourceGraph,
    selected_source_ids: &[String],
    full_graph_node_limit: usize,
) -> GuiInspectionGraphArtifact {
    let selected_window = !selected_source_ids.is_empty();
    if !selected_window && graph.nodes.len() <= full_graph_node_limit {
        return GuiInspectionGraphArtifact { graph: graph.clone(), projection: None };
    }
    let mut retained_ids: HashSet<String> = selected_source_ids.iter().cloned().collect();
    if selected_window {
        let selected_element_names: HashSet<&str> = graph
            .elements
            .iter()
            .filter(|element| retained_ids.contains(&element.id))
            .map(|element| element.name.as_str())
            .collect();
        let mut retained_scripted_gui_names: HashSet<String> = graph
            .scripted_guis
            .iter()
            .filter(|scripted| {
                scripted.window_name.as_deref().is_some_and(|name| selected_element_names.contains(name))
                    || scripted.parent_window_name.as_deref().is_some_and(|name| selected_element_names.contains(name))
            })
            .map(|scripted| scripted.name.clone())
            .collect();
        let mut added = true;
        while added {
            added = false;
            for scripted in &graph.scripted_guis {
                let Some(parent) = &scripted.parent_scripted_gui else { continue };
                if retained_scripted_gui_names.contains(parent) && !retained_scripted_gui_names.contains(&scripted.name) {
                    retained_scripted_gui_names.insert(scripted.name.clone());
                    added = true;
                }
                if retained_scripted_gui_names.contains(&scripted.name) && !retained_scripted_gui_names.contains(parent) {
                    retained_scripted_gui_names.insert(parent.clone());
                    added = true;
                }
            }
        }
        for scripted in &graph.scripted_guis {
            if retained_scripted_gui_names.contains(&scripted.name) {
                retained_ids.insert(scripted.id.clone());
            }
        }
    } else {
        for node in &graph.nodes {
            if is_workspace_graph_seed(node) {
                retained_ids.insert(node.id.clone());
            }
        }
    }
    let mut retained_edges: Vec<GuiSourceEdge> = Vec::new();
    let mut retained_edge_ids: HashSet<String> = HashSet::new();
    let mut added_dependency = true;
    while added_dependency {
        added_dependency = false;
        for edge in &graph.edges {
            if !retained_ids.contains(&edge.from) || retained_edge_ids.contains(&edge.id) {
                continue;
            }
            retained_edges.push(edge.clone());
            retained_edge_ids.insert(edge.id.clone());
            if !retained_ids.contains(&edge.to) {
                retained_ids.insert(edge.to.clone());
                added_dependency = true;
            }
        }
    }
    for edge in &graph.edges {
        if !retained_ids.contains(&edge.to)
            || retained_edge_ids.contains(&edge.id)
            || !["contains", "decision_category_entry"].contains(&edge.kind.as_str())
        {
            continue;
        }
        retained_edges.push(edge.clone());
        retained_edge_ids.insert(edge.id.clone());
        retained_ids.insert(edge.from.clone());
    }
    let retained_localisation: HashSet<String> = graph
        .nodes
        .iter()
        .filter(|node| node.kind == "localisation" && retained_ids.contains(&node.id))
        .map(|node| format!("{}\u{0}{}", node.path, node.name))
        .collect();
    let mut retained_paths: HashSet<&str> = HashSet::new();
    retained_paths.extend(graph.elements.iter().filter(|e| retained_ids.contains(&e.id)).map(|e| e.source_path.as_str()));
    retained_paths.extend(graph.sprites.iter().filter(|e| retained_ids.contains(&e.id)).map(|e| e.source_path.as_str()));
    retained_paths.extend(graph.fonts.iter().filter(|e| retained_ids.contains(&e.id)).map(|e| e.source_path.as_str()));
    retained_paths.extend(graph.scripted_guis.iter().filter(|e| retained_ids.contains(&e.id)).map(|e| e.source_path.as_str()));
    retained_paths
        .extend(graph.animation_sources.iter().filter(|e| retained_ids.contains(&e.id)).map(|e| e.source_path.as_str()));
    retained_paths
        .extend(graph.scripted_localisation.iter().filter(|e| retained_ids.contains(&e.id)).map(|e| e.source_path.as_str()));
    let keep = |id: &String, source_path: &str| {
        retained_ids.contains(id) || (!selected_window && is_workspace_source(source_path))
    };
    let diagnostics = if selected_window {
        graph
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                (diagnostic.code == "GUI_ANIMATION_SOURCE_MANIFEST_INVALID"
                    && diagnostic
                        .location
                        .as_ref()
                        .is_some_and(|location| location.path.starts_with("mod:hoi4_agent/animation_sources/")))
                    || diagnostic.location.as_ref().is_some_and(|location| retained_paths.contains(location.path.as_str()))
                    || diagnostic
                        .related
                        .as_ref()
                        .is_some_and(|related| related.iter().any(|item| retained_paths.contains(item.path.as_str())))
            })
            .cloned()
            .collect()
    } else {
        graph.diagnostics.clone()
    };
    let retained_graph = GuiSourceGraph {
        nodes: graph.nodes.iter().filter(|node| retained_ids.contains(&node.id)).cloned().collect(),
        edges: retained_edges,
        elements: graph.elements.iter().filter(|e| keep(&e.id, &e.source_path)).cloned().collect(),
        sprites: graph.sprites.iter().filter(|e| keep(&e.id, &e.source_path)).cloned().collect(),
        fonts: graph.fonts.iter().filter(|e| keep(&e.id, &e.source_path)).cloned().collect(),
        scripted_guis: graph.scripted_guis.iter().filter(|e| keep(&e.id, &e.source_path)).cloned().collect(),
        animation_sources: graph.animation_sources.iter().filter(|e| keep(&e.id, &e.source_path)).cloned().collect(),
        scripted_localisation: graph
            .scripted_localisation
            .iter()
            .filter(|e| keep(&e.id, &e.source_path))
            .cloned()
            .collect(),
        localisation: graph
            .localisation
            .iter()
            .filter(|value| retained_localisation.contains(&format!("{}\u{0}{}", value.source_path, value.key)))
            .cloned()
            .collect(),
        diagnostics,
        ..graph.clone()
    };
    let projection = GuiInspectionGraphProjection {
        mode: if selected_window { ProjectionMode::SelectedWindow } else { ProjectionMode::WorkspaceOverlayAndSelected },
        full_counts: graph_counts(graph),
        returned_counts: graph_counts(&retained_graph),
    };
    GuiInspectionGraphArtifact { graph: retained_graph, projection: Some(projection) }
}

/// Keeps small reports directly readable and compresses very large source graphs
/// deterministically (gzip level 1, as the TypeScript does).
pub fn encode_gui_inspection_artifact(
    name: &str,
    json: &str,
    compression_threshold: usize,
) -> Result<EncodedGuiInspectionArtifact, GuiError> {
    let uncompressed_bytes = json.len();
    if uncompressed_bytes <= compression_threshold {
        return Ok(EncodedGuiInspectionArtifact {
            name: name.to_string(),
            mime_type: "application/json",
            content: json.as_bytes().to_vec(),
            compressed: false,
            uncompressed_bytes,
        });
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(1));
    encoder
        .write_all(json.as_bytes())
        .and_then(|()| encoder.try_finish())
        .map_err(|error| GuiError::new("GUI_ARTIFACT_ENCODING_FAILED", format!("The inspection could not be compressed: {error}")))?;
    let content = encoder
        .finish()
        .map_err(|error| GuiError::new("GUI_ARTIFACT_ENCODING_FAILED", format!("The inspection could not be compressed: {error}")))?;
    Ok(EncodedGuiInspectionArtifact {
        name: format!("{name}.gz"),
        mime_type: "application/gzip",
        content,
        compressed: true,
        uncompressed_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::*;
    use std::collections::BTreeMap;

    fn node(id: &str, kind: &str, path: &str) -> GuiSourceNode {
        GuiSourceNode {
            id: id.into(),
            kind: kind.into(),
            name: id.into(),
            path: path.into(),
            location: None,
            metadata: BTreeMap::new(),
        }
    }

    fn graph(nodes: Vec<GuiSourceNode>, edges: Vec<GuiSourceEdge>) -> GuiSourceGraph {
        GuiSourceGraph {
            complete: true,
            skipped_source_count: 0,
            skipped_sources: vec![],
            skipped_possible_symbol_kinds: vec![],
            nodes,
            edges,
            elements: vec![],
            sprites: vec![],
            fonts: vec![],
            text_colours: BTreeMap::new(),
            scripted_guis: vec![],
            animation_sources: vec![],
            scripted_localisation: vec![],
            localisation: vec![],
            source_hashes: BTreeMap::new(),
            files_scanned: vec![],
            diagnostics: vec![],
        }
    }

    fn edge(id: &str, kind: &str, from: &str, to: &str) -> GuiSourceEdge {
        GuiSourceEdge {
            id: id.into(),
            kind: kind.into(),
            from: from.into(),
            to: to.into(),
            resolved: true,
            partial_inventory: None,
            location: None,
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn a_small_graph_is_kept_whole() {
        let source = graph(vec![node("a", "sprite", "mod:x.gfx")], vec![]);
        let projected = project_gui_graph_for_artifact(&source, &[], GUI_INSPECTION_FULL_GRAPH_NODE_LIMIT);
        assert_eq!(projected.graph, source);
        assert!(projected.projection.is_none());
    }

    #[test]
    fn a_large_graph_keeps_the_workspace_overlay_and_what_it_links_to() {
        let source = graph(
            vec![
                node("mine", "sprite", "mod:x.gfx"),
                node("tex", "texture", "game:t.dds"),
                node("vanilla", "sprite", "game:v.gfx"),
            ],
            vec![edge("e1", "uses_texture", "mine", "tex"), edge("e2", "uses_texture", "vanilla", "tex")],
        );
        let projected = project_gui_graph_for_artifact(&source, &[], 1);
        let ids: Vec<&str> = projected.graph.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["mine", "tex"]);
        assert_eq!(projected.graph.edges.len(), 1);
        let projection = projected.projection.unwrap();
        assert_eq!(projection.mode.as_str(), "workspace-overlay-and-selected");
        assert_eq!(projection.full_counts["nodes"], 3);
        assert_eq!(projection.returned_counts["nodes"], 2);
    }

    #[test]
    fn compresses_only_above_the_threshold() {
        let small = encode_gui_inspection_artifact("a.json", "{}", 10).unwrap();
        assert!(!small.compressed);
        assert_eq!(small.mime_type, "application/json");
        let large = encode_gui_inspection_artifact("a.json", &"x".repeat(100), 10).unwrap();
        assert!(large.compressed);
        assert_eq!(large.name, "a.json.gz");
        assert_eq!(&large.content[..2], &[0x1f, 0x8b]);
        assert_eq!(large.uncompressed_bytes, 100);
    }
}
