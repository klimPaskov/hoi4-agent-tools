//! The checks of an oob write: the shape of the input, then what the mod and the game define.

use std::collections::BTreeSet;

use serde_json::json;

use super::{
    AirWingsInput, DivisionInput, EquipmentInput, Facts, FleetInput, Grid, Kind, OobWriteInput, Operation, Slot, TemplateInput, TemplateWidth, Warnings,
};
use crate::idea::id_is_valid;
use crate::source::{WriteResult, fail};

fn tag_is_valid(tag: &str) -> bool {
    tag.len() == 3 && tag.bytes().next().is_some_and(|b| b.is_ascii_uppercase()) && tag.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn name_is_valid(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(|c| c == '"' || c == '\\' || c.is_control())
}

fn name_check(what: &str, name: &str) -> WriteResult<()> {
    if name_is_valid(name) {
        return Ok(());
    }
    fail(
        "OOB_WRITE_NAME_INVALID",
        format!("{what} {} must be 1 to 128 characters without quotes, backslashes or line breaks", json!(name)),
        json!({ "name": name }),
    )
}

fn id_check(what: &str, id: &str) -> WriteResult<()> {
    if id_is_valid(id) {
        return Ok(());
    }
    fail("OOB_WRITE_ID_INVALID", format!("{} is not a valid {what}", json!(id)), json!({ "id": id }))
}

fn equipment_shape(entries: &[EquipmentInput], what: &str) -> WriteResult<()> {
    for entry in entries {
        id_check("equipment id", &entry.equipment)?;
        if !tag_is_valid(&entry.owner) {
            return fail(
                "OOB_WRITE_OWNER_INVALID",
                format!("{} is not a country tag (three capital letters or digits)", json!(entry.owner)),
                json!({ "owner": entry.owner, "in": what }),
            );
        }
        if entry.amount == 0 {
            return fail(
                "OOB_WRITE_AMOUNT_INVALID",
                format!("The amount of {} in {what} must be a positive whole number", entry.equipment),
                json!({ "equipment": entry.equipment }),
            );
        }
        if let Some(version) = &entry.version_name {
            name_check("The version name", version)?;
        }
    }
    Ok(())
}

fn factor_check(name: &str, value: Option<f64>) -> WriteResult<()> {
    match value {
        Some(v) if !(0.0..=1.0).contains(&v) || v.is_nan() => {
            fail("OOB_WRITE_FACTOR_INVALID", format!("{name} must be between 0 and 1, not {v}"), json!({ "field": name, "value": v }))
        }
        _ => Ok(()),
    }
}

fn template_shape(template: &TemplateInput) -> WriteResult<()> {
    name_check("The template name", &template.name)?;
    if let Some(group) = &template.division_names_group {
        id_check("division names group", group)?;
    }
    if template.regiments.is_empty() {
        return fail("OOB_WRITE_TEMPLATE_EMPTY", "A division template needs at least one regiment", json!({ "template": template.name }));
    }
    for slot in template.regiments.iter().chain(&template.support) {
        id_check("sub-unit id", &slot.unit)?;
    }
    Ok(())
}

fn fleet_shape(fleet: &FleetInput) -> WriteResult<()> {
    name_check("The fleet name", &fleet.name)?;
    for task_force in &fleet.task_forces {
        name_check("The task force name", &task_force.name)?;
        for ship in &task_force.ships {
            name_check("The ship name", &ship.name)?;
            id_check("ship definition", &ship.definition)?;
            equipment_shape(&ship.equipment, &format!("ship {}", ship.name))?;
        }
    }
    Ok(())
}

fn air_wings_shape(wings: &AirWingsInput) -> WriteResult<()> {
    let numeric = !wings.location.is_empty() && wings.location.bytes().all(|b| b.is_ascii_digit());
    if !numeric {
        name_check("The carrier name", &wings.location)?;
        if !id_is_valid(&wings.location) {
            return fail(
                "OOB_WRITE_ID_INVALID",
                format!("{} is neither a state id nor a carrier ship name written as one word", json!(wings.location)),
                json!({ "location": wings.location }),
            );
        }
    }
    if wings.equipment.is_empty() {
        return fail("OOB_WRITE_AIR_WINGS_EMPTY", "Air wings need at least one equipment entry", json!({ "location": wings.location }));
    }
    equipment_shape(&wings.equipment, &format!("air wings of {}", wings.location))
}

/// What the input must carry for its kind and operation, and no more.
pub(super) fn input_shape(input: &OobWriteInput) -> WriteResult<()> {
    let given = [
        (Kind::DivisionTemplate, input.template.is_some()),
        (Kind::Division, input.division.is_some()),
        (Kind::Fleet, input.fleet.is_some()),
        (Kind::AirWings, input.air_wings.is_some()),
    ];
    if given.iter().any(|(kind, present)| *present && *kind != input.kind) {
        return fail("OOB_WRITE_INPUT_INVALID", format!("The input carries a block that is not a {}", input.kind.name()), json!({ "kind": input.kind.name() }));
    }
    let own = given.iter().any(|(kind, present)| *present && *kind == input.kind);
    if input.operation == Operation::Remove {
        if own {
            return fail("OOB_WRITE_INPUT_INVALID", "remove takes no block, only target (or select for a division)", json!({}));
        }
    } else if !own {
        return fail(
            "OOB_WRITE_INPUT_INVALID",
            format!("{} needs the {} block", input.operation.name(), input.kind.name()),
            json!({ "kind": input.kind.name() }),
        );
    }
    if input.kind == Kind::Division {
        if input.target.is_some() {
            return fail("OOB_WRITE_INPUT_INVALID", "A division is found with select, not target", json!({}));
        }
        if input.operation != Operation::Add && input.select.is_none() {
            return fail(
                "OOB_WRITE_SELECTOR_REQUIRED",
                "replace and remove of a division need select: its template, province and, if needed, name order",
                json!({}),
            );
        }
    } else if input.select.is_some() {
        return fail("OOB_WRITE_INPUT_INVALID", "select is for divisions only", json!({}));
    }
    if let Some(template) = &input.template {
        template_shape(template)?;
    }
    if let Some(division) = &input.division {
        id_check_name(&division.template)?;
        factor_check("startExperienceFactor", division.start_experience_factor)?;
        factor_check("startEquipmentFactor", division.start_equipment_factor)?;
        equipment_shape(&division.force_equipment_variants, "forceEquipmentVariants")?;
    }
    if let Some(fleet) = &input.fleet {
        fleet_shape(fleet)?;
    }
    if let Some(wings) = &input.air_wings {
        air_wings_shape(wings)?;
    }
    Ok(())
}

fn id_check_name(template: &str) -> WriteResult<()> {
    name_check("The template name", template)
}

/// The name that finds a template, fleet or air wing: `target`, or the block's own name.
pub(super) fn target_of(input: &OobWriteInput) -> WriteResult<String> {
    let own = match input.kind {
        Kind::DivisionTemplate => input.template.as_ref().map(|t| t.name.clone()),
        Kind::Fleet => input.fleet.as_ref().map(|f| f.name.clone()),
        Kind::AirWings => input.air_wings.as_ref().map(|w| w.location.clone()),
        Kind::Division => None,
    };
    match (&input.target, own) {
        (Some(target), Some(own)) if *target != own => fail(
            "OOB_WRITE_INPUT_INVALID",
            format!("target {} differs from the block's own {}; renaming is not supported", json!(target), json!(own)),
            json!({ "target": target, "name": own }),
        ),
        (Some(target), _) => Ok(target.clone()),
        (None, Some(own)) => Ok(own),
        (None, None) => fail("OOB_WRITE_INPUT_INVALID", format!("remove of a {} needs target", input.kind.name()), json!({})),
    }
}

fn province_check(facts: &Facts, id: u32, role: &str, allowed: impl Fn(&super::ProvinceFact) -> bool, not_code: &str, need: &str) -> WriteResult<()> {
    let Some(provinces) = &facts.provinces else { return Ok(()) };
    match provinces.get(&id.to_string()) {
        None => {
            fail("OOB_WRITE_PROVINCE_UNKNOWN", format!("Province {id} ({role}) is not defined in map/definition.csv"), json!({ "province": id, "role": role }))
        }
        Some(fact) if !allowed(fact) => fail(
            not_code,
            format!("Province {id} ({role}) is {}, but must be {need}", fact.kind),
            json!({ "province": id, "role": role, "kind": fact.kind, "coastal": fact.coastal }),
        ),
        Some(_) => Ok(()),
    }
}

fn equipment_known(facts: &Facts, entries: &[EquipmentInput], air: bool) -> WriteResult<()> {
    let known = if air { facts.air_equipment.as_ref().or(facts.equipment.as_ref()) } else { facts.equipment.as_ref() };
    let Some(known) = known else { return Ok(()) };
    for entry in entries {
        if !known.contains(&entry.equipment) {
            return fail(
                "OOB_WRITE_EQUIPMENT_UNKNOWN",
                format!("{} is not {} equipment of the mod or the game", entry.equipment, if air { "an air" } else { "a" }),
                json!({ "equipment": entry.equipment, "air": air }),
            );
        }
    }
    Ok(())
}

fn grid_check(slots: &[Slot], grid: Option<Grid>, section: &str) -> WriteResult<()> {
    let grid = grid.unwrap_or(if section == "support" { Grid { x: 1, y: 5 } } else { Grid { x: 5, y: 5 } });
    let mut seen = BTreeSet::new();
    for slot in slots {
        if slot.x >= grid.x || slot.y >= grid.y {
            return fail(
                "OOB_WRITE_SLOT_INVALID",
                format!(
                    "{} sits at x = {}, y = {}, outside the {section} grid (x 0 to {}, y 0 to {})",
                    slot.unit,
                    slot.x,
                    slot.y,
                    grid.x.saturating_sub(1),
                    grid.y.saturating_sub(1)
                ),
                json!({ "unit": slot.unit, "x": slot.x, "y": slot.y, "section": section }),
            );
        }
        if !seen.insert((slot.x, slot.y)) {
            return fail(
                "OOB_WRITE_SLOT_INVALID",
                format!("Two units of {section} sit at x = {}, y = {}", slot.x, slot.y),
                json!({ "x": slot.x, "y": slot.y, "section": section }),
            );
        }
    }
    Ok(())
}

fn template_facts(template: &TemplateInput, facts: &Facts, warnings: &mut Vec<(String, String)>) -> WriteResult<TemplateWidth> {
    grid_check(&template.regiments, facts.grid_regiments, "regiments")?;
    grid_check(&template.support, facts.grid_support, "support")?;
    let mut width = 0.0;
    if let Some(sub_units) = &facts.sub_units {
        for (slot, support) in template.regiments.iter().map(|s| (s, false)).chain(template.support.iter().map(|s| (s, true))) {
            let Some(fact) = sub_units.get(&slot.unit) else {
                return fail("OOB_WRITE_SUB_UNIT_UNKNOWN", format!("{} is not a sub-unit of the mod or the game", slot.unit), json!({ "unit": slot.unit }));
            };
            if fact.support != support {
                return fail(
                    "OOB_WRITE_SUB_UNIT_SECTION",
                    format!(
                        "{} is {} and cannot go in {}",
                        slot.unit,
                        if fact.support { "a support company" } else { "a regiment type" },
                        if support { "support" } else { "regiments" }
                    ),
                    json!({ "unit": slot.unit, "support": fact.support }),
                );
            }
            if !support {
                width += fact.combat_width.unwrap_or(0.0);
            }
        }
    }
    if let (Some(group), Some(groups)) = (&template.division_names_group, &facts.division_names_groups)
        && !groups.contains(group)
    {
        warnings.push((
            "OOB_WRITE_NAMES_GROUP_UNKNOWN".into(),
            format!("The division names group {group} is not defined, so the division is named by the game's fallback"),
        ));
    }
    let columns = template.regiments.iter().chain(&template.support).map(|s| s.x).collect::<BTreeSet<_>>().len();
    Ok(TemplateWidth { regiments: template.regiments.len(), support: template.support.len(), combat_width: width, columns })
}

fn division_facts(division: &DivisionInput, facts: &Facts, templates: &BTreeSet<String>) -> WriteResult<()> {
    province_check(facts, division.location, "division location", |p| p.kind == "land", "OOB_WRITE_PROVINCE_NOT_LAND", "a land province")?;
    if !templates.contains(&division.template) {
        return fail(
            "OOB_WRITE_TEMPLATE_UNKNOWN",
            format!("The division template {} is defined neither in this file nor in the country's other oob files", division.template),
            json!({ "template": division.template, "known": templates }),
        );
    }
    equipment_known(facts, &division.force_equipment_variants, false)
}

fn fleet_facts(fleet: &FleetInput, facts: &Facts) -> WriteResult<()> {
    province_check(facts, fleet.naval_base, "naval base", |p| p.kind == "land" && p.coastal, "OOB_WRITE_PROVINCE_NOT_NAVAL", "a coastal land province")?;
    for task_force in &fleet.task_forces {
        province_check(
            facts,
            task_force.location,
            "task force location",
            |p| p.kind == "sea" || (p.kind == "land" && p.coastal),
            "OOB_WRITE_PROVINCE_NOT_NAVAL",
            "a sea province or a coastal land province",
        )?;
        for ship in &task_force.ships {
            if let Some(sub_units) = &facts.sub_units
                && !sub_units.contains_key(&ship.definition)
            {
                return fail(
                    "OOB_WRITE_SUB_UNIT_UNKNOWN",
                    format!("{} is not a sub-unit of the mod or the game", ship.definition),
                    json!({ "unit": ship.definition }),
                );
            }
            equipment_known(facts, &ship.equipment, false)?;
        }
    }
    Ok(())
}

fn air_wings_facts(wings: &AirWingsInput, facts: &Facts) -> WriteResult<()> {
    if wings.location.bytes().all(|b| b.is_ascii_digit())
        && let Some(states) = &facts.states
        && !states.contains(&wings.location)
    {
        return fail("OOB_WRITE_STATE_UNKNOWN", format!("State {} is not defined in history/states", wings.location), json!({ "state": wings.location }));
    }
    equipment_known(facts, &wings.equipment, true)
}

/// What the mod defines, against the input. `templates` are the templates this file defines and
/// the country's other files. Returns the derived template width and the warnings.
pub(super) fn fact_checks(input: &OobWriteInput, facts: &Facts, templates: &BTreeSet<String>) -> WriteResult<(Option<TemplateWidth>, Warnings)> {
    let mut warnings = Vec::new();
    let mut width = None;
    if let Some(template) = &input.template {
        width = Some(template_facts(template, facts, &mut warnings)?);
    }
    if let Some(division) = &input.division {
        division_facts(division, facts, templates)?;
    }
    if let Some(fleet) = &input.fleet {
        fleet_facts(fleet, facts)?;
    }
    if let Some(wings) = &input.air_wings {
        air_wings_facts(wings, facts)?;
    }
    Ok((width, warnings))
}
