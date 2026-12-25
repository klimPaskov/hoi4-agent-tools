# Provenance: hoi4-impact

Sources this crate adapts, one row per adapted file. Commit `ef3d2215` is the TypeScript tree the packet started from (branch `claude/port-p7-probability`).

| Rust file                                                               | Adapted from                                                                                                    | Commit     |
| ----------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- | ---------- |
| `src/impact.rs`                                                         | `src/hoi4_agent_tools/impact/service.ts` (`ImpactAnalyzer.inspect`)                                             | `ef3d2215` |
| `src/graph.rs`                                                          | `src/hoi4_agent_tools/core/impact-graph.ts`, `core/impact-comparison.ts`                                        | `ef3d2215` |
| `src/semantic.rs`                                                       | `src/hoi4_agent_tools/core/impact-semantic.ts`                                                                  | `ef3d2215` |
| `src/suites.rs`                                                         | `src/hoi4_agent_tools/core/impact-graph.ts` (scenario suite references)                                         | `ef3d2215` |
| `src/package.rs`                                                        | `src/hoi4_agent_tools/package-check/service.ts` (`PackageAnalyzer.check`)                                       | `ef3d2215` |
| `src/mechanic.rs`                                                       | `src/hoi4_agent_tools/mechanic/service.ts`, `mechanic/source.ts`, `mechanic/assertions.ts`                      | `ef3d2215` |
| `src/interpreter.rs`                                                    | `src/hoi4_agent_tools/mechanic/interpreter.ts`, `core/scenario-model.ts`                                        | `ef3d2215` |
| `src/model.rs`                                                          | `src/hoi4_agent_tools/schemas/scenarios.ts`, `schemas/analysis.ts`, `core/condition-schema.ts` (zod validation) | `ef3d2215` |
| `src/overlay.rs`                                                        | `src/hoi4_agent_tools/core/proposed-source.ts`                                                                  | `ef3d2215` |
| `src/suggestions.rs`                                                    | copy of `engine/crates/decision/src/suggestions.rs` (nearest names)                                             | `ef3d2215` |
| `src/artifact.rs`, `src/wire.rs`, `src/workspace.rs`, `src/snapshot.rs` | `src/hoi4_agent_tools/core/engine.ts`, `core/artifacts.ts`, `core/service-result.ts`                            | `ef3d2215` |
