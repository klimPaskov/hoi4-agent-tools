# Provenance: hoi4-focus-write

Sources this crate adapts, one row per adapted file (ADR 0091). All sources are in this repository under `src/hoi4_agent_tools/focus/`. Rows list the commit the port was read from.

| Rust file                             | Adapted from                                                                                          | Commit   |
| ------------------------------------- | ----------------------------------------------------------------------------------------------------- | -------- |
| `src/limits.rs`                       | `focus/limits.ts`                                                                                     | b55a8aad |
| `src/diagnostic_collector.rs`         | `core/diagnostic-collector.ts`                                                                        | b55a8aad |
| `src/model.rs`                        | `focus/model.ts`                                                                                      | b55a8aad |
| `src/geometry.rs`                     | `focus/geometry.ts`                                                                                   | b55a8aad |
| `src/native_effects.rs`               | `focus/native-effects.ts`                                                                             | b55a8aad |
| `src/importer.rs`                     | `focus/importer.ts`                                                                                   | b55a8aad |
| `src/planning.rs`                     | `focus/planning.ts`                                                                                   | b55a8aad |
| `src/layout.rs`                       | `focus/layout.ts`                                                                                     | b55a8aad |
| `src/lint.rs`                         | `focus/lint.ts`                                                                                       | b55a8aad |
| `src/change.rs`                       | `focus/service.ts` (`planChanges`, `planContinuousChanges`, before the artifacts and the transaction) | b55a8aad |
| `src/compact.rs`                      | `focus/compact.ts`                                                                                    | b55a8aad |
| `src/compiler.rs`                     | `focus/compiler.ts`                                                                                   | b55a8aad |
| `src/drift.rs`                        | `focus/drift.ts`                                                                                      | b55a8aad |
| `src/source_update.rs`                | `focus/source-update.ts`                                                                              | b55a8aad |
| `src/scenario.rs`                     | `focus/scenario.ts`                                                                                   | b55a8aad |
| `src/engine_layout.rs`                | `focus/engine-layout.ts`                                                                              | b55a8aad |
| `src/tool/support.rs`                 | `focus/tool-support.ts`, `core/domain-scan-patterns.ts` (`focusDomainScanPatterns`)                   | b55a8aad |
| `src/tool/presentation.rs`            | `focus/presentation.ts` (without icon decoding)                                                       | b55a8aad |
| `src/tool/focus_inspect.rs`           | `focus/tool-operations.ts` (`inspectFocus`, `filesForInspect`)                                        | b55a8aad |
| `src/tool/sources.rs`                 | new in the port                                                                                       |          |
| `src/quality/*.rs`                    | `focus/quality/*.ts` (all but `schematic.ts` and `inline-images.ts`)                                  | b55a8aad |
| `data/focus-quality-calibration.json` | `focus/quality/focus-quality-calibration.json` (byte-identical copy)                                  | b55a8aad |

Not yet ported: icon decoding of `presentation.ts`, `render.ts`, `continuous-render.ts`, `game-render.ts`, `game-view-output.ts`, `job-operations.ts`, `service.ts`, the render and rewrite parts of `tool-operations.ts`, `quality/schematic.ts`, `quality/inline-images.ts`.
