//! Lines that load and then do something else than they read, each measured in the game (1.20.3,
//! 24 and 25 December 2026, a test mod on the bare game). Only forms a static check can name with
//! certainty are here.
//!
//! | Code | Rule |
//! |---|---|
//! | `LINT_CONSTANT_BASE_RANDOM` | `base = constant:` in `ai_will_do` or `common/mtth` is read as a random number |
//! | `LINT_OWNER_ID_ZERO` | `OWNER.id` and `CONTROLLER.id` as a value are always 0 |
//! | `LINT_CONSTANT_NOT_READ` | `has_opinion` and `has_railway_level` read no `constant:` |
//! | `LINT_COPY_TAG_EVENT_TARGET` | `create_dynamic_country` takes no event target as `original_tag` or `copy_tag` |
//! | `LINT_STORED_TARGET_NOT_READ` | Opinion, relation and `add_to_war` targets read no `var:`; the line does nothing |
//! | `LINT_BORDER_WAR_INCOMPLETE` | `cancel_border_war` needs `attacker` and `defender` |
//! | `LINT_MODIFIERS_HIDE_GAME` | A file in `common/modifiers` sorted before `00_static_modifiers.txt` hides the game's modifiers |

use hoi4_syntax::{Block, Document, Value};

use crate::findings::Severity;

pub const CODES: &[&str] = &[
    "LINT_CONSTANT_BASE_RANDOM",
    "LINT_OWNER_ID_ZERO",
    "LINT_CONSTANT_NOT_READ",
    "LINT_COPY_TAG_EVENT_TARGET",
    "LINT_STORED_TARGET_NOT_READ",
    "LINT_BORDER_WAR_INCOMPLETE",
    "LINT_MODIFIERS_HIDE_GAME",
];

#[derive(Clone, Debug)]
pub struct Fact {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub subject: String,
    pub start: u32,
    pub end: u32,
}

fn zero_id(text: &str) -> bool {
    ["OWNER.id", "CONTROLLER.id"].iter().any(|id| {
        text.len() >= id.len()
            && text.as_bytes()[text.len() - id.len()..].eq_ignore_ascii_case(id.as_bytes())
            && (text.len() == id.len() || matches!(text.as_bytes()[text.len() - id.len() - 1], b'.' | b':' | b'?'))
    })
}

struct Reader<'a> {
    doc: &'a Document,
    out: Vec<Fact>,
}

impl Reader<'_> {
    fn add(&mut self, code: &'static str, token: u32, message: String) {
        let place = self.doc.token(token);
        self.out.push(Fact { code, severity: Severity::Error, message, subject: self.doc.text(token).into_owned(), start: place.start, end: place.end });
    }

    fn walk(&mut self, block: &Block, parent: &str) {
        for entry in block.entries() {
            let key = self.doc.key(entry).into_owned();
            if zero_id(&key) {
                self.add("LINT_OWNER_ID_ZERO", entry.key, format!("`{key}` is always 0; keep `OWNER` itself, or `PREV.id` from inside the owner's scope"));
            }
            match &entry.value {
                Value::Scalar(t) => {
                    let value = self.doc.text(*t).into_owned();
                    if zero_id(&value) {
                        self.add("LINT_OWNER_ID_ZERO", *t, format!("`{value}` is always 0 as a value; write `OWNER` or `CONTROLLER` without `.id`"));
                    }
                    let constant = value.starts_with("constant:");
                    if constant && key == "base" && (parent == "ai_will_do" || parent == "common/mtth") {
                        self.add(
                            "LINT_CONSTANT_BASE_RANDOM",
                            *t,
                            format!("the game reads `base = {value}` here as a random number; write the number or an `@` constant of the file, or move it into `factor`/`add` of a modifier"),
                        );
                    }
                    // The commands whose country keys were measured to drop a stored country.
                    if value.starts_with("var:")
                        && matches!(key.as_str(), "target" | "country" | "targeted_alliance" | "enemy")
                        && matches!(
                            parent,
                            "add_opinion_modifier"
                                | "reverse_add_opinion_modifier"
                                | "remove_opinion_modifier"
                                | "has_opinion"
                                | "diplomatic_relation"
                                | "add_to_war"
                        )
                    {
                        self.add(
                            "LINT_STORED_TARGET_NOT_READ",
                            *t,
                            format!("`{parent}` reads no `{value}` and does nothing; enter the stored country (`{value} = {{ ... }}`) and use `PREV`"),
                        );
                    }
                    if constant && key == "bonus" && parent == "add_tech_bonus" {
                        self.add(
                            "LINT_CONSTANT_NOT_READ",
                            *t,
                            "`add_tech_bonus` drops `bonus = constant:`; write the number or an `@` constant of the file".to_string(),
                        );
                    }
                    if constant && matches!(parent, "has_opinion" | "has_railway_level") {
                        self.add("LINT_CONSTANT_NOT_READ", *t, format!("`{parent}` reads no `constant:`; write the number or an `@` constant of the file"));
                    }
                    if parent == "create_dynamic_country" && matches!(key.as_str(), "original_tag" | "copy_tag") && value.starts_with("event_target:") {
                        self.add(
                            "LINT_COPY_TAG_EVENT_TARGET",
                            *t,
                            format!("`{key}` takes a tag, ROOT or a variable: with `{value}` the country is not created"),
                        );
                    }
                }
                value => {
                    if let Some(inner) = value.as_block() {
                        if key == "cancel_border_war" && !["attacker", "defender"].iter().all(|side| inner.entries().any(|e| self.doc.key(e) == *side)) {
                            self.add("LINT_BORDER_WAR_INCOMPLETE", entry.key, "`cancel_border_war` needs both `attacker` and `defender`".to_string());
                        }
                        self.walk(inner, &key);
                    }
                }
            }
        }
    }
}

/// The measured facts one script file of the checked layer breaks.
pub fn collect(doc: &Document, path: &str) -> Vec<Fact> {
    let mut reader = Reader { doc, out: Vec::new() };
    if let Some(name) = path.strip_prefix("common/modifiers/")
        && !name.contains('/')
        && name < "00_static_modifiers.txt"
        && let Some(first) = doc.root.entries().next()
    {
        reader.add(
            "LINT_MODIFIERS_HIDE_GAME",
            first.key,
            format!(
                "`{name}` sorts before `00_static_modifiers.txt` and hides the modifiers of the game; give the file a name of your own that sorts after it"
            ),
        );
    }
    if path.starts_with("common/mtth/") {
        // Each top entry is one weight.
        for top in doc.root.entries() {
            if let Some(body) = top.value.as_block() {
                reader.walk(body, "common/mtth");
            }
        }
    } else {
        reader.walk(&doc.root, "");
    }
    reader.out
}
