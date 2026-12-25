//! Shared helpers of the sweep and simulation tests: files in, surface out (the way the service
//! goes: files, then `Corpus`, then `discover_weighted_surface`), and an exact JSON comparison.

use hoi4_core::canonical::sha256_hex;
use hoi4_core::files::{RootKind, ScannedFile};
use serde_json::Value;

use crate::corpus::{Corpus, TextStore};
use crate::definitions::Definitions;
use crate::model::{AdapterId, Scenario, WeightedSurface};
use crate::source_analysis::{InlineSource, SourceInput, discover_weighted_surface};

pub fn scanned(relative: &str, text: &str) -> ScannedFile {
    let bytes = text.as_bytes().to_vec();
    ScannedFile {
        absolute_path: format!("C:/synthetic/{relative}"),
        display_path: format!("mod:{relative}"),
        relative_path: relative.to_string(),
        root_kind: RootKind::Mod,
        load_order: 1,
        size: bytes.len() as u64,
        modified_ms: 0,
        sha256: sha256_hex(&bytes),
        bytes,
        shadowed_by: None,
    }
}

pub fn inline(text: &str) -> SourceInput {
    SourceInput { inline_clausewitz: Some(text.to_string()), ..SourceInput::default() }
}

pub fn scenarios(value: Value) -> Vec<Scenario> {
    serde_json::from_value(value).expect("scenarios")
}

/// Builds the surface of one source and hands it, with the definitions, to `run`.
pub fn with_surface<R>(
    files: Vec<ScannedFile>,
    adapter: AdapterId,
    source: &SourceInput,
    pool: &[String],
    run: impl FnOnce(&WeightedSurface<'_>, &Definitions<'_>) -> R,
) -> R {
    let store = TextStore::new(files);
    let corpus = Corpus::new(&store);
    let inline_source = InlineSource::from_input(source);
    let document = inline_source.as_ref().map(InlineSource::document);
    let surface = discover_weighted_surface(&corpus, "rev-1", adapter, source, document.as_ref(), pool).expect("surface");
    let definitions = Definitions::build(&corpus);
    run(&surface, &definitions)
}

/// Compares two JSON values; numbers are compared as doubles (`1` equals `1.0`, `-0` equals `0`),
/// everything else exactly. Panics with the path of the first difference.
pub fn assert_same_json(actual: &Value, expected: &Value, context: &str) {
    match (actual, expected) {
        (Value::Number(left), Value::Number(right)) => {
            let (left, right) = (left.as_f64().expect("number"), right.as_f64().expect("number"));
            assert!(left == right, "{context}: {left:?} differs from the recorded {right:?}");
        }
        (Value::Array(left), Value::Array(right)) => {
            assert_eq!(left.len(), right.len(), "{context}: array length");
            for (index, (left, right)) in left.iter().zip(right).enumerate() {
                assert_same_json(left, right, &format!("{context}[{index}]"));
            }
        }
        (Value::Object(left), Value::Object(right)) => {
            let mut left_keys: Vec<&String> = left.keys().collect();
            let mut right_keys: Vec<&String> = right.keys().collect();
            left_keys.sort();
            right_keys.sort();
            assert_eq!(left_keys, right_keys, "{context}: keys");
            for (key, value) in left {
                assert_same_json(value, &right[key], &format!("{context}.{key}"));
            }
        }
        _ => assert_eq!(actual, expected, "{context}"),
    }
}

/// The recorded cases: inputs and the outputs of the TypeScript analyzer at the pinned commit.
pub fn recorded_cases() -> Vec<Value> {
    let Value::Array(cases) = parse_json(include_str!("../testdata/sampling_cases.json")) else { panic!("recorded cases are an array") };
    cases
}

/// The parts of a recorded case both operations need.
pub struct CaseInput {
    pub adapter: AdapterId,
    pub source: SourceInput,
    pub pool: Vec<String>,
    pub scenarios: Vec<Scenario>,
}

pub fn case_input(case: &Value) -> CaseInput {
    CaseInput {
        adapter: serde_json::from_value(case["adapter"].clone()).expect("adapter"),
        source: serde_json::from_value(case["source"].clone()).expect("source"),
        pool: case.get("candidatePool").map(|pool| serde_json::from_value(pool.clone()).expect("pool")).unwrap_or_default(),
        scenarios: serde_json::from_value(case["scenarios"].clone()).expect("scenarios"),
    }
}

fn files_for(case: &Value) -> Vec<ScannedFile> {
    case.get("files")
        .and_then(Value::as_object)
        .map(|files| files.iter().map(|(path, text)| scanned(path, text.as_str().expect("file text"))).collect())
        .unwrap_or_default()
}

/// The codes the simulation itself reports (the service adds those of the evaluation).
const MONTE_CARLO_CODES: [&str; 5] = [
    "CATEGORICAL_CORRELATION_UNSUPPORTED",
    "CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY",
    "CORRELATION_MATRIX_INVALID",
    "DISTRIBUTION_PARAMETERS_INVALID",
    "MONTE_CARLO_RARE_OUTCOME_UNRESOLVED",
];

fn run_recorded_sweep(case: &Value) {
    use crate::sweep::{SweepError, SweepRequest, sweep_surface};
    let name = case["name"].as_str().expect("name");
    let input = case_input(case);
    let request = SweepRequest {
        paths: serde_json::from_value(case["sweep"]["paths"].clone()).expect("paths"),
        steps: case["sweep"]["steps"].as_u64().expect("steps"),
        pairwise: case["sweep"]["pairwise"].as_bool().expect("pairwise"),
        find_rank_reversals: case["sweep"]["findRankReversals"].as_bool().expect("findRankReversals"),
    };
    let expected = &case["expected"];
    let outcome = with_surface(files_for(case), input.adapter, &input.source, &input.pool, |surface, definitions| {
        sweep_surface(surface, &input.scenarios, definitions, &request, &|| false)
    });
    if let Some(code) = expected["error"]["code"].as_str() {
        let Err(SweepError::Service(error)) = outcome else { panic!("{name}: expected the refusal {code}") };
        assert_eq!(error.code, code, "{name}");
        assert_eq!(error.message, expected["error"]["message"].as_str().expect("message"), "{name}");
        assert_same_json(&error.to_json()["details"], &expected["error"]["details"], &format!("{name}.details"));
        return;
    }
    let result = outcome.unwrap_or_else(|error| panic!("{name}: {error}"));
    if expected.get("error").is_some() {
        // The TypeScript result could not be written out: a one-step sweep over a range has a `NaN` point.
        assert!(result.body.points.iter().any(|point| point.value.is_nan()), "{name}: expected a non-finite point");
        return;
    }
    let body = serde_json::to_value(&result.body).expect("body");
    assert_same_json(&body, &expected["sweep"], &format!("{name}.sweep"));
    assert_same_json(&serde_json::to_value(&result.defaulted_ranges).expect("ranges"), &expected["defaultedRanges"], &format!("{name}.defaultedRanges"));
}

fn run_recorded_simulation(case: &Value) {
    use crate::simulation::simulate_surface;
    let name = case["name"].as_str().expect("name");
    let input = case_input(case);
    let expected = &case["expected"];
    let method = serde_json::from_value(case["samplingMethod"].clone()).expect("sampling method");
    let result = with_surface(files_for(case), input.adapter, &input.source, &input.pool, |surface, definitions| {
        simulate_surface(
            surface,
            &input.scenarios,
            definitions,
            case["samples"].as_u64().expect("samples"),
            case["seed"].as_f64().expect("seed"),
            case["confidenceLevel"].as_f64().expect("confidence"),
            method,
            20.0,
            &|| false,
        )
    })
    .expect("not cancelled");
    assert_same_json(&serde_json::to_value(&result.summaries).expect("summaries"), &expected["simulation"], &format!("{name}.simulation"));
    let monte_carlo: Vec<_> = result.unresolved.iter().filter(|item| MONTE_CARLO_CODES.contains(&item.code.as_str())).collect();
    assert_same_json(&serde_json::to_value(&monte_carlo).expect("unresolved"), &expected["monteCarloUnresolved"], &format!("{name}.unresolved"));
}

/// Runs one recorded case: the Rust result must equal the TypeScript result number for number.
pub fn run_recorded(name: &str) {
    let cases = recorded_cases();
    let case = cases.iter().find(|case| case["name"] == name).unwrap_or_else(|| panic!("no recorded case {name}"));
    match case["op"].as_str() {
        Some("sweep") => run_recorded_sweep(case),
        Some("simulate") => run_recorded_simulation(case),
        other => panic!("unknown operation {other:?}"),
    }
}

/// One `#[test]` per recorded case name.
macro_rules! recorded {
    ($($name:ident),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                $crate::simulation::test_support::run_recorded(stringify!($name));
            }
        )*
    };
}
pub(crate) use recorded;

/// A JSON reader that keeps every double exact. `serde_json` without its `float_roundtrip`
/// feature can read a number one bit off, which would hide or invent a last-bit difference between
/// the recorded TypeScript output and the Rust result, so the recorded files are read with the
/// standard library's correctly rounded `f64` parser. Integers stay integers.
pub fn parse_json(text: &str) -> Value {
    struct Reader<'a> {
        text: &'a str,
        position: usize,
    }
    impl Reader<'_> {
        fn peek(&self) -> Option<u8> {
            self.text.as_bytes().get(self.position).copied()
        }
        fn skip_space(&mut self) {
            while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
                self.position += 1;
            }
        }
        fn expect(&mut self, byte: u8) {
            self.skip_space();
            assert_eq!(self.peek(), Some(byte), "JSON: expected {:?} at {}", byte as char, self.position);
            self.position += 1;
        }
        fn literal(&mut self, word: &str, value: Value) -> Value {
            assert!(self.text[self.position..].starts_with(word), "JSON: bad literal at {}", self.position);
            self.position += word.len();
            value
        }
        fn string(&mut self) -> String {
            let start = self.position;
            self.position += 1;
            while let Some(byte) = self.peek() {
                self.position += 1;
                match byte {
                    0x5c => self.position += 1,
                    b'"' => return serde_json::from_str(&self.text[start..self.position]).expect("JSON string"),
                    _ => {}
                }
            }
            panic!("JSON: unterminated string");
        }
        fn number(&mut self) -> Value {
            let start = self.position;
            while matches!(self.peek(), Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
                self.position += 1;
            }
            let token = &self.text[start..self.position];
            if !token.contains(['.', 'e', 'E']) {
                if let Ok(value) = token.parse::<i64>() {
                    return Value::from(value);
                }
                if let Ok(value) = token.parse::<u64>() {
                    return Value::from(value);
                }
            }
            let value: f64 = token.parse().expect("JSON number");
            serde_json::Number::from_f64(value).map(Value::Number).expect("finite number")
        }
        fn value(&mut self) -> Value {
            self.skip_space();
            match self.peek().expect("JSON: unexpected end") {
                b'{' => {
                    self.position += 1;
                    let mut object = serde_json::Map::new();
                    self.skip_space();
                    if self.peek() == Some(b'}') {
                        self.position += 1;
                        return Value::Object(object);
                    }
                    loop {
                        self.skip_space();
                        let key = self.string();
                        self.expect(b':');
                        object.insert(key, self.value());
                        self.skip_space();
                        match self.peek() {
                            Some(b',') => self.position += 1,
                            Some(b'}') => {
                                self.position += 1;
                                return Value::Object(object);
                            }
                            other => panic!("JSON: unexpected {other:?} at {}", self.position),
                        }
                    }
                }
                b'[' => {
                    self.position += 1;
                    let mut array = Vec::new();
                    self.skip_space();
                    if self.peek() == Some(b']') {
                        self.position += 1;
                        return Value::Array(array);
                    }
                    loop {
                        array.push(self.value());
                        self.skip_space();
                        match self.peek() {
                            Some(b',') => self.position += 1,
                            Some(b']') => {
                                self.position += 1;
                                return Value::Array(array);
                            }
                            other => panic!("JSON: unexpected {other:?} at {}", self.position),
                        }
                    }
                }
                b'"' => Value::String(self.string()),
                b't' => self.literal("true", Value::Bool(true)),
                b'f' => self.literal("false", Value::Bool(false)),
                b'n' => self.literal("null", Value::Null),
                _ => self.number(),
            }
        }
    }
    let mut reader = Reader { text, position: 0 };
    let value = reader.value();
    reader.skip_space();
    assert_eq!(reader.position, text.len(), "JSON: trailing text");
    value
}
