# Provenance: hoi4-conditions

Owned by packet P8 after the P7 pull request that created it. One row per adapted file.

| Rust file         | Adapted from                                                                                              | Commit     |
| ----------------- | --------------------------------------------------------------------------------------------------------- | ---------- |
| `src/model.rs`    | `probability/model.ts` (scenario, scope, provenance types), `core/condition-model.ts`                     | `a21e67d8` |
| `src/rational.rs` | `probability/rational.ts`                                                                                 | `a21e67d8` |
| `src/pos.rs`      | copy of `engine/crates/tech/src/pos.rs` (`createSourceLineIndex`, `positionAt` of `core/source/lexer.ts`) | `fc88d04`  |
| `src/corpus.rs`   | new, adapted from no TypeScript file                                                                      |            |
| `src/shared.rs`   | new, adapted from no TypeScript file (cross-call cache of texts and parsed documents)                     |            |
