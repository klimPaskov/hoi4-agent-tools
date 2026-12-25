# Provenance: hoi4-health

Sources this crate adapts, one row per adapted file. Paths of TypeScript sources are under `src/hoi4_agent_tools/`. The commit is the TypeScript revision the port was read from.

| Rust file | Adapted from | Commit |
| --------- | ------------ | ------ |
| `src/ast.rs` | the node accessors of `reference/known-mistakes.ts`, `reference/player-text.ts` and `core/source/parser.ts` (`assignmentsOf`, `blockOf`, `scalarOf`, `field`) | b55a8aad |
| `src/check.rs` | `core/engine-check.ts` (`runEngineCheck`, `checkedLayerName`), run through the engine library instead of the CLI | b55a8aad |
| `src/context.rs` | `reference/operations.ts` (`indexDerived`, `implicitTriggerNames`, `eventNamespaces`, `eventPopupContext`, `playerTextContext`, `identifierContext`) and `reference/source-locate.ts` (`selectFile`, `locatePatterns`) | b55a8aad |
| `src/descriptions.rs` | `reference/mod-health.ts` (`descriptions`), generated | b55a8aad |
| `src/docs.rs` | `reference/service.ts` (`ReferenceService.inventory`, `sectionize`, `withoutComments`, `sourceRoots`) for the `game_doc` and `script_doc` sources only | b55a8aad |
| `src/errorlog.rs` | `reference/error-log.ts`, and the `hoi4.error_log` post-processing of `reference/operations.ts` | b55a8aad |
| `src/explain.rs` | `reference/error-explain.ts`, `reference/error-explanations.json` (included from the TypeScript folder), `reference/documented-commands.ts` | b55a8aad |
| `src/guard.rs` | `reference/script-guard.ts`, and the `scriptGuard` handler and post-processing of `reference/operations.ts` | b55a8aad |
| `src/health.rs` | `reference/mod-health.ts` (`rankProblems`) and the `modHealth`, `healthErrorLog`, `healthScript`, `healthEngineCheck`, `healthLocalisation`, `healthAssets` methods of `reference/operations.ts` | b55a8aad |
| `src/hse.rs` | `reference/hse.ts` (the names script validation reads, from `reference/hse-abilities.json`) | 163c7048 |
| `src/rules.rs` | `reference/script-guard.ts` (`isRuleCode`, `needsRules`), `reference/operations.ts` (`ruleFindings`) | 163c7048 |
| `src/idea_keys.rs` | `reference/idea-keys.ts` | b55a8aad |
| `src/jsre.rs` | none: a translator from JavaScript regular expressions to the `regex` crate | b55a8aad |
| `src/known_mistakes.rs` | `reference/known-mistakes.ts`, `reference/known-mistakes.json` (included from the TypeScript folder) | b55a8aad |
| `src/patterns.rs` | `core/engine.ts` (`defaultPatterns`), `reference/operations.ts` (`fileCheckPatterns`, `implicitTriggerSources`), `reference/source-locate.ts` (`locatePatterns`) | b55a8aad |
| `src/paths.rs` | the Node path and time helpers the TypeScript files above use (`path.resolve`, `isWithin`, `toISOString`) | b55a8aad |
| `src/player_text.rs` | `reference/player-text.ts` | b55a8aad |
| `src/popups.rs` | `reference/event-popups.ts` | b55a8aad |
| `src/util.rs` | `reference/suggestions.ts` (`editDistance`), `core/result.ts` (`emptyServiceResult`), `String.localeCompare` for `en` | b55a8aad |
| `src/validate.rs` | `reference/script-validation.ts`, `reference/closure.ts`, and the `validateScript` handler and post-processing of `reference/operations.ts` | b55a8aad |
| `src/view.rs` | none: reads the tool request of ADR 0091 and the `config` object of server settings | b55a8aad |
