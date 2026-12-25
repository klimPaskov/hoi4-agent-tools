//! Pixel-space geometry shared by the renderer and the layout constraint solver.
//!
//! Ported from `src/hoi4_agent_tools/focus/geometry.ts`. Coordinates stay ordinary focus-grid
//! units; a connector is the deterministic cubic the SVG review artifacts draw.

pub const FOCUS_HORIZONTAL_GRID_PIXELS: f64 = 176.0;
pub const FOCUS_VERTICAL_GRID_PIXELS: f64 = 116.0;
pub const FOCUS_NODE_WIDTH_PIXELS: f64 = 144.0;
pub const FOCUS_NODE_HEIGHT_PIXELS: f64 = 76.0;
pub const FOCUS_CONNECTOR_FLATTEN_SEGMENTS: usize = 24;

const GEOMETRY_EPSILON: f64 = 1e-7;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusRectangle {
    pub minimum_x: f64,
    pub minimum_y: f64,
    pub maximum_x: f64,
    pub maximum_y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusConnectorCurve {
    pub start: FocusPoint,
    pub first_control: FocusPoint,
    pub second_control: FocusPoint,
    pub end: FocusPoint,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusGeometry {
    pub horizontal_spacing: f64,
    pub vertical_spacing: f64,
    pub node_width: f64,
    pub node_height: f64,
    pub origin_x: f64,
    pub origin_y: f64,
}

impl Default for FocusGeometry {
    fn default() -> Self {
        Self {
            horizontal_spacing: FOCUS_HORIZONTAL_GRID_PIXELS,
            vertical_spacing: FOCUS_VERTICAL_GRID_PIXELS,
            node_width: FOCUS_NODE_WIDTH_PIXELS,
            node_height: FOCUS_NODE_HEIGHT_PIXELS,
            origin_x: 0.0,
            origin_y: 0.0,
        }
    }
}

pub fn focus_nodes_visibly_overlap(left: (i64, i64), right: (i64, i64)) -> bool {
    ((left.0 - right.0).abs() as f64) * FOCUS_HORIZONTAL_GRID_PIXELS < FOCUS_NODE_WIDTH_PIXELS
        && ((left.1 - right.1).abs() as f64) * FOCUS_VERTICAL_GRID_PIXELS < FOCUS_NODE_HEIGHT_PIXELS
}

pub fn focus_node_rectangle(node: (i64, i64), geometry: &FocusGeometry) -> FocusRectangle {
    let minimum_x = geometry.origin_x + node.0 as f64 * geometry.horizontal_spacing;
    let minimum_y = geometry.origin_y + node.1 as f64 * geometry.vertical_spacing;
    FocusRectangle { minimum_x, minimum_y, maximum_x: minimum_x + geometry.node_width, maximum_y: minimum_y + geometry.node_height }
}

/// The exact cubic rendered for a prerequisite connector.
pub fn focus_connector_curve(parent: (i64, i64), child: (i64, i64), geometry: &FocusGeometry) -> FocusConnectorCurve {
    let parent_rectangle = focus_node_rectangle(parent, geometry);
    let child_rectangle = focus_node_rectangle(child, geometry);
    let start = FocusPoint { x: (parent_rectangle.minimum_x + parent_rectangle.maximum_x) / 2.0, y: parent_rectangle.maximum_y };
    let end = FocusPoint { x: (child_rectangle.minimum_x + child_rectangle.maximum_x) / 2.0, y: child_rectangle.minimum_y };
    let middle_y = (start.y + end.y) / 2.0;
    FocusConnectorCurve {
        start,
        first_control: FocusPoint { x: start.x, y: middle_y },
        second_control: FocusPoint { x: end.x, y: middle_y },
        end,
    }
}

/// JavaScript's number-to-string for the values a curve holds: integers print without a fraction.
pub fn js_number(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e21 {
        return format!("{}", value as i64);
    }
    format!("{value}")
}

/// Serialize the shared connector primitive without renderer-only rounding.
pub fn focus_connector_svg_path(curve: &FocusConnectorCurve) -> String {
    format!(
        "M {} {} C {} {}, {} {}, {} {}",
        js_number(curve.start.x),
        js_number(curve.start.y),
        js_number(curve.first_control.x),
        js_number(curve.first_control.y),
        js_number(curve.second_control.x),
        js_number(curve.second_control.y),
        js_number(curve.end.x),
        js_number(curve.end.y)
    )
}

fn cubic_coordinate(start: f64, first_control: f64, second_control: f64, end: f64, progress: f64) -> f64 {
    let remaining = 1.0 - progress;
    remaining * remaining * remaining * start
        + 3.0 * remaining * remaining * progress * first_control
        + 3.0 * remaining * progress * progress * second_control
        + progress * progress * progress * end
}

/// Fixed-size flattening keeps intersection work deterministic and bounded.
pub fn flatten_focus_connector_curve(curve: &FocusConnectorCurve) -> Vec<FocusPoint> {
    (0..=FOCUS_CONNECTOR_FLATTEN_SEGMENTS)
        .map(|index| {
            let progress = index as f64 / FOCUS_CONNECTOR_FLATTEN_SEGMENTS as f64;
            FocusPoint {
                x: cubic_coordinate(curve.start.x, curve.first_control.x, curve.second_control.x, curve.end.x, progress),
                y: cubic_coordinate(curve.start.y, curve.first_control.y, curve.second_control.y, curve.end.y, progress),
            }
        })
        .collect()
}

fn point_bounds(points: &[FocusPoint]) -> FocusRectangle {
    let mut bounds = FocusRectangle { minimum_x: f64::INFINITY, minimum_y: f64::INFINITY, maximum_x: f64::NEG_INFINITY, maximum_y: f64::NEG_INFINITY };
    for point in points {
        bounds.minimum_x = bounds.minimum_x.min(point.x);
        bounds.minimum_y = bounds.minimum_y.min(point.y);
        bounds.maximum_x = bounds.maximum_x.max(point.x);
        bounds.maximum_y = bounds.maximum_y.max(point.y);
    }
    bounds
}

fn rectangles_overlap(left: &FocusRectangle, right: &FocusRectangle) -> bool {
    !(left.maximum_x < right.minimum_x - GEOMETRY_EPSILON
        || right.maximum_x < left.minimum_x - GEOMETRY_EPSILON
        || left.maximum_y < right.minimum_y - GEOMETRY_EPSILON
        || right.maximum_y < left.minimum_y - GEOMETRY_EPSILON)
}

fn sign(value: f64) -> i32 {
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

fn orientation(first: FocusPoint, second: FocusPoint, third: FocusPoint) -> i32 {
    let cross = (second.x - first.x) * (third.y - first.y) - (second.y - first.y) * (third.x - first.x);
    if cross.abs() <= GEOMETRY_EPSILON { 0 } else { sign(cross) }
}

fn point_on_segment(point: FocusPoint, start: FocusPoint, end: FocusPoint) -> bool {
    orientation(start, end, point) == 0
        && point.x >= start.x.min(end.x) - GEOMETRY_EPSILON
        && point.x <= start.x.max(end.x) + GEOMETRY_EPSILON
        && point.y >= start.y.min(end.y) - GEOMETRY_EPSILON
        && point.y <= start.y.max(end.y) + GEOMETRY_EPSILON
}

fn segments_intersect(first_start: FocusPoint, first_end: FocusPoint, second_start: FocusPoint, second_end: FocusPoint) -> bool {
    let first_box = FocusRectangle {
        minimum_x: first_start.x.min(first_end.x),
        minimum_y: first_start.y.min(first_end.y),
        maximum_x: first_start.x.max(first_end.x),
        maximum_y: first_start.y.max(first_end.y),
    };
    let second_box = FocusRectangle {
        minimum_x: second_start.x.min(second_end.x),
        minimum_y: second_start.y.min(second_end.y),
        maximum_x: second_start.x.max(second_end.x),
        maximum_y: second_start.y.max(second_end.y),
    };
    if !rectangles_overlap(&first_box, &second_box) {
        return false;
    }
    let first_start_orientation = orientation(first_start, first_end, second_start);
    let first_end_orientation = orientation(first_start, first_end, second_end);
    let second_start_orientation = orientation(second_start, second_end, first_start);
    let second_end_orientation = orientation(second_start, second_end, first_end);
    if first_start_orientation * first_end_orientation < 0 && second_start_orientation * second_end_orientation < 0 {
        return true;
    }
    (first_start_orientation == 0 && point_on_segment(second_start, first_start, first_end))
        || (first_end_orientation == 0 && point_on_segment(second_end, first_start, first_end))
        || (second_start_orientation == 0 && point_on_segment(first_start, second_start, second_end))
        || (second_end_orientation == 0 && point_on_segment(first_end, second_start, second_end))
}

struct PolylineSegment {
    start: FocusPoint,
    end: FocusPoint,
    minimum_y: f64,
    maximum_y: f64,
}

fn polyline_segments(points: &[FocusPoint]) -> Vec<PolylineSegment> {
    let mut segments: Vec<PolylineSegment> = points
        .windows(2)
        .map(|pair| PolylineSegment { start: pair[0], end: pair[1], minimum_y: pair[0].y.min(pair[1].y), maximum_y: pair[0].y.max(pair[1].y) })
        .collect();
    // The comparator is `a.minY - b.minY || a.maxY - b.maxY || a.start.x - b.start.x || a.end.x - b.end.x`.
    segments.sort_by(|left, right| {
        let order = |a: f64, b: f64| a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal);
        order(left.minimum_y, right.minimum_y)
            .then_with(|| order(left.maximum_y, right.maximum_y))
            .then_with(|| order(left.start.x, right.start.x))
            .then_with(|| order(left.end.x, right.end.x))
    });
    segments
}

pub fn focus_connector_polylines_intersect(first_points: &[FocusPoint], second_points: &[FocusPoint]) -> bool {
    if !rectangles_overlap(&point_bounds(first_points), &point_bounds(second_points)) {
        return false;
    }
    let first_segments = polyline_segments(first_points);
    let second_segments = polyline_segments(second_points);
    let mut second_start_index = 0;
    for first in &first_segments {
        while second_start_index < second_segments.len() && second_segments[second_start_index].maximum_y < first.minimum_y - GEOMETRY_EPSILON {
            second_start_index += 1;
        }
        for second in &second_segments[second_start_index..] {
            if second.minimum_y > first.maximum_y + GEOMETRY_EPSILON {
                break;
            }
            if segments_intersect(first.start, first.end, second.start, second.end) {
                return true;
            }
        }
    }
    false
}

pub fn focus_connector_curves_intersect(first: &FocusConnectorCurve, second: &FocusConnectorCurve) -> bool {
    focus_connector_polylines_intersect(&flatten_focus_connector_curve(first), &flatten_focus_connector_curve(second))
}

pub fn focus_connectors_visibly_intersect(
    first_parent: (i64, i64),
    first_child: (i64, i64),
    second_parent: (i64, i64),
    second_child: (i64, i64),
    geometry: &FocusGeometry,
) -> bool {
    focus_connector_curves_intersect(&focus_connector_curve(first_parent, first_child, geometry), &focus_connector_curve(second_parent, second_child, geometry))
}

fn point_inside_rectangle(point: FocusPoint, rectangle: &FocusRectangle) -> bool {
    point.x >= rectangle.minimum_x - GEOMETRY_EPSILON
        && point.x <= rectangle.maximum_x + GEOMETRY_EPSILON
        && point.y >= rectangle.minimum_y - GEOMETRY_EPSILON
        && point.y <= rectangle.maximum_y + GEOMETRY_EPSILON
}

pub fn focus_connector_polyline_intersects_rectangle(points: &[FocusPoint], rectangle: &FocusRectangle) -> bool {
    if !rectangles_overlap(&point_bounds(points), rectangle) {
        return false;
    }
    let top_left = FocusPoint { x: rectangle.minimum_x, y: rectangle.minimum_y };
    let top_right = FocusPoint { x: rectangle.maximum_x, y: rectangle.minimum_y };
    let bottom_right = FocusPoint { x: rectangle.maximum_x, y: rectangle.maximum_y };
    let bottom_left = FocusPoint { x: rectangle.minimum_x, y: rectangle.maximum_y };
    let sides = [(top_left, top_right), (top_right, bottom_right), (bottom_right, bottom_left), (bottom_left, top_left)];
    for pair in points.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if point_inside_rectangle(start, rectangle) || point_inside_rectangle(end, rectangle) {
            return true;
        }
        if sides.iter().any(|(side_start, side_end)| segments_intersect(start, end, *side_start, *side_end)) {
            return true;
        }
    }
    false
}

pub fn focus_connector_curve_intersects_rectangle(curve: &FocusConnectorCurve, rectangle: &FocusRectangle) -> bool {
    focus_connector_polyline_intersects_rectangle(&flatten_focus_connector_curve(curve), rectangle)
}

pub fn focus_connector_intersects_node(parent: (i64, i64), child: (i64, i64), node: (i64, i64), geometry: &FocusGeometry) -> bool {
    focus_connector_curve_intersects_rectangle(&focus_connector_curve(parent, child, geometry), &focus_node_rectangle(node, geometry))
}

pub fn focus_node_origin(node: (i64, i64), minimum_x: i64, minimum_y: i64, padding: f64, horizontal_spacing: f64, vertical_spacing: f64) -> FocusPoint {
    FocusPoint { x: padding + (node.0 - minimum_x) as f64 * horizontal_spacing, y: padding + (node.1 - minimum_y) as f64 * vertical_spacing }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connector_is_the_shared_cubic() {
        let curve = focus_connector_curve((0, 0), (0, 2), &FocusGeometry::default());
        assert_eq!(focus_connector_svg_path(&curve), "M 72 76 C 72 154, 72 154, 72 232");
    }

    #[test]
    fn nodes_overlap_only_inside_one_plaque() {
        assert!(focus_nodes_visibly_overlap((0, 0), (0, 0)));
        assert!(!focus_nodes_visibly_overlap((0, 0), (1, 0)));
        assert!(!focus_nodes_visibly_overlap((0, 0), (0, 1)));
    }

    #[test]
    fn crossing_connectors_and_a_connector_through_a_node_are_found() {
        let geometry = FocusGeometry::default();
        assert!(focus_connectors_visibly_intersect((0, 0), (2, 2), (2, 0), (0, 2), &geometry));
        assert!(!focus_connectors_visibly_intersect((0, 0), (0, 2), (3, 0), (3, 2), &geometry));
        assert!(focus_connector_intersects_node((0, 0), (0, 3), (0, 1), &geometry));
        assert!(!focus_connector_intersects_node((0, 0), (0, 3), (2, 1), &geometry));
    }
}
