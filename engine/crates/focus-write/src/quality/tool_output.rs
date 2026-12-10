//! The part of a quality report an operation result carries inline. Ported from
//! `quality/tool-output.ts`.

use std::collections::HashSet;

use hoi4_core::diagnostics::{Category, Diagnostic, Severity, SourceLocation};
use serde_json::{Map, Value, json};

use super::scorecard::{QualityReport, ScorecardRow, ScorecardStatus};

/// Inline rows are bounded; the linked artifact holds the whole scorecard.
pub const INLINE_SCORECARD_ROWS: usize = 12;
const INLINE_BRANCHES: usize = 12;

/// Diagnostics of the curved connector model. The game draws right-angle connectors, so a curve
/// crossing or passing a plaque is mostly an artefact; the scorecard reports the in-game model.
pub const CURVED_CONNECTOR_DIAGNOSTIC_CODES: [&str; 3] = [
    "FOCUS_LAYOUT_CONNECTOR_CROSSING_UNSATISFIED",
    "FOCUS_AVOIDABLE_CONNECTOR_CROSSING",
    "FOCUS_LAYOUT_CONNECTOR_THROUGH_NODE",
];

pub fn without_curved_connector_diagnostics(diagnostics: &[Diagnostic]) -> Vec<Diagnostic> {
    let codes: HashSet<&str> = CURVED_CONNECTOR_DIAGNOSTIC_CODES.iter().copied().collect();
    diagnostics.iter().filter(|d| !codes.contains(d.code.as_str())).cloned().collect()
}

/// `value.length <= limit ? value : value.slice(0, limit - 1) + '…'`, counted in UTF-16 code units.
pub fn trim_text(value: &str, limit: usize) -> String {
    let units: Vec<u16> = value.encode_utf16().collect();
    if units.len() <= limit {
        return value.to_string();
    }
    format!("{}…", String::from_utf16_lossy(&units[..limit - 1]))
}

fn is_failing(status: ScorecardStatus) -> bool {
    matches!(status, ScorecardStatus::Blocked | ScorecardStatus::Revise | ScorecardStatus::Review | ScorecardStatus::Flag)
}

/// How much of a report an operation result carries inline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutQualityDetail {
    Full,
    Compact,
    Minimal,
}

impl LayoutQualityDetail {
    fn limits(self) -> (usize, usize, usize, usize) {
        match self {
            Self::Full => (INLINE_SCORECARD_ROWS, 6, 6, INLINE_BRANCHES),
            Self::Compact => (6, 3, 0, 0),
            Self::Minimal => (0, 1, 0, 0),
        }
    }
}

fn trim_row(row: &ScorecardRow) -> Value {
    let mut value = row.to_json();
    let object = value.as_object_mut().expect("a row object");
    object.insert("message".into(), json!(trim_text(&row.message, 500)));
    if let Some(fix) = &row.fix {
        let mut fix_value = fix.to_json();
        let fix_object = fix_value.as_object_mut().expect("a fix object");
        fix_object.insert("targetFocusIds".into(), json!(fix.target_focus_ids.iter().take(16).collect::<Vec<_>>()));
        fix_object.insert("suggested".into(), json!(trim_text(&fix.suggested, 400)));
        fix_object.insert("expectedMetricChange".into(), json!(trim_text(&fix.expected_metric_change, 200)));
        object.insert("fix".into(), fix_value);
    }
    value
}

/// The part of a report an operation result carries inline.
pub fn layout_quality_output(report: &QualityReport, detail: LayoutQualityDetail) -> Value {
    let (rows, actions, notes, branches) = detail.limits();
    let failing = report.scorecard.iter().filter(|r| is_failing(r.status)).count();
    let scorecard: Vec<Value> = report
        .scorecard
        .iter()
        .take(rows)
        .map(|row| {
            if is_failing(row.status) {
                trim_row(row)
            } else {
                let mut value = row.to_json();
                let object = value.as_object_mut().expect("a row object");
                object.insert("message".into(), json!(""));
                object.insert("where".into(), json!([]));
                value
            }
        })
        .collect();
    json!({
        "verdict": report.verdict,
        "score": report.score,
        "summary": trim_text(&report.summary, 480),
        "focusCount": report.focus_count,
        "bucket": report.bucket,
        "softMetricsEvaluated": report.soft_metrics_evaluated,
        "scorecard": scorecard,
        "failingRowCount": failing,
        "nextActions": report.next_actions.iter().take(actions).map(|a| trim_text(a, 400)).collect::<Vec<_>>(),
        "notEvaluated": report.not_evaluated.iter().take(notes).map(|a| trim_text(a, 300)).collect::<Vec<_>>(),
        "branches": report.branches.iter().take(branches).map(|b| json!({
            "id": b.id,
            "focusCount": b.focus_count,
            "minimumX": b.minimum_x,
            "maximumX": b.maximum_x,
            "minimumY": b.minimum_y,
            "maximumY": b.maximum_y,
        })).collect::<Vec<_>>(),
    })
}

fn verdict_rank(verdict: &str) -> u8 {
    match verdict {
        "pass" => 0,
        "review" => 1,
        "revise" => 2,
        _ => 3,
    }
}

pub fn worst_verdict(verdicts: &[&'static str]) -> &'static str {
    verdicts.iter().fold("pass", |worst, verdict| if verdict_rank(verdict) > verdict_rank(worst) { *verdict } else { worst })
}

/// One diagnostic per tree whose verdict asks for attention, so the verdict reaches `diagnostics`.
pub fn layout_verdict_diagnostic(tree_id: &str, report: &QualityReport, location: Option<SourceLocation>) -> Option<Diagnostic> {
    if report.verdict == "pass" {
        return None;
    }
    let failing: Vec<&ScorecardRow> = report.scorecard.iter().filter(|r| is_failing(r.status) && r.status != ScorecardStatus::Flag).collect();
    let message = if report.verdict == "review" {
        format!("Layout of {tree_id} needs a visual review: {}", report.summary)
    } else {
        format!("Layout of {tree_id} is not finished: {}. Structure ok never means the layout is good", report.summary)
    };
    let mut diagnostic = Diagnostic::new(
        format!("FOCUS_LAYOUT_VERDICT_{}", report.verdict.to_uppercase()),
        if report.verdict == "review" { Severity::Info } else { Severity::Warning },
        Category::Layout,
        message,
    );
    diagnostic.location = location;
    let mut details = Map::new();
    details.insert("treeId".into(), json!(tree_id));
    details.insert("verdict".into(), json!(report.verdict));
    details.insert("score".into(), json!(report.score));
    details.insert(
        "metrics".into(),
        Value::Array(failing.iter().take(8).map(|r| json!({ "id": r.id, "value": super::js::json_number(r.value), "status": r.status.as_str() })).collect()),
    );
    details.insert("nextActions".into(), json!(report.next_actions.iter().take(3).map(|a| trim_text(a, 300)).collect::<Vec<_>>()));
    diagnostic.details = Some(details);
    Some(diagnostic)
}

/// The check that keeps "structure ok" from reading as "done". It never changes `validation.passed`.
pub fn layout_validation_check(entries: &[(&str, &QualityReport)]) -> Value {
    let worst = worst_verdict(&entries.iter().map(|(_, report)| report.verdict).collect::<Vec<_>>());
    let detail = if entries.len() == 1 {
        entries[0].1.summary.clone()
    } else {
        format!(
            "layout verdicts: {}{}",
            entries.iter().take(8).map(|(tree_id, report)| format!("{tree_id} {}", report.verdict)).collect::<Vec<_>>().join(", "),
            if entries.len() > 8 { format!(" and {} more", entries.len() - 8) } else { String::new() }
        )
    };
    json!({
        "id": "focus-layout-verdict",
        "passed": worst == "pass" || worst == "review",
        "message": trim_text(&format!("{detail}. Not evaluated: gameplay and balance, visual review (call hoi4.focus_render), in-game connector geometry"), 1000),
    })
}
