//! The text of each oob block, in the layout the game's own `history/units` files use.

use super::{AirWingsInput, DivisionInput, EquipmentInput, FleetInput, ShipInput, TemplateInput};

pub(super) enum Node {
    Line(String),
    Block(String, Vec<Node>),
}

fn line(text: impl Into<String>) -> Node {
    Node::Line(text.into())
}

fn block(key: impl Into<String>, children: Vec<Node>) -> Node {
    Node::Block(key.into(), children)
}

fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

/// Renders the nodes at `indent`, one line each, every line ended by `newline`.
pub(super) fn render(nodes: &[Node], indent: &str, unit: &str, newline: &str) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            Node::Line(text) => {
                out.push_str(indent);
                out.push_str(text);
                out.push_str(newline);
            }
            Node::Block(key, children) => {
                out.push_str(indent);
                out.push_str(key);
                out.push_str(" = {");
                out.push_str(newline);
                out.push_str(&render(children, &format!("{indent}{unit}"), unit, newline));
                out.push_str(indent);
                out.push('}');
                out.push_str(newline);
            }
        }
    }
    out
}

fn slots(key: &str, list: &[super::Slot]) -> Node {
    block(key, list.iter().map(|s| block(s.unit.clone(), vec![line(format!("x = {}", s.x)), line(format!("y = {}", s.y))])).collect())
}

pub(super) fn template(input: &TemplateInput) -> Node {
    let mut children = vec![line(format!("name = {}", quoted(&input.name)))];
    if let Some(group) = &input.division_names_group {
        children.push(line(format!("division_names_group = {group}")));
    }
    children.push(slots("regiments", &input.regiments));
    if !input.support.is_empty() {
        children.push(slots("support", &input.support));
    }
    block("division_template", children)
}

fn equipment_entry(entry: &EquipmentInput) -> Node {
    let mut children = vec![line(format!("owner = {}", entry.owner)), line(format!("amount = {}", entry.amount))];
    if let Some(version) = &entry.version_name {
        children.push(line(format!("version_name = {}", quoted(version))));
    }
    block(entry.equipment.clone(), children)
}

pub(super) fn division(input: &DivisionInput) -> Node {
    let mut children = Vec::new();
    if let Some(order) = input.name_order {
        children.push(block("division_name", vec![line("is_name_ordered = yes"), line(format!("name_order = {order}"))]));
    }
    children.push(line(format!("location = {}", input.location)));
    children.push(line(format!("division_template = {}", quoted(&input.template))));
    if let Some(factor) = input.start_experience_factor {
        children.push(line(format!("start_experience_factor = {factor}")));
    }
    if let Some(factor) = input.start_equipment_factor {
        children.push(line(format!("start_equipment_factor = {factor}")));
    }
    if !input.force_equipment_variants.is_empty() {
        children.push(block("force_equipment_variants", input.force_equipment_variants.iter().map(equipment_entry).collect()));
    }
    block("division", children)
}

fn ship(input: &ShipInput) -> Node {
    let mut children = vec![line(format!("name = {}", quoted(&input.name))), line(format!("definition = {}", input.definition))];
    if !input.equipment.is_empty() {
        children.push(block("equipment", input.equipment.iter().map(equipment_entry).collect()));
    }
    if input.pride_of_the_fleet {
        children.push(line("pride_of_the_fleet = yes"));
    }
    block("ship", children)
}

pub(super) fn fleet(input: &FleetInput) -> Node {
    let mut children = vec![line(format!("name = {}", quoted(&input.name))), line(format!("naval_base = {}", input.naval_base))];
    for task_force in &input.task_forces {
        let mut inner = vec![line(format!("name = {}", quoted(&task_force.name))), line(format!("location = {}", task_force.location))];
        inner.extend(task_force.ships.iter().map(ship));
        children.push(block("task_force", inner));
    }
    block("fleet", children)
}

/// One `<state or carrier> = { <equipment> = { ... } }` entry of an `air_wings` block.
pub(super) fn air_wings(input: &AirWingsInput) -> Node {
    block(input.location.clone(), input.equipment.iter().map(equipment_entry).collect())
}

/// A new top-level block that holds one child: `units = { ... }` or `air_wings = { ... }`.
pub(super) fn wrapper(key: &str, child: Node) -> Node {
    block(key, vec![child])
}
