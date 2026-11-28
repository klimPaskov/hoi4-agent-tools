//! Tests of `simulation.rs`: the mulberry32 stream, the numeric helpers against values computed by
//! the TypeScript functions, the seeded simulation cases of `tests/unit/probability.test.ts`, and a
//! cross-check of whole simulations against the recorded output of the TypeScript analyzer
//! (`testdata/sampling_cases.json`, number for number).

use serde_json::{Value, json};

use super::test_support::{assert_same_json, inline, parse_json, recorded, scenarios, with_surface};
use super::*;
use crate::model::AdapterId;
use crate::source_analysis::SourceInput;

fn vectors() -> Value {
    parse_json(include_str!("../testdata/sampling_vectors.json"))
}

fn number(value: &Value) -> f64 {
    value.as_f64().expect("number")
}

// ---------------------------------------------------------------------------------------------
// mulberry32
// ---------------------------------------------------------------------------------------------

#[test]
fn mulberry32_stream_matches_the_typescript_stream() {
    // Computed by running `new DeterministicRandom(seed)` of the TypeScript, five draws each.
    let recorded: [(f64, [f64; 5]); 6] = [
        (0.0, [0.26642920868471265, 0.0003297457005828619, 0.2232720274478197, 0.1462021479383111, 0.46732782293111086]),
        (1.0, [0.6270739405881613, 0.002735721180215478, 0.5274470399599522, 0.9810509674716741, 0.9683778982143849]),
        (42.0, [0.6011037519201636, 0.44829055899754167, 0.8524657934904099, 0.6697340414393693, 0.17481389874592423]),
        (4294967295.0, [0.8964226141106337, 0.189478256739676, 0.7156526781618595, 0.9440599093213677, 0.8452364315744489]),
        (771.0, [0.6149418228305876, 0.9867468252778053, 0.8174499201122671, 0.33505818457342684, 0.90522471209988]),
        (90210.0, [0.2817299449816346, 0.7361782351508737, 0.9215304753743112, 0.17172821261920035, 0.7614663229323924]),
    ];
    for (seed, expected) in recorded {
        let mut random = DeterministicRandom::new(seed);
        let drawn: Vec<f64> = (0..5).map(|_| random.next()).collect();
        assert_eq!(drawn, expected, "seed {seed}");
    }
}

#[test]
fn the_seed_is_taken_modulo_2_pow_32() {
    // `seed >>> 0`: -1 is 4294967295 and 2^32 + 5 is 5.
    assert_eq!(DeterministicRandom::new(-1.0).next(), 0.8964226141106337);
    assert_eq!(DeterministicRandom::new(4_294_967_296.0 + 5.0).next(), 0.6897749109193683);
    assert_eq!(DeterministicRandom::new(5.0).next(), 0.6897749109193683);
    assert_eq!(DeterministicRandom::new(f64::NAN).next(), DeterministicRandom::new(0.0).next());
    assert_eq!(DeterministicRandom::new(5.9).next(), DeterministicRandom::new(5.0).next());
    assert_eq!(to_uint32(-1.5), 4_294_967_295);
}

#[test]
fn normal_draws_follow_box_muller() {
    // The TypeScript gives 2.759372987028844 and -0.06805135650735404 for seed 7. The cosine is the
    // platform's, so compare to 1e-12 instead of to the last bit.
    let mut random = DeterministicRandom::new(7.0);
    assert!((random.normal() - 2.759372987028844).abs() < 1e-12);
    assert!((random.normal() - -0.06805135650735404).abs() < 1e-12);
}

#[test]
fn draws_stay_in_the_unit_interval_and_the_streams_of_two_seeds_differ() {
    let mut first = DeterministicRandom::new(123.0);
    let mut second = DeterministicRandom::new(124.0);
    let mut equal = 0;
    for _ in 0..1000 {
        let (a, b) = (first.next(), second.next());
        assert!((0.0..1.0).contains(&a) && (0.0..1.0).contains(&b));
        equal += usize::from(a == b);
    }
    assert_eq!(equal, 0);
}

// ---------------------------------------------------------------------------------------------
// Wilson interval and helpers
// ---------------------------------------------------------------------------------------------

#[test]
fn wilson_interval_matches_the_typescript_values() {
    // JSON.stringify(wilsonInterval(...)) of the TypeScript.
    assert_eq!(wilson_interval(5.0, 100.0, 0.95), LowHigh { low: 0.021543679140429185, high: 0.11175046929755608 });
    assert_eq!(wilson_interval(0.0, 10.0, 0.95), LowHigh { low: 0.0, high: 0.27753280018619253 });
    assert_eq!(wilson_interval(10.0, 10.0, 0.9), LowHigh { low: 0.7870580302870267, high: 1.0 });
}

#[test]
fn wilson_interval_without_samples_is_the_whole_unit_interval() {
    assert_eq!(wilson_interval(1.0, 0.0, 0.95), LowHigh { low: 0.0, high: 1.0 });
    assert_eq!(wilson_interval(0.0, -3.0, 0.95), LowHigh { low: 0.0, high: 1.0 });
}

#[test]
fn wilson_interval_is_clamped_to_the_unit_interval_and_widens_with_confidence() {
    let narrow = wilson_interval(30.0, 100.0, 0.8);
    let wide = wilson_interval(30.0, 100.0, 0.99);
    assert!(wide.low < narrow.low && wide.high > narrow.high);
    assert!(narrow.low <= 0.3 && 0.3 <= narrow.high);
    let edge = wilson_interval(100.0, 100.0, 0.999);
    assert_eq!(edge.high, 1.0);
}

#[test]
fn javascript_max_and_min_propagate_nan_and_order_signed_zeros() {
    assert!(js_max(f64::NAN, 1.0).is_nan() && js_max(1.0, f64::NAN).is_nan());
    assert!(js_min(f64::NAN, 1.0).is_nan() && js_min(1.0, f64::NAN).is_nan());
    assert!(js_max(-0.0, 0.0).is_sign_positive() && js_max(0.0, -0.0).is_sign_positive());
    assert!(js_min(-0.0, 0.0).is_sign_negative() && js_min(0.0, -0.0).is_sign_negative());
    assert_eq!((js_max(1.0, 2.0), js_min(1.0, 2.0)), (2.0, 1.0));
}

#[test]
fn the_numeric_sort_comparator_treats_nan_as_equal() {
    assert_eq!(numeric_order(1.0, 2.0), Ordering::Less);
    assert_eq!(numeric_order(2.0, 1.0), Ordering::Greater);
    assert_eq!(numeric_order(f64::NAN, 1.0), Ordering::Equal);
    assert_eq!(numeric_order(f64::INFINITY, f64::INFINITY), Ordering::Equal);
}

#[test]
fn identifier_names_sort_like_the_en_collation() {
    assert_eq!(locale_compare("a_", "a1"), Ordering::Less);
    assert_eq!(locale_compare("a1", "aa"), Ordering::Less);
    assert_eq!(locale_compare("ab", "aB"), Ordering::Less);
    assert_eq!(locale_compare("aB", "ac"), Ordering::Less);
    assert_eq!(locale_compare("variable.a", "variable.b"), Ordering::Less);
    assert_eq!(locale_compare("same", "same"), Ordering::Equal);
    // Code units would put "B" (0x42) before "a" (0x61).
    assert_eq!(locale_compare("a", "B"), Ordering::Less);
}

// ---------------------------------------------------------------------------------------------
// Values computed by the TypeScript functions (recorded in `testdata/sampling_vectors.json`)
// ---------------------------------------------------------------------------------------------

type Routine = fn(f64) -> f64;

#[test]
fn fdlibm_routines_give_the_values_of_math_log_exp_and_log1p() {
    let vectors = vectors();
    for (name, routine) in [("log", fdlibm::log as Routine), ("exp", fdlibm::exp), ("log1p", fdlibm::log1p)] {
        for pair in vectors["math"][name].as_array().expect("pairs") {
            let (x, expected) = (number(&pair[0]), number(&pair[1]));
            assert_eq!(routine(x).to_bits(), expected.to_bits(), "{name}({x:e})");
        }
    }
    assert!(fdlibm::log(-1.0).is_nan());
    assert_eq!(fdlibm::log(0.0), f64::NEG_INFINITY);
    assert_eq!(fdlibm::exp(f64::NEG_INFINITY), 0.0);
    assert_eq!(fdlibm::exp(710.0), f64::INFINITY);
    assert_eq!(fdlibm::log1p(-1.0), f64::NEG_INFINITY);
    assert!(fdlibm::log1p(-2.0).is_nan());
}

#[test]
fn mixed_unit_matches_the_typescript_hash() {
    for row in vectors()["mixed"].as_array().expect("rows") {
        let (seed, sample, expected) = (number(&row[0]), number(&row[1]), number(&row[2]));
        assert_eq!(mixed_unit(seed as u32, sample as u64), expected, "seed {seed} sample {sample}");
    }
}

#[test]
fn the_normal_quantile_and_cdf_match_the_typescript_values() {
    let vectors = vectors();
    for row in vectors["inv"].as_array().expect("rows") {
        let (p, expected) = (number(&row[0]), number(&row[1]));
        assert_eq!(inverse_normal(p), expected, "inverseNormal({p})");
    }
    for row in vectors["cdf"].as_array().expect("rows") {
        let (x, expected) = (number(&row[0]), number(&row[1]));
        assert_eq!(normal_cdf(x), expected, "normalCdf({x})");
    }
    // The two halves of the quantile are mirror images and the centre is zero.
    assert_eq!(inverse_normal(0.5), 0.0);
    assert!((inverse_normal(0.2) + inverse_normal(0.8)).abs() < 1e-12);
}

#[test]
fn quantiles_and_order_statistic_intervals_match_the_typescript_values() {
    let sorted = [1.0, 2.0, 2.0, 3.0, 5.0, 8.0, 13.0, 21.0, 34.0, 55.0, 89.0];
    for row in vectors()["quantile"].as_array().expect("rows") {
        let probability = number(&row[0]);
        assert_eq!(quantile(&sorted, probability), number(&row[1]), "quantile {probability}");
        let interval = order_statistic_interval(&sorted, probability, 0.95);
        assert_eq!((interval.low, interval.high), (number(&row[2]["low"]), number(&row[2]["high"])), "interval {probability}");
    }
    assert!(quantile(&[], 0.5).is_nan());
    let empty = order_statistic_interval(&[], 0.5, 0.95);
    assert!(empty.low.is_nan() && empty.high.is_nan());
}

#[test]
fn mtth_waits_match_the_typescript_values() {
    for row in vectors()["wait"].as_array().expect("rows") {
        let expected = row[2].as_f64();
        assert_eq!(sampled_mtth_wait_days(number(&row[0]), number(&row[1])), expected, "{row}");
    }
    assert_eq!(sampled_mtth_wait_days(f64::INFINITY, 0.5), None);
    assert_eq!(sampled_mtth_wait_days(f64::NAN, 0.5), None);
}

#[test]
fn the_greatest_common_divisor_matches_the_typescript_values() {
    for row in vectors()["gcd"].as_array().expect("rows") {
        assert_eq!(greatest_common_divisor(number(&row[0]), number(&row[1])), number(&row[2]), "{row}");
    }
}

#[test]
fn cholesky_factors_valid_matrices_and_refuses_the_others() {
    let vectors = vectors();
    let to_matrix = |value: &Value| -> Vec<Vec<f64>> {
        value.as_array().expect("rows").iter().map(|row| row.as_array().expect("row").iter().map(number).collect()).collect()
    };
    let chol = vectors["chol"].as_array().expect("cases");
    assert!(chol[0].is_null());
    assert_eq!(cholesky(&[vec![1.0, 0.9, 0.9], vec![0.9, 1.0, -0.9], vec![0.9, -0.9, 1.0]]), None);
    assert_eq!(cholesky(&[vec![1.0, 0.5], vec![0.5, 1.0]]), Some(to_matrix(&chol[1])));
    assert_eq!(cholesky(&[vec![1.0, 1.0], vec![1.0, 1.0]]), Some(to_matrix(&chol[2])));
    // A zero pivot below the diagonal cannot be divided by.
    assert!(chol[3].is_null());
    assert_eq!(cholesky(&[vec![0.0, 0.0], vec![0.0, 1.0]]), None);
}

#[test]
fn distributions_are_sampled_like_the_typescript() {
    for row in vectors()["dist"].as_array().expect("rows") {
        let distribution: Distribution = serde_json::from_value(row[0].clone()).expect("distribution");
        let sampled = sample_distribution(&distribution, number(&row[1]), number(&row[2]));
        match &row[3] {
            Value::String(marker) if marker == "__undefined__" => assert_eq!(sampled, None, "{row}"),
            expected => {
                let sampled = sampled.unwrap_or_else(|| panic!("{row}: undefined"));
                assert_same_json(&serde_json::to_value(&sampled).expect("scalar"), expected, &row[0].to_string());
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Sampling plans
// ---------------------------------------------------------------------------------------------

fn plan_for(scenario_json: Value, samples: u64, method: SamplingMethod) -> (ContinuousPlan, Vec<Unresolved>) {
    let scenario = scenarios(json!([scenario_json])).remove(0);
    let mut random = DeterministicRandom::new(77.0);
    let mut unresolved = Vec::new();
    let plan = continuous_samples(&scenario, samples, method, &mut random, &mut unresolved);
    (plan, unresolved)
}

#[test]
fn latin_hypercube_covers_every_stratum_exactly_once() {
    let samples = 60u64;
    let (plan, _) = plan_for(
        json!({ "id": "s", "state": {}, "uncertainInputs": [{ "path": "a", "range": { "min": 0, "max": 1 } }, { "path": "b", "range": { "min": 0, "max": 1 } }] }),
        samples,
        SamplingMethod::LatinHypercube,
    );
    for path in ["a", "b"] {
        let mut strata: Vec<u64> = (0..samples).map(|sample| (plan.draw(sample)[path] * samples as f64).floor() as u64).collect();
        strata.sort_unstable();
        assert_eq!(strata, (0..samples).collect::<Vec<_>>(), "{path}");
    }
}

#[test]
fn pseudo_random_sampling_does_not_stratify() {
    let samples = 60u64;
    let (plan, _) = plan_for(
        json!({ "id": "s", "state": {}, "uncertainInputs": [{ "path": "a", "range": { "min": 0, "max": 1 } }] }),
        samples,
        SamplingMethod::PseudoRandom,
    );
    let mut strata: Vec<u64> = (0..samples).map(|sample| (plan.draw(sample)["a"] * samples as f64).floor() as u64).collect();
    strata.sort_unstable();
    assert_ne!(strata, (0..samples).collect::<Vec<_>>());
}

#[test]
fn discrete_inputs_are_not_planned_and_unsupported_correlations_are_reported_once() {
    let (plan, unresolved) = plan_for(
        json!({
            "id": "s", "state": {},
            "uncertainInputs": [{ "path": "a", "distribution": { "kind": "categorical", "values": [1, 2] } }, { "path": "b", "alternatives": [1, 2] }],
            "correlations": [{ "left": "a", "right": "b", "coefficient": 0.4 }, { "left": "a", "right": "b", "coefficient": 0.4 }]
        }),
        10,
        SamplingMethod::LatinHypercube,
    );
    assert!(plan.paths.is_empty());
    let codes: Vec<&str> = unresolved.iter().map(|item| item.code.as_str()).collect();
    assert_eq!(codes, ["CATEGORICAL_CORRELATION_UNSUPPORTED", "CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY"]);
    assert_eq!(unresolved[0].details.as_ref().map(|details| details["left"].clone()), Some(json!("a")));
}

#[test]
fn a_valid_correlation_pulls_the_draws_together_and_an_invalid_one_is_reported() {
    let continuous = |coefficient: f64| {
        json!({
            "id": "s", "state": {},
            "uncertainInputs": [{ "path": "a", "range": { "min": 0, "max": 1 } }, { "path": "b", "range": { "min": 0, "max": 1 } }],
            "correlations": [{ "left": "a", "right": "b", "coefficient": coefficient }]
        })
    };
    let (plan, unresolved) = plan_for(continuous(0.95), 400, SamplingMethod::LatinHypercube);
    assert!(unresolved.is_empty() && plan.decomposition.is_some());
    let close = (0..400).filter(|sample| {
        let draw = plan.draw(*sample);
        (draw["a"] - draw["b"]).abs() < 0.2
    });
    assert!(close.count() > 300);
    let (plan, unresolved) = plan_for(continuous(1.5), 400, SamplingMethod::LatinHypercube);
    assert!(plan.decomposition.is_none());
    let codes: Vec<&str> = unresolved.iter().map(|item| item.code.as_str()).collect();
    assert_eq!(codes, ["CORRELATION_MATRIX_INVALID", "CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY"]);
    assert_eq!(unresolved[0].message, "Scenario s correlation matrix is not positive semidefinite");
}

#[test]
fn sampled_scenarios_clear_the_uncertain_inputs_and_record_invalid_distributions_once() {
    let scenario = scenarios(json!([{ "id": "s", "state": { "keep": 1 }, "uncertainInputs": [
        { "path": "x", "distribution": { "kind": "uniform", "min": 1 } },
        { "path": "y", "alternatives": [] },
        { "path": "z", "alternatives": ["only"] }
    ] }]))
    .remove(0);
    let mut random = DeterministicRandom::new(3.0);
    let mut unresolved = Vec::new();
    for _ in 0..3 {
        let sampled = sampled_scenario(&scenario, &HashMap::new(), &mut random, &mut unresolved);
        assert_eq!(sampled.uncertain_inputs, Some(Vec::new()));
        assert_eq!(sampled.state.get("z"), Some(&ScenarioValue::Scalar(ScenarioScalar::Text("only".to_string()))));
        assert!(!sampled.state.contains_key("x") && !sampled.state.contains_key("y"));
    }
    let paths: Vec<&str> = unresolved.iter().filter_map(|item| item.path.as_deref()).collect();
    assert_eq!(paths, ["x", "y"]);
    assert_eq!(unresolved[0].message, "Distribution parameters for x are incomplete or invalid");
}

// ---------------------------------------------------------------------------------------------
// Whole simulations: the cases of `tests/unit/probability.test.ts`
// ---------------------------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn simulate(
    adapter: AdapterId,
    source: &SourceInput,
    pool: &[&str],
    scenario_list: Value,
    samples: u64,
    seed: f64,
    confidence: f64,
    method: SamplingMethod,
) -> SimulationResult {
    let pool: Vec<String> = pool.iter().map(|id| (*id).to_string()).collect();
    let list = scenarios(scenario_list);
    with_surface(Vec::new(), adapter, source, &pool, |surface, definitions| {
        simulate_surface(surface, &list, definitions, samples, seed, confidence, method, 20.0, &|| false)
    })
    .expect("not cancelled")
}

const DIRECT: &str = "random = { chance = variable.chance }";

#[test]
fn mtth_timing_quantiles_are_reproducible_with_order_statistic_uncertainty() {
    let source = inline("country_event = { id = timing.1 mean_time_to_happen = { days = 10 } option = { name = timing.1.a } }");
    let run = || {
        simulate(
            AdapterId::EventMeanTimeToHappen,
            &source,
            &[],
            json!([{ "id": "baseline", "state": {} }]),
            20_000,
            771.0,
            0.95,
            SamplingMethod::LatinHypercube,
        )
    };
    let (first, second) = (run(), run());
    assert_eq!(first, second);
    let summary = &first.summaries[0];
    assert_eq!(summary.sampling_method, SamplingMethod::LatinHypercube);
    let timing = &summary.candidates[0];
    assert_eq!((timing.timing_sample_count, timing.timing_evaluations), (Some(20_000.0), Some(20_000.0)));
    assert_eq!(timing.timing_method.as_deref(), Some("sampled_discrete_daily_hazard"));
    assert_eq!(timing.timing_confidence_method.as_deref(), Some("normal_order_statistic"));
    assert_eq!(timing.timing_reservoir_capacity, Some(100_000.0));
    let (quantiles, intervals) = (timing.timing_quantiles_days.as_ref().expect("quantiles"), timing.timing_quantile_intervals.as_ref().expect("intervals"));
    assert!((quantiles.p50 - 10.0).abs() < 0.5);
    assert!(intervals.p50.low <= quantiles.p50 && intervals.p50.high >= quantiles.p50);
    // The event is selected by no rule, so there is no frequency to report.
    assert_eq!((timing.frequency, timing.confidence_interval, timing.observed_selections), (None, None, None));
}

#[test]
fn a_missing_scenario_input_is_sampled_deterministically_from_a_categorical_distribution() {
    let source = inline(
        "country_event = {\n id = sample.3\n option = { name = sample.3.a ai_chance = { base = 1 modifier = { factor = 5 has_war = yes } } }\n option = { name = sample.3.b ai_chance = { base = 2 } }\n}",
    );
    let request = json!([{ "id": "sampled", "state": {}, "uncertainInputs": [{ "path": "has_war", "distribution": { "kind": "categorical", "values": [true, false], "probabilities": [0.4, 0.6] } }] }]);
    let first = simulate(AdapterId::EventOptionAiChance, &source, &[], request.clone(), 10_000, 90210.0, 0.95, SamplingMethod::LatinHypercube);
    let second = simulate(AdapterId::EventOptionAiChance, &source, &[], request, 10_000, 90210.0, 0.95, SamplingMethod::LatinHypercube);
    assert_eq!(first, second);
    assert!(first.summaries[0].candidates[0].frequency.expect("frequency") > 0.3);
}

#[test]
fn continuous_correlations_are_supported_and_categorical_or_invalid_ones_are_reported() {
    let source = inline(DIRECT);
    let run = |scenario: Value| simulate(AdapterId::DirectRandom, &source, &[], json!([scenario]), 2_000, 614.0, 0.95, SamplingMethod::LatinHypercube);
    let normal = |path: &str, mean: f64, stddev: f64| json!({ "path": path, "distribution": { "kind": "normal", "mean": mean, "stddev": stddev } });
    let continuous = run(json!({
        "id": "continuous", "state": {},
        "uncertainInputs": [normal("variable.chance", 50.0, 5.0), normal("variable.peer", 0.0, 1.0)],
        "correlations": [{ "left": "variable.chance", "right": "variable.peer", "coefficient": 0.75 }]
    }));
    assert_eq!(continuous.unresolved, Vec::<Unresolved>::new());
    assert_eq!(continuous.summaries[0].sampling_method, SamplingMethod::LatinHypercube);
    assert!((continuous.summaries[0].candidates[0].raw_mean.expect("mean") - 50.0).abs() < 0.5);
    let importance = continuous.summaries[0].global_importance.iter().find(|item| item.path == "variable.chance").expect("importance");
    assert!(importance.score > 0.99);

    let categorical = run(json!({
        "id": "categorical", "state": {},
        "uncertainInputs": [{ "path": "variable.chance", "distribution": { "kind": "categorical", "values": [25, 75] } }],
        "correlations": [{ "left": "variable.chance", "right": "variable.peer", "coefficient": 0.5 }]
    }));
    let codes: Vec<&str> = categorical.unresolved.iter().map(|item| item.code.as_str()).collect();
    assert!(codes.contains(&"CATEGORICAL_CORRELATION_UNSUPPORTED") && codes.contains(&"CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY"));

    let invalid = run(json!({
        "id": "invalid", "state": {},
        "uncertainInputs": [normal("variable.chance", 50.0, 5.0), normal("variable.peer", 0.0, 1.0), normal("variable.third", 0.0, 1.0)],
        "correlations": [
            { "left": "variable.chance", "right": "variable.peer", "coefficient": 0.9 },
            { "left": "variable.chance", "right": "variable.third", "coefficient": 0.9 },
            { "left": "variable.peer", "right": "variable.third", "coefficient": -0.9 }
        ]
    }));
    let codes: Vec<&str> = invalid.unresolved.iter().map(|item| item.code.as_str()).collect();
    assert!(codes.contains(&"CORRELATION_MATRIX_INVALID") && codes.contains(&"CORRELATED_INPUTS_SAMPLED_INDEPENDENTLY"));
}

#[test]
fn numeric_ranges_are_stratified_and_declared_correlations_keep_their_direction() {
    let range = simulate(
        AdapterId::DirectRandom,
        &inline(DIRECT),
        &[],
        json!([{ "id": "range", "state": {}, "uncertainInputs": [{ "path": "variable.chance", "range": { "min": 0, "max": 100 } }] }]),
        100,
        88.0,
        0.95,
        SamplingMethod::LatinHypercube,
    );
    assert!((range.summaries[0].candidates[0].raw_mean.expect("mean") - 50.0).abs() < 0.05);

    let source = inline(
        "country_event = {\n id = correlation.1\n option = {\n  name = correlation.1.a\n  ai_chance = {\n   base = variable.left\n   modifier = {\n    factor = 2\n    check_variable = { var = peer value = 0 compare = greater_than }\n   }\n  }\n }\n option = { name = correlation.1.b ai_chance = { base = 100 } }\n}",
    );
    let analyse = |coefficient: f64| {
        simulate(
            AdapterId::EventOptionAiChance,
            &source,
            &[],
            json!([{ "id": "sampled", "state": {}, "uncertainInputs": [
                { "path": "variable.left", "distribution": { "kind": "normal", "mean": 50, "stddev": 10 } },
                { "path": "variable.peer", "distribution": { "kind": "normal", "mean": 0, "stddev": 1 } }
            ], "correlations": [{ "left": "variable.left", "right": "variable.peer", "coefficient": coefficient }] }]),
            20_000,
            991.0,
            0.95,
            SamplingMethod::LatinHypercube,
        )
    };
    let positive = analyse(0.9).summaries[0].candidates[0].raw_mean.expect("mean");
    let negative = analyse(-0.9).summaries[0].candidates[0].raw_mean.expect("mean");
    assert!(positive > negative + 5.0, "{positive} against {negative}");
}

#[test]
fn a_focus_pool_without_declared_external_factors_reports_no_selection_frequency() {
    let source = inline("focus_tree = { id = sample focus = { id = first ai_will_do = { factor = 1 } } focus = { id = second ai_will_do = { factor = 2 } } }");
    let result = simulate(
        AdapterId::NationalFocusAiWillDo,
        &source,
        &["first", "second"],
        json!([{ "id": "baseline", "state": {} }]),
        1_000,
        17.0,
        0.95,
        SamplingMethod::LatinHypercube,
    );
    assert!(result.summaries[0].candidates.iter().all(|candidate| candidate.frequency.is_none()));
    assert!(result.summaries[0].candidates.iter().all(|candidate| candidate.eligibility_frequency == 1.0));
}

#[test]
fn a_declared_complete_focus_pool_reports_the_score_race_frequencies() {
    let source = inline("focus_tree = { id = sample focus = { id = first ai_will_do = { factor = 1 } } focus = { id = second ai_will_do = { factor = 2 } } }");
    let result = simulate(
        AdapterId::NationalFocusAiWillDo,
        &source,
        &["first", "second"],
        json!([{ "id": "baseline", "state": { "focus.external_factors_complete": true } }]),
        4_000,
        17.0,
        0.95,
        SamplingMethod::LatinHypercube,
    );
    let candidates = &result.summaries[0].candidates;
    // Two independent U(0, w) draws: weight 1 wins with probability 1/4.
    assert!((candidates[0].frequency.expect("frequency") - 0.25).abs() < 0.03);
    assert!((candidates[1].frequency.expect("frequency") - 0.75).abs() < 0.03);
    let observed: f64 = candidates.iter().map(|candidate| candidate.observed_selections.expect("count")).sum();
    assert_eq!(observed, 4_000.0);
    let interval = candidates[0].confidence_interval.expect("interval");
    assert!(interval.low < 0.25 && 0.25 < interval.high);
}

#[test]
fn simulations_are_cancelled_from_the_first_sample_and_only_when_asked() {
    let source = inline(DIRECT);
    let list = scenarios(json!([{ "id": "s", "state": { "variable.chance": 5 } }]));
    let run = |cancelled: &dyn Fn() -> bool, samples: u64| {
        with_surface(Vec::new(), AdapterId::DirectRandom, &source, &[], |surface, definitions| {
            simulate_surface(surface, &list, definitions, samples, 1.0, 0.95, SamplingMethod::LatinHypercube, 20.0, cancelled)
        })
    };
    assert_eq!(run(&|| true, 10), Err(Cancelled));
    assert!(run(&|| false, 10).is_ok());
    // The flag is read every 4096 samples: a request raised later is seen at the next multiple.
    let calls = std::cell::Cell::new(0u32);
    let late = || {
        calls.set(calls.get() + 1);
        calls.get() > 1
    };
    assert_eq!(run(&late, 5_000), Err(Cancelled));
    assert_eq!(calls.get(), 2);
}

#[test]
fn every_scenario_gets_its_own_seed_and_a_tenth_of_the_budget_is_not_assumed() {
    let source = inline(DIRECT);
    let result = simulate(
        AdapterId::DirectRandom,
        &source,
        &[],
        json!([{ "id": "one", "state": { "variable.chance": 25 } }, { "id": "two", "state": { "variable.chance": 25 } }]),
        200,
        100.0,
        0.9,
        SamplingMethod::PseudoRandom,
    );
    let seeds: Vec<f64> = result.summaries.iter().map(|summary| summary.seed).collect();
    assert_eq!(seeds, [100.0, 1_000_103.0]);
    let (first, second) = (&result.summaries[0].candidates[0], &result.summaries[1].candidates[0]);
    assert_ne!(first.observed_selections, second.observed_selections);
    assert_eq!(result.summaries[0].rng, "mulberry32");
    assert_eq!(result.summaries[0].convergence.first_half_samples, 100.0);
}

#[test]
fn rare_outcomes_are_reported_once_with_their_counts() {
    let source =
        inline("country_event = { id = rare.1 option = { name = rare.1.a ai_chance = { base = 3 } } option = { name = rare.1.b ai_chance = { base = 97 } } }");
    let result =
        simulate(AdapterId::EventOptionAiChance, &source, &[], json!([{ "id": "baseline", "state": {} }]), 400, 21.0, 0.95, SamplingMethod::LatinHypercube);
    let rare: Vec<&Unresolved> = result.unresolved.iter().filter(|item| item.code == "MONTE_CARLO_RARE_OUTCOME_UNRESOLVED").collect();
    assert_eq!(rare.len(), 1);
    assert_eq!(rare[0].candidate_id.as_deref(), Some("rare.1.a"));
    let observed = result.summaries[0].candidates[0].observed_selections.expect("count");
    assert_eq!(rare[0].message, format!("rare.1.a was observed only {observed} time(s); the sampled frequency is not stable at the requested precision"));
}

// ---------------------------------------------------------------------------------------------
// Recorded output of the TypeScript analyzer
// ---------------------------------------------------------------------------------------------

recorded!(
    sim_mtth_lhs,
    sim_mtth_modifier_pressure,
    sim_categorical,
    sim_correlated_normal,
    sim_categorical_correlation,
    sim_invalid_matrix,
    sim_lhs_range,
    sim_pseudo_random_range,
    sim_correlation_direction_positive,
    sim_correlation_direction_negative,
    sim_focus_external_missing,
    sim_focus_uniform_race,
    sim_distributions,
    sim_invalid_distribution,
    sim_two_scenarios,
    sim_rare_outcome,
    sim_random_list,
);
