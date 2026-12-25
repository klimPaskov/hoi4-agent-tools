//! One revision-pinned view of the sources: the TypeScript `ScanSnapshot` as the decision analyzer
//! uses it.
//!
//! New in the port. Bundles what the TypeScript passed as `snapshot` (revision, completeness,
//! files, index) with what it derived from it on each call (the decision inventory and the
//! evaluation definitions), built once. Adapted from no TypeScript file.

use std::collections::HashSet;

use hoi4_conditions::corpus::Corpus;
use hoi4_conditions::definitions::Definitions;

use crate::index;
use crate::inventory::{Inventory, SnapshotFacts, decision_source_inventory};
use crate::refusal::Refusal;

pub struct Snapshot<'a> {
    pub revision: String,
    pub complete: bool,
    pub skipped_source_count: u64,
    pub inventory: Inventory<'a>,
    pub definitions: Definitions<'a>,
    /// `scripted_effect` ids a `find` would answer.
    pub scripted_effects: HashSet<String>,
}

impl<'a> Snapshot<'a> {
    /// Indexes the decision sources of the corpus and builds the evaluation definitions. A file the
    /// corpus cannot read, or finds changed since the scan, is refused.
    pub fn build<'t: 'a>(facts: &SnapshotFacts<'_>, corpus: &'a Corpus<'t>) -> Result<Snapshot<'a>, Refusal> {
        let decision_index = index::build(corpus).map_err(|message| Refusal::new("DECISION_SOURCE_UNREADABLE", message))?;
        let inventory = decision_source_inventory(facts, corpus, &decision_index);
        Ok(Snapshot {
            revision: facts.revision.to_string(),
            complete: facts.complete,
            skipped_source_count: facts.skipped_source_count,
            inventory,
            definitions: Definitions::build(corpus),
            scripted_effects: decision_index.scripted_effects,
        })
    }
}
