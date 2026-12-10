//! Prints, as JSON lines, every stage of the focus pipeline for one source file: the import
//! diagnostics, and for each tree its plan, layout, quality report, lint diagnostics and compiled
//! source hash. `scripts/focus-parity.ts` runs the same stages in TypeScript and compares them.
//!
//! The one argument is a JSON file holding `{ "path": display path, "file": real path }`.

use hoi4_core::canonical::sha256_hex;
use hoi4_focus_write::compiler::compile_focus_tree;
use hoi4_focus_write::importer::{FocusImportOptions, import_focus_trees, with_source};
use hoi4_focus_write::layout::layout_focus_tree;
use hoi4_focus_write::lint::{FocusLintOptions, lint_focus_tree};
use hoi4_focus_write::model::FocusLayoutOptions;
use hoi4_focus_write::quality::evaluate_focus_layout_quality;
use hoi4_focus_write::quality::types::QualityNode;
use serde_json::{Value, json};

fn record(file: &str, index: i64, stage: &str, value: Value) {
    println!("{}", json!({ "file": file, "index": index, "stage": stage, "value": value }));
}

fn error_value(code: &str) -> Value {
    json!({ "error": { "code": code } })
}

fn main() {
    let argument = std::env::args().nth(1).expect("the request file");
    let request: Value = serde_json::from_slice(&std::fs::read(argument).expect("readable request")).expect("request JSON");
    let display = request["path"].as_str().expect("path");
    let bytes = std::fs::read(request["file"].as_str().expect("file")).expect("readable source");
    with_source(&bytes, display, |source| {
        let imported = import_focus_trees(source, &FocusImportOptions::default());
        record(display, -1, "import-diagnostics", serde_json::to_value(&imported.diagnostics).expect("diagnostics"));
        for (index, plan) in imported.plans.iter().enumerate() {
            let index = index as i64;
            record(display, index, "plan", serde_json::to_value(plan).expect("plan"));
            let layout = match layout_focus_tree(plan, &FocusLayoutOptions::default()) {
                Ok(layout) => layout,
                Err(error) => {
                    record(display, index, "layout", error_value(&error.code));
                    continue;
                }
            };
            record(display, index, "layout", serde_json::to_value(&layout).expect("layout"));
            let nodes: Vec<QualityNode> = layout.nodes.iter().map(|n| QualityNode { id: n.id.clone(), x: n.x, y: n.y }).collect();
            let evaluation = evaluate_focus_layout_quality(&plan.id, &plan.focuses, &plan.branch_groups, &nodes, None);
            record(display, index, "quality", evaluation.report.to_json());
            match lint_focus_tree(plan, &FocusLintOptions { layout: Some(&layout), ..Default::default() }) {
                Ok(diagnostics) => record(display, index, "lint", serde_json::to_value(&diagnostics).expect("diagnostics")),
                Err(error) => record(display, index, "lint", error_value(&error.code)),
            }
            match compile_focus_tree(plan, Some(&layout)) {
                Ok(text) => record(display, index, "compile", json!(sha256_hex(text.as_bytes()))),
                Err(error) => record(display, index, "compile", error_value(&error.code)),
            }
        }
    });
}
