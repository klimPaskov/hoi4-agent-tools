//! Shared condition evaluation and scenario model.
//!
//! Created by packet P7 because the probability and decision analyzers and the impact, mechanic
//! and scenario-test packets (P8) all evaluate the same trigger blocks against declared scenarios
//! (`src/hoi4_agent_tools/core/condition-evaluator.ts` and its neighbours). P8 owns this crate from
//! the day it merges; P7 ports only what the probability and decision analyzers use.

pub mod condition;
pub mod corpus;
pub mod definitions;
pub mod model;
pub mod pos;
pub mod rational;
pub mod scenario_state;
pub mod shared;
