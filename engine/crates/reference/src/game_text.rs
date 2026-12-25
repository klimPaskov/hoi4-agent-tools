//! The words a player reads for script commands and modifiers.
//!
//! The game's English localisation names each command's tooltip after it: `TRIGGER_IS_COASTAL`
//! reads "Is coastal". Search adds these words to the command's entries.
//!
//! Adapted from `src/hoi4_agent_tools/reference/game-text.ts`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use regex::Regex;

use crate::ranking::WHITESPACE;
use crate::util::{is_js_space, js_trim, sha256_hex};

const FILES: [&str; 3] = ["effects_l_english.yml", "triggers_l_english.yml", "modifiers_l_english.yml"];
const MAX_FILE_BYTES: u64 = 2_000_000;

static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"^{WHITESPACE}*([A-Za-z0-9_.]+):[0-9]*{WHITESPACE}*"([^\n\r\x{{2028}}\x{{2029}}]*)"{WHITESPACE}*(?:#[^\n\r\x{{2028}}\x{{2029}}]*)?$"#
    ))
    .expect("localisation entry pattern")
});

#[derive(Debug, Clone, Default)]
pub struct GameText {
    pub revision: String,
    /// Lowercase key without its `EFFECT_`, `TRIGGER_` or `MODIFIER_` prefix, to its texts, in file order.
    pub texts: Vec<(String, Vec<String>)>,
}

impl GameText {
    fn empty() -> Self {
        GameText { revision: "none".to_owned(), texts: Vec::new() }
    }
}

/// Replaces every match of `find` (given the text from the match start, the match length or `None`) by a space.
fn replace_with_space(text: &str, find: impl Fn(&str) -> Option<usize>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        match find(&text[index..]) {
            Some(length) if length > 0 => {
                out.push(' ');
                index += length;
            }
            _ => {
                let character = text[index..].chars().next().expect("a character");
                out.push(character);
                index += character.len_utf8();
            }
        }
    }
    out
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Plain words of a localisation value, without formatting codes or placeholders.
pub fn plain_localisation(value: &str) -> String {
    let text = value.replace("\\n", " ");
    // `\$[^$]*\$`
    let text = replace_with_space(&text, |rest| {
        if !rest.starts_with('$') {
            return None;
        }
        rest[1..].find('$').map(|close| close + 2)
    });
    // `§.|£\S*`
    let text = replace_with_space(&text, |rest| {
        let mut chars = rest.chars();
        match chars.next()? {
            '§' => chars.next().filter(|next| !is_line_terminator(*next)).map(|next| '§'.len_utf8() + next.len_utf8()),
            '£' => Some('£'.len_utf8() + rest['£'.len_utf8()..].chars().take_while(|c| !is_js_space(*c)).map(char::len_utf8).sum::<usize>()),
            _ => None,
        }
    });
    // `\[[^\]]*\]|@\S*`
    let text = replace_with_space(&text, |rest| match rest.chars().next()? {
        '[' => rest[1..].find(']').map(|close| close + 2),
        '@' => Some(1 + rest[1..].chars().take_while(|c| !is_js_space(*c)).map(char::len_utf8).sum::<usize>()),
        _ => None,
    });
    // `\s+` to one space, then trim.
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for character in text.chars() {
        if is_js_space(character) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(character);
            in_space = false;
        }
    }
    js_trim(&out).to_owned()
}

/// A key without the negated and descriptive words that describe the same command.
fn strip_noise(key: &str) -> String {
    const NOISE: [&str; 8] = ["NOT", "NO", "YES", "TT", "DESC", "TOOLTIP", "DETAILED", "HEADER"];
    let mut out = String::new();
    for (index, segment) in key.split('_').enumerate() {
        if NOISE.contains(&segment) {
            continue;
        }
        if index > 0 {
            out.push('_');
        }
        out.push_str(segment);
    }
    out
}

fn collapse_underscores(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut previous = false;
    for character in key.chars() {
        if character == '_' {
            if !previous {
                out.push('_');
            }
            previous = true;
        } else {
            out.push(character);
            previous = false;
        }
    }
    out
}

static CACHE: LazyLock<Mutex<HashMap<String, (String, GameText)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn read_game_text(game_root: Option<&Path>) -> GameText {
    let Some(game_root) = game_root else { return GameText::empty() };
    let Ok(root) = std::fs::canonicalize(game_root.join("localisation").join("english")) else { return GameText::empty() };
    let Ok(canonical_game) = std::fs::canonicalize(game_root) else { return GameText::empty() };
    if !root.starts_with(&canonical_game) {
        return GameText::empty();
    }
    let mut stamps: Vec<String> = Vec::new();
    let mut paths = Vec::new();
    for name in FILES {
        let file = root.join(name);
        let Ok(metadata) = std::fs::metadata(&file) else { continue };
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
            continue;
        }
        let modified = metadata.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        stamps.push(format!("{name}:{}:{modified}", metadata.len()));
        paths.push(file);
    }
    let stamp = stamps.join("|");
    let key = root.to_string_lossy().into_owned();
    if let Some((known, text)) = CACHE.lock().expect("game text cache").get(&key)
        && *known == stamp
    {
        return text.clone();
    }
    let mut texts: Vec<(String, Vec<String>)> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    let mut hashes: Vec<String> = Vec::new();
    for file in paths {
        let Ok(bytes) = std::fs::read(&file) else { continue };
        hashes.push(sha256_hex(&bytes));
        let content = String::from_utf8_lossy(&bytes);
        let content = content.strip_prefix('\u{FEFF}').unwrap_or(&content);
        for line in content.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let Some(captures) = ENTRY.captures(line) else { continue };
            let raw_key = &captures[1];
            let Some(rest) = ["EFFECT_", "TRIGGER_", "MODIFIER_"].iter().find_map(|prefix| raw_key.strip_prefix(prefix)) else { continue };
            let cleaned = collapse_underscores(&strip_noise(rest));
            let cleaned = cleaned.strip_prefix('_').unwrap_or(&cleaned);
            let cleaned = cleaned.strip_suffix('_').unwrap_or(cleaned).to_lowercase();
            let value = plain_localisation(&captures[2]);
            if cleaned.is_empty() || value.is_empty() {
                continue;
            }
            match positions.get(&cleaned) {
                Some(&position) => texts[position].1.push(value),
                None => {
                    positions.insert(cleaned.clone(), texts.len());
                    texts.push((cleaned, vec![value]));
                }
            }
        }
    }
    let text = GameText { revision: sha256_hex(hashes.join("\n").as_bytes()), texts };
    CACHE.lock().expect("game text cache").insert(key, (stamp, text.clone()));
    text
}

/// The game texts for each command name: an exact key, or the longest command that a key extends
/// at an underscore (`has_idea_country` describes `has_idea`). The result lists commands in the
/// order a first key reached them.
pub fn command_texts(commands: &std::collections::HashSet<String>, text: &GameText) -> Vec<(String, Vec<String>)> {
    let mut result: Vec<(String, Vec<String>)> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for (key, values) in &text.texts {
        let mut name = key.as_str();
        while !commands.contains(name) {
            match name.rfind('_') {
                Some(cut) if cut > 0 => name = &name[..cut],
                _ => break,
            }
        }
        if !commands.contains(name) {
            continue;
        }
        match positions.get(name) {
            Some(&position) => result[position].1.extend(values.iter().cloned()),
            None => {
                positions.insert(name.to_owned(), result.len());
                result.push((name.to_owned(), values.clone()));
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_formatting_codes_and_placeholders() {
        assert_eq!(plain_localisation("§YHas§! $COUNTRY$ [Root.GetName] @icon £flag a\\nb"), "Has a b");
        assert_eq!(plain_localisation("  spaced   out  "), "spaced out");
    }

    #[test]
    fn keys_lose_their_negations_and_descriptions() {
        assert_eq!(collapse_underscores(&strip_noise("HAS_IDEA_NOT_TT")), "HAS_IDEA");
        assert_eq!(collapse_underscores(&strip_noise("NO_X")), "_X");
    }

    #[test]
    fn a_key_extends_the_longest_command_at_an_underscore() {
        let text = GameText { revision: "r".into(), texts: vec![("has_idea_country".into(), vec!["Has national spirit".into()])] };
        let commands: std::collections::HashSet<String> = ["has_idea".to_owned()].into();
        let found = command_texts(&commands, &text);
        assert_eq!(found, vec![("has_idea".to_owned(), vec!["Has national spirit".to_owned()])]);
    }
}
