# Provenance: hoi4-probability

The shared scenario model, condition evaluator, scenario state, definitions, rational arithmetic, positions and the file corpus are in `hoi4-conditions` (its own `PROVENANCE.md`).

| Rust file | Adapted from | Commit |
| --- | --- | --- |
| `src/model.rs`, `src/summaries.rs` | `probability/model.ts` (types) | `a21e67d8` |
| `src/adapters.rs` | `probability/adapters.ts`, `AdapterDescriptor` of `probability/model.ts` | `a21e67d8` |
| `src/source_analysis.rs` | `probability/source-analysis.ts`, and `resolveSourceBackedAdapter`, `missingScenarioInputs`, `blockingInspectionUnresolved` of `probability/service.ts` | `a21e67d8` |
| `src/value_eval.rs` | `probability/value-evaluator.ts` | `a21e67d8` |
| `src/scope_pools.rs` | `probability/scope-pools.ts` | `a21e67d8` |
| `src/evaluation.rs` | `probability/evaluation.ts` | `a21e67d8` |
| `src/sweep.rs` | `probability/sweep.ts` | `a21e67d8` |
| `src/simulation.rs` | `probability/simulation.ts` | `a21e67d8` |
| `src/sequence.rs` | `probability/sequence.ts` | `a21e67d8` |
| `src/compare.rs` | `probability/compare.ts` | `a21e67d8` |
| `src/custom_pool.rs` | `customPoolScenarios` and the surface of a manifest in `probability/service.ts` | `a21e67d8` |
| `src/ops.rs` | new, adapted from no TypeScript file | |
