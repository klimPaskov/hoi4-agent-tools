//! The engine's whole-mod check, in process.
//!
//! New in packet at5-health. The TypeScript tools ran `hoi4-engine check --format json
//! --fail-on never` and read the report's findings and layers; this runs the same analysis through
//! the library (`Analysis::run` over `Workspace::load`, as `cmd_check` does) and keeps the fields
//! the tools read.

use std::path::PathBuf;

use hoi4_engine::findings::Severity;
use hoi4_engine::{Analysis, Vocabulary, Workspace, WorkspaceOptions};

use crate::view::View;

/// A finding of the engine's check, with the fields the health tools read.
#[derive(Debug, Clone)]
pub struct EngineFinding {
    pub code: String,
    /// `error`, `warning` or `info`.
    pub severity: String,
    pub message: String,
    pub path: String,
    pub layer: String,
    pub line: u32,
    pub column: u32,
    pub subject: Option<String>,
    pub context: Option<String>,
    pub suggestion: Option<String>,
}

#[derive(Debug, Default)]
pub struct EngineCheck {
    /// `checkedLayerName`: the last layer in load order.
    pub layer: Option<String>,
    pub findings: Vec<EngineFinding>,
}

/// `runEngineCheck` of a view: the mod, its dependencies and, when the workspace lists DLC
/// layers, the game's DLC.
pub fn run(view: &View) -> EngineCheck {
    let game = view.game_root.as_ref().map(PathBuf::from).filter(|p| p.is_dir());
    let options = WorkspaceOptions {
        game,
        include_dlc: view.dlc_layers > 0,
        dependencies: view.dependency_roots.iter().map(PathBuf::from).collect(),
        target: Some(PathBuf::from(&view.mod_root)),
    };
    let vocab = options.game.as_deref().map(Vocabulary::from_game).unwrap_or_default();
    let analysis = Analysis::run(Workspace::load(&options), vocab);
    let layer = analysis.workspace.layers.last().map(|l| l.name.clone());
    let findings = analysis
        .findings
        .iter()
        .map(|f| EngineFinding {
            code: f.code.clone(),
            severity: match f.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
                Severity::Info => "info",
            }
            .to_string(),
            message: f.message.clone(),
            path: f.path.clone(),
            layer: f.layer.clone(),
            line: f.line,
            column: f.column,
            subject: f.subject.clone(),
            context: f.context.clone(),
            suggestion: f.suggestion.clone(),
        })
        .collect();
    EngineCheck { layer, findings }
}
