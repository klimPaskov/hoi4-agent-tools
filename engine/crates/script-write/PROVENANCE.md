# Provenance: hoi4-script-write

Sources this crate adapts, one row per adapted file. All TypeScript sources are at commit `ef3d2215`.

| Rust file                 | Adapted from                                                                                                                                                                                                                                                        | Commit     |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| `src/source.rs`           | `src/hoi4_agent_tools/core/block-edit.ts` (`lineIndent`, `indentedBody`); `core/source/rewrite.ts` (`applyReplacements`); `core/source/encoding.ts` (`encodeSource`, `assertSourceEncodingPreserved`); `core/source/parser.ts` (`assignments`, `assertRewriteSafe`) | `ef3d2215` |
| `src/idea.rs`             | `src/hoi4_agent_tools/ideas/write-plan.ts` (`planIdeaWrite`, `planNewIdeaFile`, `ideaCategories`)                                                                                                                                                                   | `ef3d2215` |
| `src/character.rs`        | `src/hoi4_agent_tools/characters/write-plan.ts` (`planCharacterWrite`, `planNewCharacterFile`)                                                                                                                                                                      | `ef3d2215` |
| `src/decision.rs`         | `src/hoi4_agent_tools/decision/write-plan.ts` (`planDecisionWrite`, `planNewDecisionFile`, `decisionCategories`)                                                                                                                                                    | `ef3d2215` |
| `src/doctrine.rs`         | `src/hoi4_agent_tools/doctrine/write-plan.ts` (`planDoctrineWrite`, `planNewDoctrineFile`)                                                                                                                                                                          | `ef3d2215` |
| `src/tech.rs`             | `src/hoi4_agent_tools/technology/write-plan.ts` (`planTechWrite`, `planNewTechFile`)                                                                                                                                                                                | `ef3d2215` |
| `src/event.rs`            | `src/hoi4_agent_tools/event/write-plan.ts` (`planEventWrite`, `planNewEventFile`, `eventFileContents`)                                                                                                                                                              | `ef3d2215` |
| `src/common/`             | new in tutorial-path packet T3, adapted from no TypeScript file (`mod.rs` the descriptor-driven write path, `descriptor.rs` the kind table, `checks.rs` the per-kind checks)                                                                                        | n/a        |
| `src/history.rs`          | new in the parallel port, packet T1 (`set_top_level_scalar`, the shared one-line history edit of the country and order-of-battle writers)                                                                                                                           | n/a        |
| `src/country/generate.rs` | `src/hoi4_agent_tools/map/world.ts` (`slug` and the country block of `generateWorld`: tag line, country file, `colors.txt` entry, history file, flag paths, bookmark)                                                                                               | `a21e67d8` |
| `src/country/mod.rs`      | new in the parallel port, packet T1 (the per-file edits of `hoi4.country_write`, engine operation `country_write.plan`)                                                                                                                                             | n/a        |
| `src/oob/`                | new for packet T2 (`hoi4.oob_write`, engine operations `oob_write.plan` and `oob_write.wire`); adapted from no TypeScript file. `oob/wire.rs` calls `history::set_top_level_scalar` and maps its `HISTORY_WRITE_*` refusals to `OOB_WRITE_WIRE_*`.                  | n/a        |
| `src/ops.rs`              | new in the parallel port (engine operations `<writer>_write.plan`)                                                                                                                                                                                                  | n/a        |
| `src/tool/mod.rs`         | new in packet at5-writers (the `tool.<writer>_write` operations, request parsing, shared argument helpers); `ideas/write-operations.ts` (`probe`, `newFilePath`, `diff` budget) | `b55a8aad` |
| `src/tool/env.rs`         | `core/engine.ts` (`scan`, `ScanSnapshot`), `core/scanner.ts` (`ScannedFile`), read through `hoi4_engine::symbol_index`; to be replaced by `hoi4_engine::snapshot` | `b55a8aad` |
| `src/tool/commit.rs`      | `core/transaction-execution.ts` (`executePlannedTransaction`, `storeAutonomousValidationEvidence`), `core/transactions.ts` (`plan`, review diff artifacts), `core/domain-validation.ts` (`postValidateTransaction`), and the `prepare*Write`, `complete*Write` pairs of every writer | `b55a8aad` |
| `src/tool/idea.rs`        | `ideas/write-operations.ts` | `b55a8aad` |
| `src/tool/character.rs`   | `characters/write-operations.ts` | `b55a8aad` |
| `src/tool/decision.rs`    | `decision/write-operations.ts` | `b55a8aad` |
| `src/tool/doctrine.rs`    | `doctrine/write-operations.ts` | `b55a8aad` |
| `src/tool/event.rs`       | `event/write-operations.ts` | `b55a8aad` |
| `src/tool/tech.rs`        | `technology/write-operations.ts` | `b55a8aad` |
| `src/tool/common.rs`      | `common-write/write-operations.ts`, `limits.ts`, `paths.ts`, `documented-lists.ts` | `b55a8aad` |
| `src/tool/country.rs`     | `country/write-operations.ts`, `write-plan.ts` | `b55a8aad` |
| `src/tool/localisation.rs` | `localisation/write-operations.ts`, `write-plan.ts` | `b55a8aad` |
| `src/tool/loc_format.rs`  | `localisation/write-format.ts`, `write-diff.ts` | `b55a8aad` |

Differences from the TypeScript code, on purpose:

- Reading is the engine's TypeScript-semantics reader (`hoi4_engine::symbol_index::reader`), so diagnostics and recovery are the TypeScript parser's. Offsets are byte offsets of the decoded text, not UTF-16 offsets. The edits are the same, and the result is encoded back into the file's own encoding.
- The unified diff stays with the TypeScript caller until the diff service moves (packet P3).
- The tech writer's closing-brace message said "technologynologies"; it now says "technologies".
- Every writer refuses a body that is the whole definition instead of the text between its braces (`<id> = { ... }`, alone or inside the block the kind sits in, and for events any event block directly in the body). The TypeScript planners accepted it and wrote the definition inside itself.

Differences of the `tool.*_write` operations from the TypeScript handlers, on purpose:

- One call previews, or checks and writes, through `hoi4-txn`. The TypeScript manager planned, applied, re-scanned the written files and rolled back on a failure. Here the proposed bytes are parsed before anything is written, and a blocking diagnostic refuses the call with nothing written (`REWRITE_POST_VALIDATION_FAILED`, `automaticRecovery: restored`). A refusal of the applier keeps its code with `TRANSACTION_` renamed to `REWRITE_`.
- The answer has no transaction id, plan hash or journal state: `hoi4-txn` plans and applies in one call.
- The stale-source dependencies (`readDependencies`) are not passed on: the rewrite checks the hash of each file it changes.
- `chain: true` of the event writer and `placement: true` of the technology writer answer `computed: false` with the `*_UNAVAILABLE` warning until the event graph comparison (packet at5-event) and the technology comparison are in Rust.
- The country writer reads the three-letter script names from the `## name` headings of the game documentation files directly. The reference index also reads tables of identifier rows, which are not read here.
- The localisation key audit of `fix` runs `hoi4_engine::localisation` in process, where the TypeScript spawned the engine binary.
