//! Scripted GUI layout model, renderer and gui_rewrite (packet at5-gui).
//!
//! Ported bottom-up from `src/hoi4_agent_tools/gui/`. Each adapted file names its source in its
//! header and in this crate's `PROVENANCE.md`. Only this crate's packet edits `crates/gui/`.

pub mod animation_manifest;
pub mod bmfont;
pub mod budget;
pub mod engine_keys;
pub mod error;
pub mod font_catalog;
pub mod inspection_artifact;
pub mod jsfmt;
pub mod limits;
pub mod native_state;
pub mod ops;
pub mod raster;
pub mod renderer;
pub mod scenario;
pub mod shader;
pub mod source_graph;
pub mod svg;
pub mod tooltext;
pub mod types;

pub use error::GuiError;
pub use renderer::{DEFAULT_VARIANTS, compare_gui_images, render_gui_scene};
pub use types::*;

use hoi4_core::ops::Registry;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    ops::register(registry);
}
