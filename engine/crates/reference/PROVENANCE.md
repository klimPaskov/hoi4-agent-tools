# Provenance: hoi4-reference

Sources this crate adapts, one row per adapted file. Every tool is an engine operation `tool.<name>` that takes the `ToolRequest` frame and answers the tool's `OperationResult`. Commit is the head of this repository when the port was written (see the pull request for the exact range).

| Rust file                     | Adapted from                                                                                                                                 | Commit     |
| ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `src/service.rs`              | `src/hoi4_agent_tools/reference/service.ts`                                                                                                  | b55a8aad   |
| `src/ranking.rs`              | `src/hoi4_agent_tools/reference/ranking.ts`                                                                                                  | b55a8aad   |
| `src/game_text.rs`            | `src/hoi4_agent_tools/reference/game-text.ts`                                                                                                | b55a8aad   |
| `src/docs_pack.rs`            | `src/hoi4_agent_tools/reference/docs-pack.ts` (installed-pack lookup)                                                                        | b55a8aad   |
| `src/known_mistakes.rs`       | `src/hoi4_agent_tools/reference/known-mistakes.ts` (`activeKnownMistakes`)                                                                   | b55a8aad   |
| `src/lines.rs`                | `src/hoi4_agent_tools/reference/lines.ts`                                                                                                    | b55a8aad   |
| `src/skills.rs`               | `src/hoi4_agent_tools/reference/skills.ts`, `schemas/skill.ts`                                                                               | b55a8aad   |
| `src/compat.rs`               | `src/hoi4_agent_tools/reference/compat.ts`, `compat-patch.ts`                                                                                | `1751fb71` |
| `src/mod_index.rs`            | `src/hoi4_agent_tools/reference/mod-index.ts`, `core/workspace.ts` (`readModDescriptor`)                                                     | b55a8aad   |
| `src/source_lookup.rs`        | `src/hoi4_agent_tools/reference/source-lookup.ts`, `source-locate.ts`, `source-navigation.ts`                                                | b55a8aad   |
| `src/scan.rs`                 | `src/hoi4_agent_tools/reference/mod-index.ts` (`modIndexEngineRequest`), `core/engine.ts` (`defaultPatterns`)                                | b55a8aad   |
| `src/clausewitz.rs`           | `src/hoi4_agent_tools/core/source/lexer.ts`, `parser.ts`                                                                                     | b55a8aad   |
| `src/inspect.rs`              | `src/hoi4_agent_tools/localisation/inspect.ts`, `ideas/inspect.ts`, `system/inspect.ts`, `reference/operations.ts` (result codes and checks) | b55a8aad   |
| `src/hse.rs`                  | `src/hoi4_agent_tools/reference/hse.ts`, `reference/service.ts` (`usesExtender`)                                                             | 163c7048   |
| `src/util.rs`, `src/paths.rs` | New in the all-Rust port (envelope, JavaScript string and number rules, `node:path` rules)                                                   | n/a        |
