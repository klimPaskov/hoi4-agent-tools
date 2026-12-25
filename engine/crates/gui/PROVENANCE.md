# Provenance: hoi4-gui

Sources this crate adapts, one row per adapted file. The commit is the Agent Tools `main` the packet branched from.

| Rust file                    | Adapted from                                                                                                                  | Commit   |
| ---------------------------- | ----------------------------------------------------------------------------------------------------------------------------- | -------- |
| `src/limits.rs`              | `src/hoi4_agent_tools/gui/limits.ts`                                                                                          | b55a8aad |
| `src/budget.rs`              | `src/hoi4_agent_tools/core/render-budget.ts`                                                                                  | b55a8aad |
| `src/error.rs`               | `ServiceError` of `src/hoi4_agent_tools/core/result.ts`                                                                       | b55a8aad |
| `src/types.rs`               | `src/hoi4_agent_tools/gui/types.ts`                                                                                           | b55a8aad |
| `src/jsfmt.rs`               | JavaScript number printing and `Math.round`, as the renderer's template strings use them                                      | b55a8aad |
| `src/tooltext.rs`            | the interface of `DeterministicSvgTextRenderer` in `src/hoi4_agent_tools/core/svg-text.ts`                                    | b55a8aad |
| `src/svg.rs`                 | `src/hoi4_agent_tools/gui/renderer.ts` (SVG half)                                                                             | b55a8aad |
| `src/renderer.rs`            | `renderGuiScene` and `compareGuiImages` of `gui/renderer.ts`, `comparePngImages` of `core/image-diff.ts`                      | b55a8aad |
| `src/raster.rs`              | the sharp calls of `gui/renderer.ts` and `core/image-diff.ts`, with `resvg` in place of sharp                                 | b55a8aad |
| `src/inspection_artifact.rs` | `src/hoi4_agent_tools/gui/inspection-artifact.ts`                                                                             | b55a8aad |
| `src/shader.rs`              | `src/hoi4_agent_tools/gui/shader.ts`                                                                                          | b55a8aad |
| `src/scenario.rs`            | `src/hoi4_agent_tools/gui/scenario.ts`, `GuiScenarioDateSchema` and `ConditionControlMapSchema` of `core/condition-schema.ts` | b55a8aad |
| `src/animation_manifest.rs`  | `src/hoi4_agent_tools/gui/animation-manifest.ts`                                                                              | b55a8aad |
| `src/source_graph.rs`        | `src/hoi4_agent_tools/gui/source-graph.ts`                                                                                    | 2be6b32  |
| `src/engine_keys.rs`         | `src/hoi4_agent_tools/gui/engine-keys.ts`                                                                                     | 2be6b32  |
| `src/native_state.rs`        | `src/hoi4_agent_tools/gui/native-state.ts`                                                                                    | 2be6b32  |
| `src/font_catalog.rs`        | `src/hoi4_agent_tools/gui/font-catalog.ts`                                                                                    | 2be6b32  |
| `src/bmfont.rs`              | `parseBmFont` of `src/hoi4_agent_tools/gui/assets.ts`                                                                         | 2be6b32  |
| `src/ops.rs`                 | new: `gui.source_graph` for the parity test                                                                                   | 2be6b32  |
| `tests/fixtures/*`           | written by `scripts/gui-svg-fixture.ts` from the TypeScript renderer; synthetic                                               | b55a8aad |
