//! Measures every metric of the layout rubric on resolved grid coordinates. Ported from
//! `quality/metrics.ts`.

use std::collections::{HashMap, HashSet};

use hoi4_core::canonical::compare_code_units;

use super::orthogonal::{ORTHOGONAL_PLAQUE_WIDTH, measure_orthogonal_connectors};
use super::types::*;

/// Below this many focuses a tree is too small for the vanilla-calibrated soft metrics.
pub const MINIMUM_FOCUSES_FOR_SOFT_METRICS: usize = 8;
/// A tree this large skips the quadratic sibling-subtree comparison (S7).
const INTERLEAVING_NODE_MAX: usize = 3_000;
/// Rows below an exclusive choice within which reconvergence counts as "no lasting consequence".
pub const CONVERGENCE_ROW_WINDOW: i64 = 12;
/// Choices that rejoin sooner than this are an ordinary fork-and-merge, not a hollow choice.
pub const CONVERGENCE_MINIMUM_ROWS: i64 = 6;
const LOCATOR_LIMIT: usize = 24;

fn limited<T>(mut values: Vec<T>) -> Vec<T> {
    values.truncate(LOCATOR_LIMIT);
    values
}

struct EmptyRectangle {
    fraction: f64,
    region: Option<QualityRegion>,
}

/// Largest empty axis-aligned rectangle inside the bounding box, as a fraction of the box. A plaque
/// occupies its own column and the next, because neighbouring plaques are two columns apart.
fn largest_empty_rectangle(graph: &QualityGraph, minimum_x: i64, minimum_y: i64, width: i64, rows: i64) -> EmptyRectangle {
    let columns = (width + 2) as usize;
    let rows_count = rows as usize;
    let mut occupied = vec![vec![0u8; columns]; rows_count];
    for node in &graph.nodes {
        let row = &mut occupied[(node.y - minimum_y) as usize];
        row[(node.x - minimum_x) as usize] = 1;
        row[(node.x - minimum_x + 1) as usize] = 1;
    }
    let mut best_area: usize = 0;
    let mut best: Option<(usize, usize, usize, usize)> = None;
    let mut heights = vec![0usize; columns];
    for row in 0..rows_count {
        let cells = &occupied[row];
        for column in 0..columns {
            heights[column] = if cells[column] == 1 { 0 } else { heights[column] + 1 };
        }
        let mut stack: Vec<(usize, usize)> = Vec::new();
        for column in 0..=columns {
            let height = if column == columns { 0 } else { heights[column] };
            let mut start = column;
            while let Some(&(top_start, top_height)) = stack.last() {
                if top_height < height {
                    break;
                }
                stack.pop();
                let area = top_height * (column - top_start);
                if area > best_area {
                    best_area = area;
                    best = Some((row, top_start, column - top_start, top_height));
                }
                start = top_start;
            }
            stack.push((start, height));
        }
    }
    EmptyRectangle {
        fraction: best_area as f64 / (columns * rows_count) as f64,
        region: best.map(|(row, column, width, height)| QualityRegion {
            minimum_x: minimum_x + column as i64,
            maximum_x: minimum_x + column as i64 + width as i64 - 1,
            minimum_y: minimum_y + row as i64 - height as i64 + 1,
            maximum_y: minimum_y + row as i64,
        }),
    }
}

fn descendants(graph: &QualityGraph, start: &str, blocked: &HashSet<String>, maximum_row: Option<i64>) -> HashSet<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = graph.children.get(start).cloned().unwrap_or_default();
    while let Some(id) = stack.pop() {
        if seen.contains(&id) || blocked.contains(&id) {
            continue;
        }
        if let Some(maximum) = maximum_row
            && graph.position.get(&id).map_or(0, |p| p.1) > maximum
        {
            continue;
        }
        seen.insert(id.clone());
        if let Some(children) = graph.children.get(&id) {
            stack.extend(children.iter().cloned());
        }
    }
    seen
}

/// Children that have this parent as their only prerequisite.
fn owned_children(graph: &QualityGraph, parent_id: &str) -> Vec<String> {
    graph.children.get(parent_id).map(|c| c.iter().filter(|child| graph.parents.get(*child).map_or(0, Vec::len) == 1).cloned().collect()).unwrap_or_default()
}

fn longest_single_successor_chain(graph: &QualityGraph) -> Vec<String> {
    let linear = |id: &str| graph.parents.get(id).map_or(0, Vec::len) == 1 && graph.children.get(id).map_or(0, Vec::len) == 1;
    let mut seen: HashSet<String> = HashSet::new();
    let mut longest: Vec<String> = Vec::new();
    for node in &graph.nodes {
        let id = &node.id;
        if !linear(id) {
            continue;
        }
        let parent = &graph.parents[id][0];
        if linear(parent) && graph.children.get(parent).map_or(0, Vec::len) == 1 {
            continue;
        }
        let mut chain: Vec<String> = Vec::new();
        let mut current: Option<String> = Some(id.clone());
        while let Some(at) = current.clone() {
            if !linear(&at) || seen.contains(&at) {
                break;
            }
            seen.insert(at.clone());
            chain.push(at.clone());
            current = graph.children[&at].first().cloned();
        }
        if chain.len() > longest.len() {
            longest = chain;
        }
    }
    longest
}

fn exclusive_sets(graph: &QualityGraph) -> Vec<Vec<String>> {
    let mut parent: HashMap<String, String> = HashMap::new();
    fn find(parent: &mut HashMap<String, String>, id: &str) -> String {
        let mut root = id.to_string();
        while parent.get(&root).cloned().unwrap_or_else(|| root.clone()) != root {
            root = parent[&root].clone();
        }
        parent.insert(id.to_string(), root.clone());
        root
    }
    for (left, right) in &graph.exclusions {
        let left_root = find(&mut parent, left);
        let right_root = find(&mut parent, right);
        parent.insert(left_root, right_root);
    }
    let mut order: Vec<String> = Vec::new();
    let mut sets: HashMap<String, Vec<String>> = HashMap::new();
    for (left, right) in &graph.exclusions {
        for id in [left, right] {
            let root = find(&mut parent, id);
            let members = sets.entry(root.clone()).or_insert_with(|| {
                order.push(root.clone());
                Vec::new()
            });
            if !members.contains(id) {
                members.push(id.clone());
            }
        }
    }
    let mut result: Vec<Vec<String>> = order
        .into_iter()
        .map(|root| {
            let mut members = sets.remove(&root).unwrap_or_default();
            members.sort_by(|a, b| compare_code_units(a, b));
            members
        })
        .collect();
    result.sort_by(|left, right| compare_code_units(&left.join("\0"), &right.join("\0")));
    result
}

/// Focuses whose coordinates cannot be judged: an unevaluated offset or a conditional branch.
fn unjudged(graph: &QualityGraph, id: &str) -> bool {
    graph.offset_dependent.contains(id) || graph.conditional.contains(id)
}

/// Measures every metric of the layout rubric.
pub fn measure_layout_quality(graph: &QualityGraph) -> QualityMeasurement {
    let node_count = graph.nodes.len();
    let edge_count = graph.edges.len();
    let mut values: std::collections::BTreeMap<String, f64> = Default::default();
    let mut not_evaluated: Vec<String> = Vec::new();
    let mut locators = QualityLocators::default();
    let mut counts = QualityCounts::default();
    if node_count == 0 {
        return QualityMeasurement { node_count, edge_count, width: 0, rows: 0, values, counts, locators, not_evaluated };
    }
    let xs: Vec<i64> = graph.nodes.iter().map(|n| n.x).collect();
    let ys: Vec<i64> = graph.nodes.iter().map(|n| n.y).collect();
    let minimum_x = *xs.iter().min().expect("nodes");
    let maximum_x = *xs.iter().max().expect("nodes");
    let minimum_y = *ys.iter().min().expect("nodes");
    let maximum_y = *ys.iter().max().expect("nodes");
    let width = maximum_x - minimum_x;
    let rows = maximum_y - minimum_y + 1;
    let per100 = |count: i64| -> f64 { if edge_count == 0 { 0.0 } else { (100 * count) as f64 / edge_count as f64 } };

    // H1 duplicate coordinates and H3 overlapping plaques.
    let mut coordinate_order: Vec<String> = Vec::new();
    let mut by_coordinate: HashMap<String, Vec<String>> = HashMap::new();
    let mut row_order: Vec<i64> = Vec::new();
    let mut by_row: HashMap<i64, Vec<(String, i64)>> = HashMap::new();
    for node in &graph.nodes {
        let key = format!("{},{}", node.x, node.y);
        let group = by_coordinate.entry(key.clone()).or_default();
        if group.is_empty() {
            coordinate_order.push(key);
        }
        group.push(node.id.clone());
        let row = by_row.entry(node.y).or_default();
        if row.is_empty() {
            row_order.push(node.y);
        }
        row.push((node.id.clone(), node.x));
    }
    coordinate_order.sort_by(|a, b| compare_code_units(a, b));
    for key in &coordinate_order {
        let ids = &by_coordinate[key];
        let certain: Vec<String> = ids.iter().filter(|id| !unjudged(graph, id)).cloned().collect();
        if ids.len() < 2 || certain.len() < 2 {
            continue;
        }
        let mut parts = key.split(',').map(|p| p.parse::<i64>().expect("a coordinate"));
        let (x, y) = (parts.next().expect("x"), parts.next().expect("y"));
        counts.duplicate_coordinates += certain.len() as i64 - 1;
        locators.duplicate_coordinates.push(DuplicateCoordinate { x, y, focus_ids: certain });
    }
    let mut sorted_rows = row_order.clone();
    sorted_rows.sort();
    for y in &sorted_rows {
        let row = by_row.get_mut(y).expect("a recorded row");
        row.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| compare_code_units(&left.0, &right.0)));
        for (index, left) in row.iter().enumerate() {
            for right in &row[index + 1..] {
                let distance = right.1 - left.1;
                if distance as f64 >= ORTHOGONAL_PLAQUE_WIDTH {
                    break;
                }
                if distance <= 0 {
                    continue;
                }
                if unjudged(graph, &left.0) || unjudged(graph, &right.0) {
                    continue;
                }
                counts.overlaps += 1;
                locators.overlaps.push(OverlapLocator { left_id: left.0.clone(), right_id: right.0.clone(), y: *y, distance });
            }
        }
    }
    // H2 a prerequisite that is not above its dependant.
    for edge in &graph.edges {
        let parent = graph.position[&edge.parent];
        let child = graph.position[&edge.child];
        if parent.1 < child.1 {
            continue;
        }
        if unjudged(graph, &edge.parent) || unjudged(graph, &edge.child) {
            continue;
        }
        counts.parent_not_above += 1;
        locators.parent_not_above.push(ParentNotAbove { parent_id: edge.parent.clone(), child_id: edge.child.clone() });
    }
    values.insert("H1".into(), counts.duplicate_coordinates as f64);
    values.insert("H2".into(), counts.parent_not_above as f64);
    values.insert("H3".into(), counts.overlaps as f64);

    // H4, H5 and S9 under the orthogonal connector model.
    let orthogonal = measure_orthogonal_connectors(graph);
    if let Some(note) = &orthogonal.not_evaluated {
        not_evaluated.push(note.clone());
    }
    counts.crossings = orthogonal.crossings.len() as i64;
    counts.stems_through_plaques = orthogonal.stems_through_plaques.len() as i64;
    counts.merged_bars = orthogonal.merged_bars.len() as i64;
    counts.bundle_edges = orthogonal.bundle_edge_count as i64;
    locators.bundles = orthogonal.bundles.clone();
    let ids = |index: usize| (orthogonal.connectors[index].parent.clone(), orthogonal.connectors[index].child.clone());
    locators.stems_through_plaques = limited(
        orthogonal
            .stems_through_plaques
            .iter()
            .map(|(edge_index, focus_id)| {
                let (parent_id, child_id) = ids(*edge_index);
                StemLocator { parent_id, child_id, focus_id: focus_id.clone() }
            })
            .collect(),
    );
    let pair_locator = |pair: &(usize, usize)| {
        let (first_parent_id, first_child_id) = ids(pair.0);
        let (second_parent_id, second_child_id) = ids(pair.1);
        PairLocator { first_parent_id, first_child_id, second_parent_id, second_child_id }
    };
    locators.crossings = limited(orthogonal.crossings.iter().map(pair_locator).collect());
    locators.merged_bars = limited(orthogonal.merged_bars.iter().map(pair_locator).collect());
    values.insert("H4".into(), per100(counts.stems_through_plaques));
    values.insert("H5".into(), per100(counts.crossings));
    values.insert("S9".into(), per100(counts.merged_bars));

    // S1 empty space, S2 side balance, S3 mass skew, S4 fill, S5 row-centroid wander.
    let empty = largest_empty_rectangle(graph, minimum_x, minimum_y, width, rows);
    values.insert("S1".into(), empty.fraction);
    locators.empty_rectangle = empty.region;
    let centre = (minimum_x + maximum_x) as f64 / 2.0;
    let left = xs.iter().filter(|&&x| (x as f64) < centre - 0.5).count();
    let right = xs.iter().filter(|&&x| (x as f64) > centre + 0.5).count();
    locators.sides = Sides { left, right, centre };
    values.insert("S2".into(), (left as f64 - right as f64).abs() / ((left + right).max(1) as f64));
    let sum_x: i64 = xs.iter().sum();
    values.insert("S3".into(), if width == 0 { 0.0 } else { (sum_x as f64 / node_count as f64 - centre).abs() / (width as f64 / 2.0) });
    values.insert("S4".into(), node_count as f64 / (((width / 2) + 1) * rows) as f64);
    let row_means: Vec<(i64, f64)> = row_order
        .iter()
        .map(|y| {
            let row = &by_row[y];
            (*y, row.iter().map(|(_, x)| *x).sum::<i64>() as f64 / row.len() as f64)
        })
        .collect();
    let mut lowest = row_means[0];
    let mut highest = row_means[0];
    for row in &row_means {
        if row.1 < lowest.1 {
            lowest = *row;
        }
        if row.1 > highest.1 {
            highest = *row;
        }
    }
    values.insert("S5".into(), if width == 0 { 0.0 } else { (highest.1 - lowest.1) / width as f64 });
    locators.row_centroids = Some(RowCentroids { minimum_row: lowest.0, maximum_row: highest.0, minimum_mean: lowest.1, maximum_mean: highest.1 });

    // S6 single-parent single-child links that jog sideways.
    for edge in &graph.edges {
        if graph.children.get(&edge.parent).map_or(0, Vec::len) != 1 {
            continue;
        }
        if graph.parents.get(&edge.child).map_or(0, Vec::len) != 1 {
            continue;
        }
        let dx = graph.position[&edge.child].0 - graph.position[&edge.parent].0;
        if dx == 0 {
            continue;
        }
        counts.detours += 1;
        locators.detours.push(DetourLocator { parent_id: edge.parent.clone(), child_id: edge.child.clone(), dx });
    }
    locators.detours = limited(std::mem::take(&mut locators.detours));
    values.insert("S6".into(), per100(counts.detours));

    // S8 fan-out cohorts off the parent's column, S11 cohorts spread over several rows, S7 interleaving.
    let mut cohorts: Vec<(String, Vec<String>)> = Vec::new();
    for node in &graph.nodes {
        let owned = owned_children(graph, &node.id);
        if owned.len() >= 2 {
            cohorts.push((node.id.clone(), owned));
        }
    }
    counts.cohorts = cohorts.len() as i64;
    let mut largest_offset = 0.0f64;
    let mut mixed_rows = 0;
    let mut off_centre: Vec<OffCenterCohort> = Vec::new();
    for (parent_id, child_ids) in &cohorts {
        let child_x: Vec<i64> = child_ids.iter().map(|id| graph.position[id].0).collect();
        let cohort_centre = (*child_x.iter().min().expect("cohort") + *child_x.iter().max().expect("cohort")) as f64 / 2.0;
        let offset = (cohort_centre - graph.position[parent_id].0 as f64).abs();
        largest_offset = largest_offset.max(offset);
        if offset >= 2.0 {
            off_centre.push(OffCenterCohort { parent_id: parent_id.clone(), child_ids: child_ids.clone(), offset, centre: cohort_centre });
        }
        let distinct_rows: HashSet<i64> = child_ids.iter().map(|id| graph.position[id].1).collect();
        if distinct_rows.len() > 1 {
            mixed_rows += 1;
            locators.mixed_row_cohorts.push(MixedRowCohort { parent_id: parent_id.clone(), child_ids: child_ids.clone() });
        }
    }
    off_centre
        .sort_by(|a, b| b.offset.partial_cmp(&a.offset).unwrap_or(std::cmp::Ordering::Equal).then_with(|| compare_code_units(&a.parent_id, &b.parent_id)));
    locators.off_center_cohorts = limited(off_centre);
    locators.mixed_row_cohorts = limited(std::mem::take(&mut locators.mixed_row_cohorts));
    values.insert("S8".into(), largest_offset);
    values.insert("S11".into(), if cohorts.is_empty() { 0.0 } else { mixed_rows as f64 / cohorts.len() as f64 });
    if node_count > INTERLEAVING_NODE_MAX {
        not_evaluated.push("Sibling-subtree interleaving (S7) is skipped for trees above 3000 focuses".into());
    } else {
        let mut pairs = 0;
        let mut interleaved = 0;
        let no_blocked: HashSet<String> = HashSet::new();
        for (parent_id, child_ids) in &cohorts {
            let reach: Vec<HashSet<String>> = child_ids
                .iter()
                .map(|id| {
                    let mut set = descendants(graph, id, &no_blocked, None);
                    set.insert(id.clone());
                    set
                })
                .collect();
            let mut reach_count: HashMap<&String, usize> = HashMap::new();
            for set in &reach {
                for id in set {
                    *reach_count.entry(id).or_insert(0) += 1;
                }
            }
            let row_ranges: Vec<HashMap<i64, (i64, i64)>> = reach
                .iter()
                .map(|set| {
                    let mut ranges: HashMap<i64, (i64, i64)> = HashMap::new();
                    for id in set {
                        if reach_count[id] != 1 {
                            continue;
                        }
                        let (x, y) = graph.position[id];
                        let range = ranges.entry(y).or_insert((i64::MAX, i64::MIN));
                        range.0 = range.0.min(x);
                        range.1 = range.1.max(x);
                    }
                    ranges
                })
                .collect();
            for (first, first_ranges) in row_ranges.iter().enumerate() {
                for (second, second_ranges) in row_ranges.iter().enumerate().skip(first + 1) {
                    pairs += 1;
                    let overlap = first_ranges.iter().any(|(y, a)| second_ranges.get(y).is_some_and(|b| a.1.min(b.1) - a.0.max(b.0) >= 0));
                    if overlap {
                        interleaved += 1;
                        locators.interleaved_pairs.push(InterleavedPair {
                            parent_id: parent_id.clone(),
                            first_child_id: child_ids[first].clone(),
                            second_child_id: child_ids[second].clone(),
                        });
                    }
                }
            }
        }
        locators.interleaved_pairs = limited(std::mem::take(&mut locators.interleaved_pairs));
        values.insert("S7".into(), if pairs == 0 { 0.0 } else { interleaved as f64 / pairs as f64 });
    }

    // S10 largest vertical gap between a focus and its lowest prerequisite.
    let mut slack_maximum = 0i64;
    let mut slack_children: Vec<SlackChild> = Vec::new();
    for node in &graph.nodes {
        let parents = graph.parents.get(&node.id).map(Vec::as_slice).unwrap_or(&[]);
        if parents.is_empty() {
            continue;
        }
        let slack = node.y - parents.iter().map(|p| graph.position[p].1).max().expect("parents") - 1;
        slack_maximum = slack_maximum.max(slack);
        if slack > 0 {
            slack_children.push(SlackChild { child_id: node.id.clone(), slack });
        }
    }
    slack_children.sort_by(|a, b| b.slack.cmp(&a.slack).then_with(|| compare_code_units(&a.child_id, &b.child_id)));
    locators.slack_children = limited(slack_children);
    values.insert("S10".into(), slack_maximum as f64);

    // D1 to D4 design proxies; they route a tree to review but never fail it.
    locators.longest_chain = longest_single_successor_chain(graph);
    values.insert("D1".into(), locators.longest_chain.len() as f64);
    counts.leaves = graph.nodes.iter().filter(|n| graph.children.get(&n.id).map_or(0, Vec::len) == 0).count() as i64;
    values.insert("D2".into(), counts.leaves as f64 / node_count as f64);
    let sets = exclusive_sets(graph);
    counts.exclusive_sets = sets.len() as i64;
    for members in &sets {
        let member_set: HashSet<String> = members.iter().cloned().collect();
        let last_row = members.iter().map(|id| graph.position[id].1).max().expect("members");
        let reaches: Vec<HashSet<String>> = members.iter().map(|id| descendants(graph, id, &member_set, Some(last_row + CONVERGENCE_ROW_WINDOW))).collect();
        let mut shared: Vec<&String> = reaches[0].iter().filter(|id| reaches.iter().all(|set| set.contains(*id))).collect();
        if shared.is_empty() {
            continue;
        }
        shared.sort_by(|a, b| graph.position[*a].1.cmp(&graph.position[*b].1).then_with(|| compare_code_units(a, b)));
        let first = shared[0];
        if graph.position[first].1 - last_row < CONVERGENCE_MINIMUM_ROWS {
            continue;
        }
        locators.converging_choices.push(ConvergingChoice {
            choice_ids: members.clone(),
            convergence_id: first.clone(),
            rows: graph.position[first].1 - last_row,
        });
    }
    locators.converging_choices = limited(std::mem::take(&mut locators.converging_choices));
    values.insert("D3".into(), locators.converging_choices.len() as f64);
    values.insert("D4".into(), rows as f64 / (width as f64 / 2.0).max(1.0));

    QualityMeasurement { node_count, edge_count, width, rows, values, counts, locators, not_evaluated }
}
