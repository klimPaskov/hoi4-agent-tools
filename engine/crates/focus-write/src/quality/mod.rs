//! The focus layout quality rubric: pure measurements over resolved grid coordinates. Ported from
//! `src/hoi4_agent_tools/focus/quality/`.

pub mod branches;
pub mod calibration;
pub mod delta;
pub mod graph;
pub mod js;
pub mod metrics;
pub mod orthogonal;
pub mod positions;
pub mod scorecard;
pub mod tool_output;
pub mod types;

use crate::model::{FocusBranchGroup, FocusNodePlan};
use calibration::{QualityCalibration, stored_quality_calibration};
use graph::build_quality_graph;
use metrics::measure_layout_quality;
use scorecard::{QualityReport, report_layout_quality};
use types::{QualityGraph, QualityMeasurement, QualityNode};

pub struct FocusLayoutQualityEvaluation {
    pub graph: QualityGraph,
    pub measurement: QualityMeasurement,
    pub report: QualityReport,
}

/// Measures one layout of a plan against the vanilla calibration (the stored one by default).
pub fn evaluate_focus_layout_quality(
    tree_id: &str,
    focuses: &[FocusNodePlan],
    branch_groups: &[FocusBranchGroup],
    nodes: &[QualityNode],
    calibration: Option<&QualityCalibration>,
) -> FocusLayoutQualityEvaluation {
    let graph = build_quality_graph(focuses, branch_groups, nodes);
    let measurement = measure_layout_quality(&graph);
    let report = report_layout_quality(&graph, &measurement, calibration.unwrap_or_else(|| stored_quality_calibration()), Some(tree_id));
    FocusLayoutQualityEvaluation { graph, measurement, report }
}
