//! Ceilings shared by the focus services. Ported from `src/hoi4_agent_tools/focus/limits.ts`.

pub const FOCUS_GRAPH_MAX_DEPTH: usize = 256;
pub const FOCUS_GRAPH_MAX_NODES: usize = 10_000;
pub const FOCUS_GRAPH_MAX_EDGES: usize = 50_000;
pub const FOCUS_PAIR_COMPARISON_MAX: u64 = 2_000_000;
pub const FOCUS_LAYOUT_WORK_MAX: u64 = 8_000_000;
pub const FOCUS_LINT_WORK_MAX: u64 = 2_000_000;
pub const FOCUS_DIAGNOSTIC_MAX: usize = 2_000;
pub const FOCUS_CYCLE_SAMPLE_MAX: usize = 128;

/// The output scale a focus render accepts.
pub const FOCUS_RENDER_MIN_OUTPUT_SCALE: f64 = 0.25;
pub const FOCUS_RENDER_MAX_OUTPUT_SCALE: f64 = 1.0;
