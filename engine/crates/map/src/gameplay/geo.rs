//! The geography and province inputs the gameplay layer reads: the resolved model of
//! [`crate::relief::geography`] and the province graph of [`crate::relief::provinces`], under the
//! names of the TypeScript `gameplay/` modules.

pub use crate::relief::geography::{ResolvedPlace, ResolvedRoad, ResolvedSite, ResolvedStrait, ResolvedStraitEnd, StraitRule};
pub use crate::relief::provinces::WorldProvinces;

/// The model the gameplay layer reads.
pub type GameplayGeography = crate::relief::geography::ResolvedGeography;

/// `StraitRule` as the model and `adjacency_rules.txt` write it.
pub fn strait_rule_name(rule: StraitRule) -> &'static str {
    match rule {
        StraitRule::Open => "open",
        StraitRule::ArmyClosed => "army-closed",
        StraitRule::NavyClosed => "navy-closed",
    }
}
