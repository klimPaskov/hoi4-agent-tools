//! Reference search ranking and the reference tools (packet P14).
//!
//! `hoi4.compat_check` is in [`compat`]. The rest of the reference tools are still to be ported
//! from `src/hoi4_agent_tools/reference/`; each adapted file names its source in its header and in
//! this crate's `PROVENANCE.md`.

use hoi4_core::ops::Registry;

mod compat;

/// Adds this crate's engine operations to the registry `hoi4-engine serve` dispatches through.
pub fn register(registry: &mut Registry) {
    compat::register(registry);
}
