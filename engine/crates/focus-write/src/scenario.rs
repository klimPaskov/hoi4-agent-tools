//! Structural scenario evidence for a focus tree: which focuses a set of completed focuses leaves
//! open, blocked or unresolved. Ported from `src/hoi4_agent_tools/focus/scenario.ts`.

use std::collections::{BTreeSet, HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;
use serde_json::{Value, json};

use crate::error::ServiceError;
use crate::model::{FocusRouteLock, FocusTreePlan, FocusVisibility};

fn sort_units(values: &mut [String]) {
    values.sort_by(|a, b| compare_code_units(a, b));
}

fn route_lock_satisfied(lock: &FocusRouteLock, completed: &HashSet<&str>) -> bool {
    let mut predicates: Vec<bool> = lock.required_focus_ids.iter().map(|id| completed.contains(id.as_str())).collect();
    predicates.extend(lock.excluded_focus_ids.iter().map(|id| !completed.contains(id.as_str())));
    if lock.always_impossible == Some(true) {
        predicates.push(false);
    }
    if lock.mode == "any" { predicates.iter().any(|p| *p) } else { predicates.iter().all(|p| *p) }
}

/// Reports only structural evidence. Unsupported runtime triggers remain unresolved.
pub fn inspect_focus_scenario(plan: &FocusTreePlan, completed_focus_ids: &[String]) -> Result<Value, ServiceError> {
    let known: HashSet<&str> = plan.focuses.iter().map(|f| f.id.as_str()).collect();
    // A JavaScript Set keeps first-seen order, which the unknown-focus check follows.
    let mut completed_order: Vec<&str> = Vec::new();
    let mut completed: HashSet<&str> = HashSet::new();
    for id in completed_focus_ids {
        if completed.insert(id.as_str()) {
            completed_order.push(id.as_str());
        }
    }
    let mut excluded_by: HashMap<&str, Vec<&str>> = HashMap::new();
    for focus in &plan.focuses {
        for excluded in &focus.mutually_exclusive {
            excluded_by.entry(excluded.as_str()).or_default().push(focus.id.as_str());
        }
    }
    for id in &completed_order {
        if !known.contains(id) {
            return Err(
                ServiceError::new("FOCUS_SCENARIO_UNKNOWN_FOCUS", "Scenario names an unknown focus").with_details(json!({ "treeId": plan.id, "focusId": id }))
            );
        }
    }
    let mut ordered: Vec<&crate::model::FocusNodePlan> = plan.focuses.iter().collect();
    ordered.sort_by(|a, b| compare_code_units(&a.id, &b.id));
    let mut cases: Vec<Value> = Vec::new();
    let (mut completed_count, mut blocked_count, mut unresolved_count, mut candidate_count) = (0, 0, 0, 0);
    for focus in ordered {
        let missing: Vec<Value> = focus
            .prerequisites
            .groups
            .iter()
            .filter(|group| !group.focus_ids.iter().any(|id| completed.contains(id.as_str())))
            .map(|group| {
                let mut ids = group.focus_ids.clone();
                sort_units(&mut ids);
                json!(ids)
            })
            .collect();
        let mut blocked_locks: Vec<String> =
            focus.route_locks.iter().filter(|lock| !route_lock_satisfied(lock, &completed)).map(|lock| lock.id.clone()).collect();
        sort_units(&mut blocked_locks);
        let mut exclusive_pool: Vec<&str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for id in focus.mutually_exclusive.iter().map(String::as_str).chain(excluded_by.get(focus.id.as_str()).into_iter().flatten().copied()) {
            if seen.insert(id) {
                exclusive_pool.push(id);
            }
        }
        let mut exclusive: Vec<String> = exclusive_pool.into_iter().filter(|id| completed.contains(id)).map(String::from).collect();
        sort_units(&mut exclusive);
        let mut unresolved: Vec<&str> = Vec::new();
        if focus.availability.is_some() {
            unresolved.push("available");
        }
        if focus.allow_branch.is_some() {
            unresolved.push("allow_branch");
        }
        if focus.bypass.is_some() {
            unresolved.push("bypass");
        }
        let visibility_resolved = focus.visibility == FocusVisibility::Normal
            || (focus.reveal.as_ref().is_some_and(|r| r.kind == "allow_branch")
                && focus.route_locks.iter().any(|lock| lock.field.as_deref() == Some("allow_branch")));
        if !visibility_resolved {
            unresolved.push("visibility");
        }
        let blocked = !missing.is_empty() || !blocked_locks.is_empty() || !exclusive.is_empty();
        let status = if completed.contains(focus.id.as_str()) {
            completed_count += 1;
            "completed"
        } else if blocked {
            blocked_count += 1;
            "blocked"
        } else if !unresolved.is_empty() {
            unresolved_count += 1;
            "unresolved"
        } else {
            candidate_count += 1;
            "structural_candidate"
        };
        cases.push(json!({
            "focusId": focus.id,
            "status": status,
            "missingPrerequisiteGroups": missing,
            "blockedRouteLockIds": blocked_locks,
            "exclusiveWithCompletedIds": exclusive,
            "unresolvedFields": unresolved,
        }));
    }
    let mut conflicts: BTreeSet<String> = BTreeSet::new();
    let mut conflict_keys: Vec<String> = Vec::new();
    for focus in &plan.focuses {
        if !completed.contains(focus.id.as_str()) {
            continue;
        }
        for other in &focus.mutually_exclusive {
            if !completed.contains(other.as_str()) {
                continue;
            }
            let mut pair = [focus.id.as_str(), other.as_str()];
            pair.sort_by(|a, b| compare_code_units(a, b));
            let key = pair.join("\0");
            if conflicts.insert(key.clone()) {
                conflict_keys.push(key);
            }
        }
    }
    conflict_keys.sort_by(|a, b| compare_code_units(a, b));
    let mutual_exclusion_conflicts: Vec<Value> = conflict_keys
        .iter()
        .map(|key| {
            let (left, right) = key.split_once('\0').unwrap_or((key, ""));
            json!({ "leftFocusId": left, "rightFocusId": right })
        })
        .collect();
    let mut completed_sorted: Vec<String> = completed_order.iter().map(|s| s.to_string()).collect();
    sort_units(&mut completed_sorted);
    Ok(json!({
        "treeId": plan.id,
        "completedFocusIds": completed_sorted,
        "focuses": cases,
        "mutualExclusionConflicts": mutual_exclusion_conflicts,
        "counts": {
            "completed": completed_count,
            "blocked": blocked_count,
            "unresolved": unresolved_count,
            "structuralCandidates": candidate_count,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::{FocusImportOptions, import_focus_trees, with_source};

    const SOURCE: &str = "focus_tree = {\n\tid = t\n\tfocus = { id = a x = 0 y = 0 mutually_exclusive = { focus = b } }\n\tfocus = { id = b x = 2 y = 0 }\n\tfocus = { id = c prerequisite = { focus = a } x = 0 y = 1 }\n}\n";

    fn plan() -> FocusTreePlan {
        with_source(SOURCE.as_bytes(), "t.txt", |source| import_focus_trees(source, &FocusImportOptions::default()).plans.remove(0))
    }

    #[test]
    fn a_completed_focus_blocks_its_exclusive_partner_and_opens_its_child() {
        let evidence = inspect_focus_scenario(&plan(), &["a".to_string()]).unwrap();
        let focuses = evidence["focuses"].as_array().unwrap();
        let status = |id: &str| focuses.iter().find(|f| f["focusId"] == id).unwrap()["status"].as_str().unwrap().to_string();
        assert_eq!(status("a"), "completed");
        assert_eq!(status("b"), "blocked");
        assert_eq!(status("c"), "structural_candidate");
        assert_eq!(evidence["counts"]["completed"], 1);
    }

    #[test]
    fn an_unknown_completed_focus_is_refused() {
        assert_eq!(inspect_focus_scenario(&plan(), &["zz".to_string()]).unwrap_err().code, "FOCUS_SCENARIO_UNKNOWN_FOCUS");
    }
}
