//! The edit behind `hoi4.oob_write`: add, replace or remove one division template, division, fleet
//! or air-wing block of a `history/units/*.txt` file and nothing else (packet T2).
//!
//! New in the parallel port; adapted from no TypeScript file. The input is typed: the writer renders
//! the blocks itself, so the checks against the mod's sub-units, equipment, provinces and states
//! and the derived template width are possible. A construct the types cannot say is refused, not
//! guessed. Every byte outside the touched block, its neighbours' comments, the newline style and
//! the encoding come back as they were read.

mod check;
mod plan;
mod render;
pub mod wire;

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::source::Replacement;

pub use plan::{plan_new_oob_file, plan_oob_write};
pub use wire::plan_wire_oob;

pub use crate::idea::Operation;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    DivisionTemplate,
    Division,
    Fleet,
    AirWings,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::DivisionTemplate => "division_template",
            Self::Division => "division",
            Self::Fleet => "fleet",
            Self::AirWings => "air_wings",
        }
    }
}

/// One regiment or support company of a template, at its grid slot.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Slot {
    pub unit: String,
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateInput {
    pub name: String,
    pub division_names_group: Option<String>,
    #[serde(default)]
    pub regiments: Vec<Slot>,
    #[serde(default)]
    pub support: Vec<Slot>,
}

/// An equipment line `<equipment> = { owner = TAG amount = N }`: a division's forced variant, a
/// ship's hull or an air wing's airframes.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EquipmentInput {
    pub equipment: String,
    pub owner: String,
    pub amount: u32,
    pub version_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DivisionInput {
    pub template: String,
    pub location: u32,
    pub name_order: Option<u32>,
    pub start_experience_factor: Option<f64>,
    pub start_equipment_factor: Option<f64>,
    #[serde(default)]
    pub force_equipment_variants: Vec<EquipmentInput>,
}

/// Finds one division for replace and remove: the template and province, and the name order when
/// several divisions share both.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DivisionSelect {
    pub template: String,
    pub location: u32,
    pub name_order: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShipInput {
    pub name: String,
    pub definition: String,
    #[serde(default)]
    pub equipment: Vec<EquipmentInput>,
    #[serde(default)]
    pub pride_of_the_fleet: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskForceInput {
    pub name: String,
    pub location: u32,
    #[serde(default)]
    pub ships: Vec<ShipInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FleetInput {
    pub name: String,
    pub naval_base: u32,
    #[serde(default)]
    pub task_forces: Vec<TaskForceInput>,
}

/// The air wings of one state (its id) or one carrier (the ship's name).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AirWingsInput {
    pub location: String,
    #[serde(default)]
    pub equipment: Vec<EquipmentInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OobWriteInput {
    pub operation: Operation,
    pub kind: Kind,
    /// replace and remove of a template, fleet or air wing: the template name, fleet name or
    /// state/carrier key. Defaults to the name or location of the block given.
    pub target: Option<String>,
    /// replace and remove of a division.
    pub select: Option<DivisionSelect>,
    pub template: Option<TemplateInput>,
    pub division: Option<DivisionInput>,
    pub fleet: Option<FleetInput>,
    pub air_wings: Option<AirWingsInput>,
}

/// What the mod and the game define, for the ids the input names. The adapter builds it from the
/// index; the writer judges. A set that is `None` is not checked.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubUnitFact {
    pub combat_width: Option<f64>,
    #[serde(default)]
    pub support: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvinceFact {
    /// `land`, `sea` or `lake`, as `map/definition.csv` has it.
    pub kind: String,
    #[serde(default)]
    pub coastal: bool,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Grid {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Facts {
    pub sub_units: Option<BTreeMap<String, SubUnitFact>>,
    pub equipment: Option<BTreeSet<String>>,
    pub air_equipment: Option<BTreeSet<String>>,
    pub provinces: Option<BTreeMap<String, ProvinceFact>>,
    pub states: Option<BTreeSet<String>>,
    /// Templates the country defines in its other oob files.
    pub templates: Option<BTreeSet<String>>,
    pub division_names_groups: Option<BTreeSet<String>>,
    /// Other files of the country that use the template being removed.
    #[serde(default)]
    pub template_users: Vec<String>,
    pub grid_regiments: Option<Grid>,
    pub grid_support: Option<Grid>,
}

/// The derived data of a template: its size and combat width from the sub-unit definitions.
#[derive(Clone, Debug, PartialEq)]
pub struct TemplateWidth {
    pub regiments: usize,
    pub support: usize,
    pub combat_width: f64,
    pub columns: usize,
}

/// The plan of one oob edit. The file after the edit is `bytes`.
#[derive(Debug)]
pub struct OobPlan {
    pub operation: Operation,
    pub kind: Kind,
    pub id: String,
    pub path: String,
    pub bytes: Vec<u8>,
    pub edit: Replacement,
    pub untouched_definitions: usize,
    pub template: Option<TemplateWidth>,
    pub warnings: Warnings,
}

impl OobPlan {
    pub fn to_json(&self) -> Json {
        json!({
            "operation": self.operation.name(),
            "kind": self.kind.name(),
            "id": self.id,
            "path": self.path,
            "edit": self.edit.to_json(),
            "untouchedDefinitions": self.untouched_definitions,
            "template": self.template.as_ref().map(|t| json!({
                "regiments": t.regiments, "support": t.support, "combatWidth": t.combat_width, "columns": t.columns,
            })),
            "warnings": self.warnings.iter().map(|(code, message)| json!({ "code": code, "message": message })).collect::<Vec<_>>(),
        })
    }
}

/// A code and a message for each warning of a plan.
pub type Warnings = Vec<(String, String)>;

#[cfg(test)]
mod tests;
