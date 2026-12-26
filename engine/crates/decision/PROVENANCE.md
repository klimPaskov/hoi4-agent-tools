# Provenance: hoi4-decision

| Rust file                                                                                          | Adapted from                                                                                                                | Commit     |
| -------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `src/inventory.rs`                                                                                 | `decision/source-inventory.ts`                                                                                              | `a21e67d8` |
| `src/index.rs`                                                                                     | `core/index.ts` (`walkBlock`, `finalize`) through the engine's `symbol_index/walk.rs`, and the `findAll` and `find` lookups | `a21e67d8` |
| `src/evaluation.rs`                                                                                | `decision/evaluation.ts`                                                                                                    | `a21e67d8` |
| `src/cost.rs`                                                                                      | `decision/cost.ts`                                                                                                          | `a21e67d8` |
| `src/lifecycle.rs`                                                                                 | `decision/lifecycle.ts`                                                                                                     | `a21e67d8` |
| `src/comparison.rs`                                                                                | `decision/comparison.ts`                                                                                                    | `a21e67d8` |
| `src/service.rs`                                                                                   | `decision/service.ts` (`scopedInventory`, request checks, scenario mapping, analysis and counts)                            | `a21e67d8` |
| `src/suggestions.rs`                                                                               | `reference/suggestions.ts` (`nearestNames`)                                                                                 | `a21e67d8` |
| `src/snapshot.rs`, `src/shim.rs`, `src/refusal.rs`, `src/testing.rs`, `src/tests.rs`, `src/ops.rs` | new, adapted from no TypeScript file                                                                                        |            |

`decision/ai.ts` (probability weight analysis), the report artifact and the writers stay in TypeScript.
