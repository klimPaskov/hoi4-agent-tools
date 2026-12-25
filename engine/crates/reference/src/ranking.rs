//! Term statistics and ranking for local documentation sections: a field-weighted BM25 model.
//!
//! Adapted from `src/hoi4_agent_tools/reference/ranking.ts`. Scores use `fdlibm_log`, the
//! algorithm of V8's `Math.log`, so a score equals the TypeScript score digit for digit.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::util::js_trim;

const STOP_WORDS: &[&str] = &[
    "a", "about", "after", "an", "and", "are", "as", "at", "be", "by", "can", "come", "do", "does", "for", "from", "get", "has", "have", "how", "i", "if",
    "in", "into", "is", "it", "its", "me", "my", "of", "on", "one", "or", "should", "so", "that", "the", "their", "them", "then", "there", "this", "to", "use",
    "used", "using", "want", "way", "what", "when", "where", "which", "while", "who", "why", "will", "with", "work", "you",
];

fn is_stop_word(word: &str) -> bool {
    STOP_WORDS.contains(&word)
}

/// V8's `Math.log` (the fdlibm `__ieee754_log`), so scores match the TypeScript server exactly.
#[allow(clippy::excessive_precision)] // The digits of fdlibm's source.
pub fn fdlibm_log(mut x: f64) -> f64 {
    const LN2_HI: f64 = 6.931_471_803_691_238_164_90e-01;
    const LN2_LO: f64 = 1.908_214_929_270_587_700_02e-10;
    const TWO54: f64 = 1.801_439_850_948_198_400_00e+16;
    const LG1: f64 = 6.666_666_666_666_735_130e-01;
    const LG2: f64 = 3.999_999_999_940_941_908e-01;
    const LG3: f64 = 2.857_142_874_366_239_149e-01;
    const LG4: f64 = 2.222_219_843_214_978_396e-01;
    const LG5: f64 = 1.818_357_216_161_805_012e-01;
    const LG6: f64 = 1.531_383_769_920_937_332e-01;
    const LG7: f64 = 1.479_819_860_511_658_591e-01;
    let bits = x.to_bits();
    let mut hx = (bits >> 32) as i32;
    let lx = bits as u32;
    let mut k: i32 = 0;
    if hx < 0x0010_0000 {
        if ((hx & 0x7fff_ffff) as u32 | lx) == 0 {
            return f64::NEG_INFINITY;
        }
        if hx < 0 {
            return f64::NAN;
        }
        k -= 54;
        x *= TWO54;
        hx = (x.to_bits() >> 32) as i32;
    }
    if hx >= 0x7ff0_0000 {
        return x + x;
    }
    k += (hx >> 20) - 1023;
    hx &= 0x000f_ffff;
    let i = (hx + 0x95f64) & 0x10_0000;
    let high = (hx | (i ^ 0x3ff0_0000)) as u32;
    x = f64::from_bits((u64::from(high) << 32) | (x.to_bits() & 0xffff_ffff));
    k += i >> 20;
    let f = x - 1.0;
    if (0x000f_ffff & (2 + hx)) < 3 {
        if f == 0.0 {
            if k == 0 {
                return 0.0;
            }
            let dk = f64::from(k);
            return dk * LN2_HI + dk * LN2_LO;
        }
        let r = f * f * (0.5 - 0.333_333_333_333_333_33 * f);
        if k == 0 {
            return f - r;
        }
        let dk = f64::from(k);
        return dk * LN2_HI - ((r - dk * LN2_LO) - f);
    }
    let s = f / (2.0 + f);
    let dk = f64::from(k);
    let z = s * s;
    let mut i = hx - 0x6147a;
    let w = z * z;
    let j = 0x6b851 - hx;
    let t1 = w * (LG2 + w * (LG4 + w * LG6));
    let t2 = z * (LG1 + w * (LG3 + w * (LG5 + w * LG7)));
    i |= j;
    let r = t2 + t1;
    if i > 0 {
        let hfsq = 0.5 * f * f;
        if k == 0 { f - (hfsq - s * (hfsq + r)) } else { dk * LN2_HI - ((hfsq - (s * (hfsq + r) + dk * LN2_LO)) - f) }
    } else if k == 0 {
        f - s * (f - r)
    } else {
        dk * LN2_HI - ((s * (f - r) - dk * LN2_LO) - f)
    }
}

const MAX_CACHED_STEMS: usize = 100_000;

thread_local! {
    static STEMS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

fn irregular(word: &str) -> &str {
    match word {
        "hidden" => "hide",
        "chosen" => "choose",
        "given" => "give",
        "written" => "write",
        "children" => "child",
        other => other,
    }
}

fn has_vowel(text: &str) -> bool {
    text.bytes().any(|byte| b"aeiouy".contains(&byte))
}

/// Conservative suffix folding: `controls`, `controlled`, and `controlling` share `control`.
pub fn stem_term(input: &str) -> String {
    if let Some(cached) = STEMS.with(|stems| stems.borrow().get(input).cloned()) {
        return cached;
    }
    let stem = fold_term(input);
    STEMS.with(|stems| {
        let mut stems = stems.borrow_mut();
        if stems.len() >= MAX_CACHED_STEMS {
            stems.clear();
        }
        stems.insert(input.to_owned(), stem.clone());
    });
    stem
}

fn fold_term(input: &str) -> String {
    let word = irregular(input);
    if word.len() <= 3 || word.bytes().any(|byte| byte.is_ascii_digit()) {
        return word.to_owned();
    }
    let mut stem = word.to_owned();
    if (stem.ends_with("ies") || stem.ends_with("ied")) && stem.len() > 4 {
        stem.truncate(stem.len() - 3);
        stem.push('y');
    } else if ["sses", "xes", "zes", "ches", "shes"].iter().any(|suffix| stem.ends_with(suffix)) {
        stem.truncate(stem.len() - 2);
    } else if stem.ends_with('s') && !(stem.ends_with("ss") || stem.ends_with("us") || stem.ends_with("is")) {
        stem.pop();
    } else if stem.ends_with("ing") && stem.len() > 5 && has_vowel(&stem[..stem.len() - 3]) {
        stem.truncate(stem.len() - 3);
    } else if stem.ends_with("ed") && stem.len() > 4 && has_vowel(&stem[..stem.len() - 2]) {
        stem.truncate(stem.len() - 2);
    }
    // Fold a doubled final consonant (`stopp`, `controll`) but keep `ss` and `zz` words.
    let bytes = stem.as_bytes();
    if bytes.len() > 4 {
        let last = bytes[bytes.len() - 1];
        let class = matches!(last, b'b'..=b'd' | b'f'..=b'h' | b'j'..=b'n' | b'p'..=b'r' | b't' | b'v'..=b'y');
        if class && bytes[bytes.len() - 2] == last {
            stem.pop();
        }
    }
    // Derivational endings common in documentation prose.
    if (word.ends_with("ated") || word.ends_with("ating")) && stem.len() > 6 {
        if stem.ends_with("at") {
            stem.truncate(stem.len() - 2);
        }
    } else if stem.ends_with("ation") && stem.len() > 8 {
        stem.truncate(stem.len() - 5);
    } else if stem.ends_with("ate") && stem.len() > 6 {
        stem.truncate(stem.len() - 3);
    } else if stem.ends_with("ment") && stem.len() > 7 {
        stem.truncate(stem.len() - 4);
    }
    if stem.ends_with('e') && stem.len() > 4 {
        stem.pop();
    }
    stem
}

static POSSESSIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:'s\b)").expect("possessive pattern"));

fn without_possessive(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains("'s") { POSSESSIVE.replace_all(text, "") } else { std::borrow::Cow::Borrowed(text) }
}

/// `text.match(/[a-z0-9]+(?:_[a-z0-9]+)*/gu)` over already lowercased text.
fn tokens(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let word = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let mut index = 0;
    while index < bytes.len() {
        if !word(bytes[index]) {
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index;
        loop {
            while end < bytes.len() && word(bytes[end]) {
                end += 1;
            }
            if end + 1 < bytes.len() && bytes[end] == b'_' && word(bytes[end + 1]) {
                end += 1;
                continue;
            }
            break;
        }
        out.push(&text[start..end]);
        index = end;
    }
    out
}

/// Content terms of free text. Identifiers yield themselves and their stemmed words.
pub fn text_terms(text: &str) -> Vec<String> {
    let lowered = text.to_lowercase();
    let cleaned = without_possessive(&lowered);
    let mut output = Vec::new();
    for token in tokens(&cleaned) {
        if token.contains('_') {
            output.push(token.to_owned());
            for part in token.split('_') {
                if !part.is_empty() && !is_stop_word(part) {
                    output.push(stem_term(part));
                }
            }
        } else if !is_stop_word(token) {
            output.push(stem_term(token));
        }
    }
    output
}

fn counts(terms: &[String]) -> HashMap<String, u32> {
    let mut result: HashMap<String, u32> = HashMap::new();
    for term in terms {
        *result.entry(term.clone()).or_insert(0) += 1;
    }
    result
}

pub const WHITESPACE: &str = r"[[\s\x{FEFF}]--[\x{85}]]";

static NAVIGATION_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"^{WHITESPACE}*(?:[*-]|[0-9]+\.){WHITESPACE}+\[[^\]]*\]\((?:#|<)[^)]*\){WHITESPACE}*$")).expect("navigation pattern")
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Specialty {
    Console,
    Define,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Trigger,
    Effect,
    OnAction,
    Variable,
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct SectionTerms {
    pub heading: HashMap<String, u32>,
    pub title: HashMap<String, u32>,
    pub body: HashMap<String, u32>,
    pub body_length: usize,
    /// Stemmed content words of the heading, used to reward questions that cover it.
    pub heading_words: Vec<String>,
    /// A table of contents or index of links.
    pub navigation: bool,
    pub specialty: Option<Specialty>,
    pub role: Option<Role>,
    /// The first word of a command name, which says whether it grants or takes away.
    pub verb: Option<String>,
    /// The little words of a command name (`with`, `by`, `of`).
    pub connectors: Vec<String>,
}

const CONNECTOR_WORDS: [&str; 9] = ["with", "by", "of", "from", "to", "in", "on", "for", "against"];

fn is_define_heading(heading: &str) -> bool {
    let mut parts = heading.split('_');
    let Some(first) = parts.next() else { return false };
    let mut chars = first.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_uppercase()) || !chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    !rest.is_empty() && rest.iter().all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
}

fn command_role(title: &str, heading: &str) -> Option<Role> {
    let mut chars = heading.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_lowercase()) || !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        return None;
    }
    let page = title.to_lowercase();
    if page.contains("dynamic variables") {
        return Some(Role::Variable);
    }
    if heading.starts_with("on_") {
        return Some(Role::OnAction);
    }
    if page.starts_with("trigger") {
        return Some(Role::Trigger);
    }
    if page.starts_with("effect") {
        return Some(Role::Effect);
    }
    Some(Role::Other)
}

pub fn section_terms(title: &str, heading: &str, lines: &[String]) -> SectionTerms {
    let body_terms: Vec<String> = lines.iter().flat_map(|line| text_terms(line)).collect();
    let content: Vec<&String> = lines.iter().filter(|line| !js_trim(line).is_empty()).collect();
    let links = content.iter().filter(|line| NAVIGATION_LINE.is_match(line)).count();
    let trimmed_heading = js_trim(heading);
    let role = command_role(title, trimmed_heading);
    let mut heading_words: Vec<String> = Vec::new();
    for term in text_terms(&heading.replace('_', " ")) {
        if !term.contains('_') && !heading_words.contains(&term) {
            heading_words.push(term);
        }
    }
    let mut connectors: Vec<String> = Vec::new();
    if role.is_some() {
        for part in trimmed_heading.split('_').skip(1) {
            if CONNECTOR_WORDS.contains(&part) && !connectors.iter().any(|existing| existing == part) {
                connectors.push(part.to_owned());
            }
        }
    }
    SectionTerms {
        heading: counts(&text_terms(heading)),
        title: counts(&text_terms(title)),
        body: counts(&body_terms),
        body_length: body_terms.len(),
        heading_words,
        navigation: trimmed_heading.to_lowercase() == "table of contents" || (content.len() >= 4 && links as f64 / content.len() as f64 >= 0.6),
        specialty: if title.to_lowercase().contains("console commands") {
            Some(Specialty::Console)
        } else if is_define_heading(trimmed_heading) {
            Some(Specialty::Define)
        } else {
            None
        },
        role,
        verb: role.map(|_| trimmed_heading.split('_').next().unwrap_or("").to_owned()),
        connectors,
    }
}

const CONDITION_WORDS: [&str; 7] = ["check", "whether", "is", "has", "does", "if", "condition"];
const ACTION_WORDS: &str = "add give make set remove change create increase decrease raise lower reduce grant declare annex move start spawn build rename switch kill transfer fire hide run pick free put queue improve tell gain lose destroy release puppet end apply load swap upgrade unlock";
const TIMING_WORDS: [&str; 5] = ["when", "whenever", "happens", "happen", "after"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Grant,
    Revoke,
}

#[derive(Debug, Clone, Default)]
pub struct Wants {
    pub console: bool,
    pub define: bool,
    pub role: Option<Role>,
    pub on_action: bool,
    pub variable: bool,
    pub direction: Option<Direction>,
}

#[derive(Debug, Clone)]
pub struct PlanTerm {
    pub term: String,
    pub idf: f64,
    pub weight: f64,
}

#[derive(Debug, Clone)]
pub struct QueryPlan {
    pub terms: Vec<PlanTerm>,
    pub pairs: Vec<(String, f64)>,
    pub normalized: String,
    /// Every word of the question, the little ones included.
    pub spoken: HashSet<String>,
    pub identifiers: HashSet<String>,
    pub wants: Wants,
}

const GRANT_VERBS: [&str; 7] = ["add", "give", "create", "unlock", "activate", "start", "spawn"];
const REVOKE_VERBS: &str = "remove clear clr delete destroy cancel end deactivate retire kill subtract";
const QUESTION_GRANT: &str = "add give grant create gain unlock activate start spawn award";
const QUESTION_REVOKE: &str = "remove delete clear cancel end stop lose destroy kill free revoke retire deactivate drop strip";

fn question_direction(word: &str) -> Option<Direction> {
    if QUESTION_GRANT.split(' ').any(|candidate| candidate == word) {
        Some(Direction::Grant)
    } else if QUESTION_REVOKE.split(' ').any(|candidate| candidate == word) {
        Some(Direction::Revoke)
    } else {
        None
    }
}

fn verb_direction(verb: Option<&str>) -> Option<Direction> {
    let verb = verb?;
    if GRANT_VERBS.contains(&verb) {
        Some(Direction::Grant)
    } else if REVOKE_VERBS.split(' ').any(|candidate| candidate == verb) {
        Some(Direction::Revoke)
    } else {
        None
    }
}

const INTENT_PENALTY: f64 = 0.6;
const SCRIPT_WORD_WEIGHT: f64 = 0.7;
const HEADING_WEIGHT: f64 = 4.0;
const CONNECTOR_BONUS: f64 = 3.0;
const TITLE_WEIGHT: f64 = 0.5;
const BODY_WEIGHT: f64 = 1.0;
const SATURATION: f64 = 1.2;
const LENGTH_NORMALIZATION: f64 = 0.75;
const CARD_WEIGHT: f64 = 0.5;

const SCRIPT_WORDS: &[(&str, &[&str])] = &[
    ("sea", &["coast", "coastal", "naval"]),
    ("ocean", &["sea", "naval", "coastal"]),
    ("temporary", &["timed", "days", "duration"]),
    ("temporarily", &["timed", "days", "duration"]),
    ("hide", &["visible", "hidden"]),
    ("hiding", &["visible", "hidden"]),
    ("invisible", &["visible", "hidden"]),
    ("fighting", &["war"]),
    ("fight", &["war"]),
    ("vassal", &["puppet", "subject"]),
    ("vassals", &["puppet", "subject"]),
    ("spirit", &["idea"]),
    ("owner", &["owned", "controller"]),
    ("ownership", &["owned"]),
    ("random", &["chance"]),
    ("randomly", &["chance"]),
    ("percent", &["chance"]),
    ("monthly", &["month"]),
    ("yearly", &["year"]),
    ("daily", &["day"]),
    ("tech", &["technology"]),
    ("free", &["release", "independent"]),
    ("independence", &["release", "puppet"]),
    ("conquer", &["occupied", "control"]),
    ("capture", &["occupied", "control"]),
    ("ally", &["faction", "alliance"]),
    ("allies", &["faction", "alliance"]),
    ("requirement", &["trigger", "allow"]),
    ("unlock", &["available", "allow"]),
];

fn script_words(stemmed: &str) -> Vec<String> {
    // The table is keyed by stemmed words, and a later entry replaces an earlier one with the same key.
    let mut found: Option<&[&str]> = None;
    for (word, words) in SCRIPT_WORDS {
        if stem_term(word) == stemmed {
            found = Some(words);
        }
    }
    found.map(|words| words.iter().map(|word| stem_term(word)).collect()).unwrap_or_default()
}

fn question_intent(normalized: &str) -> Wants {
    let lowered = normalized.to_owned();
    let raw = tokens(&lowered);
    let first = raw.iter().find(|word| !["how", "to", "i", "can", "do", "a", "the"].contains(*word)).copied();
    let on_action = raw.iter().any(|word| TIMING_WORDS.contains(word) || *word == "once") || has_on_action_phrase(normalized);
    let role = if on_action || first.is_none_or(|word| word.contains('_')) {
        None
    } else {
        let word = first.expect("checked");
        if CONDITION_WORDS.contains(&word) {
            Some(Role::Trigger)
        } else if ACTION_WORDS.split(' ').any(|candidate| candidate == word) {
            Some(Role::Effect)
        } else {
            None
        }
    };
    Wants {
        console: false,
        define: false,
        role,
        on_action,
        variable: raw.iter().any(|word| word.starts_with("variable")),
        direction: first.and_then(question_direction),
    }
}

/// `/on[ _]actions?/u`.
fn has_on_action_phrase(text: &str) -> bool {
    ["on action", "on_action"].iter().any(|needle| text.contains(needle))
}

/// Corpus statistics for one immutable inventory of sections.
pub struct RankingIndex {
    document_frequency: HashMap<String, usize>,
    average_body_length: f64,
    entries: Vec<std::sync::Arc<SectionTerms>>,
    /// For a command entry, the words of its other documentation and in-game text, by entry position.
    cards: HashMap<usize, HashMap<String, u32>>,
}

impl RankingIndex {
    pub fn new(entries: Vec<std::sync::Arc<SectionTerms>>, cards: HashMap<usize, HashMap<String, u32>>) -> Self {
        let mut document_frequency: HashMap<String, usize> = HashMap::new();
        let mut total = 0usize;
        for entry in &entries {
            total += entry.body_length;
            let mut seen: HashSet<&String> = HashSet::new();
            seen.extend(entry.heading.keys());
            seen.extend(entry.title.keys());
            seen.extend(entry.body.keys());
            for term in seen {
                *document_frequency.entry(term.clone()).or_insert(0) += 1;
            }
        }
        let average_body_length = if entries.is_empty() { 1.0 } else { (total as f64 / entries.len() as f64).max(1.0) };
        Self { document_frequency, average_body_length, entries, cards }
    }

    pub fn idf(&self, term: &str) -> f64 {
        let frequency = self.document_frequency.get(term).copied().unwrap_or(0) as f64;
        let count = self.entries.len() as f64;
        fdlibm_log(1.0 + (count - frequency + 0.5) / (frequency + 0.5))
    }

    pub fn plan(&self, query: &str) -> QueryPlan {
        let normalized = js_trim(query).to_lowercase();
        let sequence = text_terms(&normalized);
        let mut order: Vec<String> = Vec::new();
        let mut weights: HashMap<String, f64> = HashMap::new();
        let set = |term: String, weight: f64, order: &mut Vec<String>, weights: &mut HashMap<String, f64>| {
            if !weights.contains_key(&term) {
                order.push(term.clone());
            }
            weights.insert(term, weight);
        };
        for term in &sequence {
            set(term.clone(), 1.0, &mut order, &mut weights);
        }
        let without = without_possessive(&normalized).into_owned();
        let words: Vec<&str> = tokens(&without).into_iter().filter(|word| !is_stop_word(word) && !word.contains('_')).collect();
        // Clausewitz names often join two English words: `wargoal`, `manpower`, `warscore`.
        for index in 1..words.len() {
            let joined = stem_term(&format!("{}{}", words[index - 1], words[index]));
            if self.document_frequency.contains_key(&joined) && !weights.contains_key(&joined) {
                set(joined, 1.0, &mut order, &mut weights);
            }
        }
        if words.iter().any(|word| ["count", "number", "amount", "many", "much"].contains(word)) && !weights.contains_key("num") {
            set("num".to_owned(), 0.6, &mut order, &mut weights);
        }
        for word in &words {
            for added in script_words(&stem_term(word)) {
                if self.document_frequency.contains_key(&added) && !weights.contains_key(&added) {
                    set(added, SCRIPT_WORD_WEIGHT, &mut order, &mut weights);
                }
            }
        }
        let terms: Vec<PlanTerm> = order.iter().map(|term| PlanTerm { term: term.clone(), idf: self.idf(term), weight: weights[term] }).collect();
        let plain: Vec<&String> = sequence.iter().filter(|term| !term.contains('_')).collect();
        let mut pair_names: Vec<String> = Vec::new();
        for index in 1..plain.len() {
            let pair = format!("{} {}", plain[index - 1], plain[index]);
            if !pair_names.contains(&pair) {
                pair_names.push(pair);
            }
        }
        let pairs: Vec<(String, f64)> = pair_names
            .into_iter()
            .map(|pair| {
                let (left, right) = pair.split_once(' ').expect("a pair");
                let idf = (self.idf(left) + self.idf(right)) / 2.0;
                (pair.clone(), idf)
            })
            .collect();
        let spoken: HashSet<String> = tokens(&without).into_iter().map(str::to_owned).collect();
        let identifiers: HashSet<String> = terms.iter().filter(|plan| plan.term.contains('_')).map(|plan| plan.term.clone()).collect();
        let mut wants = question_intent(&normalized);
        wants.console = words.iter().any(|word| *word == "console" || word.starts_with("command"));
        wants.define = words.iter().any(|word| word.starts_with("define")) || has_define_name(query);
        QueryPlan { terms, pairs, normalized, spoken, identifiers, wants }
    }

    /// Score one section; `None` when it matches too little of the query to cite.
    pub fn score(&self, plan: &QueryPlan, position: usize, heading: &str) -> Option<f64> {
        let entry = &self.entries[position];
        if plan.terms.is_empty() {
            return None;
        }
        let length_factor = 1.0 - LENGTH_NORMALIZATION + (LENGTH_NORMALIZATION * entry.body_length as f64) / self.average_body_length;
        let mut score = 0.0f64;
        let mut matched = 0usize;
        let card = self.cards.get(&position);
        for PlanTerm { term, idf, weight } in &plan.terms {
            let weighted = HEADING_WEIGHT * f64::from(entry.heading.get(term).copied().unwrap_or(0))
                + TITLE_WEIGHT * f64::from(entry.title.get(term).copied().unwrap_or(0))
                + (BODY_WEIGHT * f64::from(entry.body.get(term).copied().unwrap_or(0))) / length_factor
                + CARD_WEIGHT * f64::from(card.and_then(|card| card.get(term)).copied().unwrap_or(0));
            if weighted == 0.0 {
                continue;
            }
            matched += 1;
            score += (weight * idf * weighted * (SATURATION + 1.0)) / (weighted + SATURATION);
        }
        let words = plan.terms.iter().filter(|plan| !plan.term.contains('_') && plan.weight == 1.0).count();
        let required = if words >= 3 { (words as f64 * 0.4).ceil() as usize } else { 1 };
        if matched == 0 || (matched < required && plan.identifiers.is_empty()) {
            return None;
        }
        if !plan.identifiers.is_empty()
            && !plan.identifiers.iter().any(|term| entry.heading.contains_key(term) || entry.title.contains_key(term) || entry.body.contains_key(term))
        {
            return None;
        }
        let heading_text = js_trim(heading).to_lowercase();
        if heading_text == plan.normalized {
            let unwanted = (entry.specialty == Some(Specialty::Console) && !plan.wants.console)
                || (entry.specialty == Some(Specialty::Define) && !plan.wants.define)
                || (entry.role == Some(Role::Variable) && !plan.wants.variable);
            return Some(if unwanted { 600.0 } else { 1000.0 });
        } else if plan.identifiers.contains(&heading_text) {
            score += 40.0;
        }
        let direction = verb_direction(entry.verb.as_deref());
        if !entry.heading_words.is_empty() {
            let mut query_terms: HashSet<String> = plan.terms.iter().map(|plan| plan.term.clone()).collect();
            if direction.is_some() && direction == plan.wants.direction {
                query_terms.insert(stem_term(entry.verb.as_deref().unwrap_or("")));
            }
            let covered: Vec<&String> = entry.heading_words.iter().filter(|word| query_terms.contains(*word)).collect();
            let fraction = covered.len() as f64 / entry.heading_words.len() as f64;
            let covered_idf: f64 = covered.iter().fold(0.0, |sum, word| sum + self.idf(word));
            score += fraction * fraction * covered_idf * 0.6;
        }
        if !entry.connectors.is_empty() && !entry.heading_words.is_empty() {
            let covered = entry.heading_words.iter().filter(|word| plan.terms.iter().any(|plan| &plan.term == *word)).count();
            if covered == entry.heading_words.len() {
                let said = entry.connectors.iter().filter(|word| plan.spoken.contains(*word)).count();
                score += said as f64 * CONNECTOR_BONUS;
            }
        }
        if entry.navigation {
            score *= 0.25;
        }
        if entry.specialty == Some(Specialty::Console) && !plan.wants.console {
            score *= 0.7;
        }
        if entry.specialty == Some(Specialty::Define) && !plan.wants.define {
            score *= 0.6;
        }
        match entry.role {
            Some(Role::OnAction) if !plan.wants.on_action => score *= INTENT_PENALTY,
            Some(Role::Variable) if !plan.wants.variable => score *= INTENT_PENALTY,
            Some(role) if plan.wants.role.is_some() && Some(role) != plan.wants.role => score *= INTENT_PENALTY,
            _ => {}
        }
        if direction.is_some() && plan.wants.direction.is_some() && direction != plan.wants.direction {
            score *= INTENT_PENALTY;
        }
        Some(score)
    }

    /// Extra credit for query words that appear next to each other in the section.
    pub fn phrase_bonus(&self, plan: &QueryPlan, lines: &[String]) -> f64 {
        if plan.pairs.is_empty() {
            return 0.0;
        }
        let wanted: HashMap<&str, f64> = plan.pairs.iter().map(|(pair, idf)| (pair.as_str(), *idf)).collect();
        let mut found: Vec<&str> = Vec::new();
        for line in lines {
            let terms: Vec<String> = text_terms(line).into_iter().filter(|term| !term.contains('_')).collect();
            for index in 1..terms.len() {
                let pair = format!("{} {}", terms[index - 1], terms[index]);
                if let Some((key, _)) = wanted.get_key_value(pair.as_str())
                    && !found.contains(key)
                {
                    found.push(key);
                }
            }
            if found.len() == wanted.len() {
                break;
            }
        }
        found.iter().fold(0.0, |sum, pair| sum + wanted[pair]) * 0.5
    }

    /// The line offset carrying the most query information, for landing a bounded read.
    pub fn best_line(&self, plan: &QueryPlan, lines: &[String]) -> usize {
        let mut best = 0;
        let mut best_score = 0.0;
        let weights: HashMap<&str, f64> = plan.terms.iter().map(|plan| (plan.term.as_str(), plan.idf * plan.weight)).collect();
        for (index, line) in lines.iter().enumerate() {
            let mut line_score = 0.0;
            let mut seen: Vec<String> = Vec::new();
            for term in text_terms(line) {
                if seen.contains(&term) {
                    continue;
                }
                line_score += weights.get(term.as_str()).copied().unwrap_or(0.0);
                seen.push(term);
            }
            if line_score > best_score {
                best = index;
                best_score = line_score;
            }
        }
        best
    }
}

/// `/\b[A-Z]{2,}_[A-Z]/u`.
fn has_define_name(text: &str) -> bool {
    let bytes = text.as_bytes();
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    for start in 0..bytes.len() {
        if (start > 0 && word(bytes[start - 1])) || !bytes[start].is_ascii_uppercase() {
            continue;
        }
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_uppercase() {
            end += 1;
        }
        // `[A-Z]{2,}` may give back letters, but `_` must follow the letters it keeps.
        if end - start >= 2 && end + 1 < bytes.len() && bytes[end] == b'_' && bytes[end + 1].is_ascii_uppercase() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_matches_the_correctly_rounded_values_it_replaces() {
        for value in [1.0, 2.0, 10.0, 1.5, 3.7, 123.456, 1e-7, 1e10] {
            assert!((fdlibm_log(value) - f64::ln(value)).abs() <= f64::EPSILON * f64::ln(value).abs().max(1.0) * 2.0, "log {value}");
        }
        assert_eq!(fdlibm_log(1.0), 0.0);
    }

    #[test]
    fn folds_suffixes_as_the_typescript_ranking_does() {
        let cases = [
            ("controls", "control"),
            ("controlled", "control"),
            ("controlling", "control"),
            ("capitulating", "capitul"),
            ("government", "govern"),
            ("stopped", "stop"),
            ("armies", "army"),
            ("hidden", "hide"),
            ("boxes", "box"),
        ];
        for (word, stem) in cases {
            assert_eq!(stem_term(word), stem, "{word}");
        }
        assert_eq!(stem_term("is"), "is");
        assert_eq!(stem_term("ww2"), "ww2");
    }

    #[test]
    fn identifiers_keep_their_whole_name_and_their_words() {
        assert_eq!(text_terms("is_controlled_by"), vec!["is_controlled_by", "control"]);
        assert_eq!(text_terms("the country's capital"), vec!["country", "capital"]);
    }

    #[test]
    fn an_exact_heading_outranks_everything_and_a_removal_does_not_answer_an_addition() {
        let lines: Vec<String> = vec![];
        let sections = vec![
            std::sync::Arc::new(section_terms("Effect documentation", "add_stability", &lines)),
            std::sync::Arc::new(section_terms("Effect documentation", "remove_stability", &lines)),
        ];
        let index = RankingIndex::new(sections, HashMap::new());
        let plan = index.plan("add_stability");
        assert_eq!(index.score(&plan, 0, "add_stability"), Some(1000.0));
        let plan = index.plan("add stability to a country");
        let add = index.score(&plan, 0, "add_stability").unwrap();
        // No score at all is the clearest way of not answering.
        assert!(index.score(&plan, 1, "remove_stability").is_none_or(|remove| add > remove));
    }
}
