# Local references and source lookup

Find the right modding rule and see how vanilla uses it. The tools search local game documentation, an offline wiki and your mod source.
The installed game docs define current syntax; the wiki supplies broader guidance. Each result includes its file, lines and source revision.

The server discovers these directories for a workspace:

| Source                         | Default location                                                                     | Optional workspace registration                        |
| ------------------------------ | ------------------------------------------------------------------------------------ | ------------------------------------------------------ |
| Installed game documentation   | `gameRoot/documentation/**/*.md` and `gameRoot/common/**/*documentation.md`          | Configure `gameRoot`.                                  |
| HOI4 wiki (kit)                | `modRoot/hoi4_wiki/**/*.md`, else `modRoot/paradox_wiki/**/*.md`, else the docs pack | Set absolute `wikiRoot`.                               |
| Generated script documentation | `modRoot/script_docs/**/*.md` and `**/*.log`                                         | Set absolute `scriptDocsRoot` to a user-supplied dump. |

Markdown headings and recognizable standalone names in generated `.log` files form sections. A Markdown table row whose first cell is an identifier, such as a wiki effect, trigger, modifier, define, or on action, is also its own one-line section, so a citation can name the exact entry inside a long table. A dump that yields one section should be treated as insufficiently parsed; inspect its source format before relying on it. Source bytes are hashed on each request, while unchanged section indexes are reused. Missing roots are reported as unavailable. The public package contains none of these local source files.

With no mod selected, `hoi4.reference_search`, `hoi4.reference_read` and `hoi4.reference_context` still answer, from the installed game documentation and the docs pack that `hoi4-agent-tools-setup --fetch-docs` installs. Such an answer has the workspace ID `docs` and the information `REFERENCE_DOCUMENTATION_ONLY`, and `"workspaceId":"docs"` asks for it explicitly. When no wiki page is available at all, `REFERENCE_WIKI_UNAVAILABLE` names the fetch step.

## Tools

- `hoi4.reference_context`: request one surface: `general`, `event`, `decision`, `idea`, `focus`, `technology`, `gui`, `map`, `localisation`, or `ai`. The default limit is 16 citations and the maximum is 24. It reserves citations for available installed documentation and offline wiki sources before adding further question matches. Supply `question` to select the best matching section within each required source. At a limit of two or more, both source kinds are represented when available; a one-result limit prioritizes installed documentation. `omittedSources` names required sources excluded by the result limit, while `missing` names sources absent from the configured roots. Increase the limit or search an omitted source directly before treating the bundle as sufficient. Citations are pointers and excerpts; read the pertinent sections before changing code.
- `hoi4.reference_search`: search with plain words or exact script tokens. Ranking weighs headings above body text and rare words above common ones, and it matches identifiers both whole and by their words, so "check if a state is controlled by a country" can find `is_controlled_by`. A query that names an identifier only matches sections containing it, an exact heading ranks first, and installed documentation precedes the wiki when they rank equally. Each result's `matchLine` is the cited line that best matches the query; pass it as `startLine` to `hoi4.reference_read` to land on the answer inside a long section. When several sources document the same name, the first copy keeps its place and later copies follow other distinct answers. The default limit is six results and the maximum is twelve. Filter `sources` to `game_doc`, `wiki`, or `script_doc` when appropriate. Only selected authorities are scanned; `coverage.included = false` means that an authority was excluded from this query, not that it is missing.
- `hoi4.reference_read`: provide a search/context result's `id` and `revision`. A hit carries a 16-character id and a 12-character revision, the leading characters of the section's and file's SHA-256, and `reference_read` also accepts the full 64-character forms. A hit's `path` is the file under its source's folder, such as `event_modding.md` for `wiki` or `documentation/effects_documentation.md` for `game_doc`. Optionally pass its `source` for a focused authority read; resident citations provide this hint automatically. Read 40 lines by default, set `maxLines` up to 80, and at most 8,000 UTF-8 bytes, with JSON escaping also bounded. Continue with the returned `nextLine`, `nextColumn` as `startColumn`, and the same revision. Long source lines continue without losing characters. A changed source returns `REFERENCE_REVISION_STALE`.
- `hoi4.source_lookup`: find exact definitions and indexed usages in the installed game and configured mod source. The response includes load order, override status, up to three source blocks bounded to 2,000 bytes each, a scan revision, and explicit reference counts and truncation. Follow `nextLine` and `nextColumn` as `fromLine` and `fromColumn`, with `expectedRevision`, to read more of the active definition.
- When `hoi4.source_lookup` finds no definition, `suggestions` lists up to five indexed identifiers within three edits of the requested symbol, nearest first, which catches typos and near-miss names.
- `hoi4.source_lookup` with `path` and `line` instead of `symbol` locates a source position, such as a diagnostic or a changed line in a diff. `path` may be a result path such as `mod:events/example.txt`, a path relative to a source root, or an absolute path inside one. The result names the file's layer and whether a later layer shadows it, the indexed definitions that contain the line, innermost first, and the chain of enclosing assignments with zero-based occurrences for repeated keys. Its `keyPath` starts inside the innermost definition: pass that definition's `id` as `symbol`, its `kind`, and the `keyPath` to read or list that exact block. Without `column`, the first non-blank character of the line is used. A file with parse errors returns its definitions but no structural chain. Only the requested file's folder is scanned, in every layer.
- `hoi4.script_validate`: check a bounded effect or trigger body against installed native-command documentation. Supply the body in `source`, its `kind`, and its current `scope` (`country`, `state`, `character`, `combatant`, `ace`, `strategic_region`, `operation`, `industrial_org`, `purchase_contract`, `raid_instance`, `special_project`, or `faction`). `limit` (1–32, default 12) bounds the returned findings. Results cover syntax, command kind, and declared scope, with exact documentation citations. They do not validate command parameters or prove game execution.
- `hoi4.script_validate` with `path` instead of `source` checks a whole mod file: every effect and trigger body of an event, decision, national focus, scripted effect, scripted trigger, or on-action file, with the scope the file's structure fixes. It is meant to catch the game's own load errors before launch.

## Navigate a definition

Use `view: "structure"` to list the immediate children of the active definition, then pass `keyPath` to select a nested block or scalar assignment.
Keyed path steps have a `key` and an optional zero-based `occurrence`; repeated keys require an explicit occurrence.
Use an `{ "index": 1 }` step to select an unkeyed array entry or a child with an unusually long key.
For example, `[{"key":"option","occurrence":1},{"key":"hidden_effect"}]` selects the second option's hidden effects.
Navigation reads exact parser boundaries, including when several assignments share a line.
If an identifier has multiple symbol kinds, supply `kind` before navigating it.
Override counts remain visible, while navigation selects the active definition.

Structure replies have at most 40 children.
They also have a byte ceiling, with `keyTruncated` and `valueTruncated` identifying shortened previews.
Continue with `navigation.nextChildOffset` as `childOffset`, retaining the same `keyPath`, query settings, and `expectedRevision`.
Source replies continue with `nextLine` and `nextColumn` as before.
Use `includeReferences: false` with an exact `event`, `scripted_effect`, or `scripted_trigger` kind when only the definition is needed; this limits scanning to that source family.
Enable references when looking for consumers across the workspace.
Event-consumer queries scan the source families supported by event reference analysis rather than unrelated presentation files.
`sourceScope` labels the scanned surface, and `definitionsTruncated` and reference omission fields identify bounded output.
Revisions describe the selected scan, so keep the scan settings unchanged during continuation.

## Check native commands

`hoi4.script_validate` accepts a standalone effect or trigger body rather than an entire event or focus definition.
It recognizes documented control wrappers, conditional limits, country/state iterators, fixed country/state scopes, and the `ROOT`, `THIS`, and `PREV` traversal context.
Use `bindings` to declare external scope names such as `event_target:recipient` when their type is known.
Those bindings are supplied facts, not observed game state.

The default documentation authority is `game_doc`.
Use `documentation: "script_doc"` explicitly for a configured generated dump; the checker does not silently mix authorities or substitute wiki text for native signatures.
It reads supported scopes from `effects_documentation.md`, `triggers_documentation.md`, and corresponding `effect_docs.log`/`trigger_docs.log` files.

`valid: false` identifies a syntax, kind, or scope error.
`valid: null` identifies missing or conflicting documentation, an unresolved command/helper, an unchecked native argument block, or exhausted coverage.
`valid: true` applies only to `checksPerformed`; `parametersChecked` remains false.
Inspect the cited parameter syntax and use the relevant domain tools for broader validation.
Replies prioritize problems, bound `findings`, and report `omittedFindings`; execution is bounded to 256 visited entries and 64,000 UTF-8 source bytes.

### Check a whole file

Pass `path` (a result path, a path relative to a source root, or an absolute path inside one) without `source`, `kind`, `scope`, or `bindings`.
The file's folder decides its family and root scopes: event `trigger`, `immediate`, `after`, and option bodies use the event type's scope; decision and focus triggers and effects use country scope; scripted effects, scripted triggers, on actions, and decision `target_trigger` bodies have no fixed scope, so their command kinds are checked and scope rules are skipped.
`file` reports the family, the number of checked bodies, and how many had no fixed scope; a body without a fixed scope keeps `valid` at `null`.
File mode lists only problems: matching commands are counted in `checkedCommands`, and unchecked native argument blocks are counted in `argumentBlocksUnchecked`.
It is bounded to 50,000 visited entries.

The mod's scripted effects and triggers count as known commands of their kind.
Building, ideology, and resource names count as the documented generic triggers that take them as keys (`arms_factory > 2`, `communism > 0.4`), from the documentation's supported lists and from the `common/buildings`, `common/ideologies`, and `common/resources` databases of every source layer.
`FROM`, chained keywords, `event_target:`, `var:`, `mio:`, and `sp:` blocks are checked for command kinds without scope rules.

Two checks predict load errors the game reports:

- `SCRIPT_DYNAMIC_VARIABLE_AS_TRIGGER`: a dynamic variable from `dynamic_variables_documentation.md` compared directly as a trigger, such as `num_owned_states > 1`; compare it with `check_variable` instead.
- `SCRIPT_SCOPE_LINK_WRONG_SCOPE`: a scope link used outside the scopes the wiki's Scopes page allows, such as `controller` in country scope.

The scope links `owner`, `controller`, `capital_scope`, `overlord`, and `faction_leader` are recognized in any letter case in both modes.

### Player-facing text

For event, decision, and national focus files, file mode also checks English text as the game resolves it, from the last loaded definition of each key, and adds `player_text` to `checksPerformed`.
These findings have `status: "warning"` and never change `valid`:

- `SCRIPT_NEWS_TEXT_COLOUR_CODE`: a news event, or an event with a `GFX_report_event` picture, whose title, description, or option text contains a `§` or `£` code, directly or through a `defined_text` branch it shows.
- `SCRIPT_TEXT_IMPLEMENTATION_WORDING`: event text, or a decision's or focus's name or description, containing development wording such as TODO, placeholder, hardcoded, newly added, or reworked.
- `SCRIPT_FLAG_TOOLTIP_UNLOCALISED`: a `has_country_flag`, `has_global_flag`, or `has_state_flag` check in a decision's `available` block or a focus's `available` or `bypass` block whose flag has no localisation key, so the requirement tooltip prints the raw flag name. Checks inside `hidden_trigger` and `custom_trigger_tooltip` are skipped, and scripted triggers called from those blocks are not expanded.

Each message names the localisation file and line that carries the text.

### Repeated event windows

File mode reports `SCRIPT_EVENT_POPUP_REPEATED` warnings for any family and adds `event_popups` to `checksPerformed`.
A visible event fired inside an `every_*` loop reaches one player once per loop member when it is sent to a fixed recipient (`ROOT`, `FROM`, `PREV`, `global`, a tag, an `event_target:` or a `var:` scope), or when it is `major = yes` without `fire_only_once`, because a major event is shown to every country.
An event sent to each loop member in turn, a hidden event, and an event the scanned sources do not define are not reported.
Scripted effects called inside a loop are checked in their own file, not followed from the caller.

### Known mistakes

File mode also applies a short, reviewed list of mistakes that the game accepts silently or reports with an unhelpful message, and adds `known_mistakes` to `checksPerformed`.
Each finding is `KNOWN_MISTAKE_<RULE>` with the symptom and the fix in its message.
A finding that makes a definition not work (`error`) sets `valid` to `false`; the others are warnings.

| Rule                             | Status  | Flags                                                                                                                                                                                                                                  |
| -------------------------------- | ------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `event_namespace_missing`        | error   | An event id whose namespace no events file declares with `add_namespace` (the game logs "Malformed token").                                                                                                                            |
| `event_numeric_id_invalid`       | error   | An event number that is not a whole number from 0 to 99999, so events share an internal id.                                                                                                                                            |
| `event_triggered_only_with_mtth` | warning | `mean_time_to_happen` on an `is_triggered_only = yes` event, which never runs the timer.                                                                                                                                               |
| `event_fires_every_day`          | warning | An automatic, repeatable event with no `mean_time_to_happen` or one of a day or less.                                                                                                                                                  |
| `news_event_not_major`           | warning | A `news_event` without `major = yes`, or one that also sets `fire_only_once = yes`.                                                                                                                                                    |
| `event_date_window_too_tight`    | warning | An automatic event whose `date` bounds are less than the 20-day trigger check apart.                                                                                                                                                   |
| `temp_variable_scope_prefix`     | warning | A scope prefix such as `ROOT.amount` on a variable the file only sets as a temporary variable.                                                                                                                                         |
| `scripted_arguments`             | error   | A `$NAME$` placeholder in a scripted effect or trigger, or a block call such as `kb_add = { AMOUNT = 12 }` of a helper the mod defines. Scripted helpers take no arguments, so set a variable before the call and read it in the body. |
| `timed_flag_without_value`       | error   | `set_country_flag`, `set_state_flag` or `set_global_flag` with `days` but no `value`. The game never sets the flag and logs nothing.                                                                                                   |

The rules come from the offline wiki's Event modding "Common mistakes" and Data structures pages; each rule in `src/hoi4_agent_tools/reference/known-mistakes.json` names its source page, heading and item, and has a detector that reads the parsed file.
`hoi4.reference_context` lists the rules of the requested surface as `knownMistakes` (id, title and fix) so an author can read them before editing, and `hoi4.error_log` adds `knownMistake` to a logged message that a rule explains.
The list is shipped with the server and changes only through a reviewed commit; see [Development](development.md#adding-a-known-mistake) for how a rule is added, and how one that no longer applies is resolved.

Search and context replies also report `limitedByBytes` when metadata exceeds their reply budget.
Read omitted required sources with targeted calls rather than repeatedly requesting the same oversized bundle.
Reference text supports UTF-8, Windows-1252, and explicitly BOM-marked UTF-16; native engine source encoding rules remain separate.

## HOI4 Script Extender and measured engine rules

The server ships the list of what HOI4 Script Extender can do (`hse-abilities.json`, taken over with `npm run hse:abilities -- <path to the extender's docs/abilities.json>`). `hoi4.reference_search` finds it for words such as "script extender" or an `hse_` name, and in a mod that uses the extender; `hoi4.skill` serves it as `script-extender`.

The engine check reads the mod as a whole, so `hoi4.mod_health`, `hoi4.script_guard`, a file check of `hoi4.script_validate` and `hoi4-engine check` report:

| Code                                   | What is reported                                                                                                                                                                                             |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `HSE_UNKNOWN_NAME`                     | An `hse_` flag, on_action or trigger the list does not have, with the nearest one                                                                                                                            |
| `HSE_STUB_MISSING`, `HSE_STUB_CHANGED` | A use without `common/scripted_triggers/<trigger>.txt`, or a stub that does not answer no                                                                                                                    |
| `HSE_FLAG_SCOPE`                       | An extender flag used as the wrong kind of flag                                                                                                                                                              |
| `HSE_NO_FALLBACK`                      | A flag that changes the game where not every caller asks its own `hse_feature_*` trigger or `hse_present`. A warning when its block does nothing else outside the setup at game start, otherwise information |
| `HSE_FLAGS_CANCEL`                     | Flags of one block that cancel each other                                                                                                                                                                    |
| `HSE_NEVER_REOPENED`                   | A closed state or border nothing clears, as information: a lasting wall is allowed                                                                                                                           |

A file check of `hoi4.script_validate` loads the whole mod only for a file that names the extender or holds a line one of these rules can report.

Of the 31 abilities in the list, 16 have been seen in the game and 15 are tested without it only; each says which.

Script validation also knows the scopes of the extender's on_actions (ROOT, FROM, FROM.FROM).

Measured in game 1.20.3 (Linux, no DLC) with small test mods on the bare game, in runs with several countries side by side, and reported the same way: `base = constant:` in `ai_will_do` and `common/mtth`, `OWNER.id` or `CONTROLLER.id` as a value, `constant:` in `has_opinion` and `has_railway_level`, an event target as `copy_tag` of `create_dynamic_country`, a file in `common/modifiers` sorted before `00_static_modifiers.txt`, a `var:` target in opinion, relation and `add_to_war` commands, `bonus = constant:` in `add_tech_bonus`, `cancel_border_war` without attacker or defender, and `create_unit` in a country scope.

The checks read the script as written. They do not see what a `$PARAM$`, variable or meta effect builds beyond the fixed start of a name, whether something else in the mod serves players without the extender, or what an insertion file under `hse/` changes.

## Read the game's error log

`hoi4.error_log` reads `logs/error.log` from the game's user folder, the folder that also holds `mod/` and `save games/`.
The server finds it from the configured `gameUserRoot`, then the user folder that contains the mod when the mod sits in its `mod/` folder, then the operating system's default user folder locations.
It reads the last 16 MiB of the log, joins continuation lines, and groups identical messages with a count.

Each entry has a `category`: `syntax`, `duplicate`, `localisation`, `effect`, `trigger`, `scope`, `graphics`, `interface`, `map`, `missing_reference`, or `other`.
When the message names a file, the entry gives the file, the line when known, and its layer (`mod`, `dependency`, `game`, or `unknown`).
`changedSinceLog` is `true` when that file was modified after the log was written, so the error may already be fixed; relaunch the game to confirm.
Mod entries are listed first.

Each category in `categories` carries a `hint` that says what usually fixes it and which tool narrows it down.
`patterns` groups messages that differ only in names, numbers, quoted values and paths, such as a run of missing localisation keys, so a flood of one mistake reads as one line with its count.
An entry whose message is one of the game's wording for a [known mistake](#known-mistakes) carries `knownMistake` with the rule id and the documented fix.

The server remembers the entries of each log it reads in its own cache, keyed by the log's write time.
When the game has been relaunched since, `sinceLastLaunch` says how many entries are new, how many persist and how many the last fixes removed, with examples of the removed ones, and every entry carries `new`.

Filter with `scope` (`all`, `mod` for entries in the mod's own files, or `unlocated` for entries naming no file), `category`, or a text `query`, and page with `limit` (1–50, default 20) and `offset`.

```json
{ "scope": "mod", "category": "scope", "limit": 10 }
```

The tool reads the log the game wrote at its last launch; it never starts the game.
Run `hoi4.script_validate` with `path` on the reported file to check the same body before the next launch.

## Explain an error.log line

`hoi4.explain_error` takes one `line`, or up to 10 `lines`, as the game writes them or as `hoi4.error_log` returns them.
A parser error that wraps several messages (`Error: "... near line: 11 ... near line: 12" in file: "..."`) gives one explanation per message, each at its own line.
Each explanation carries:

- `rule`: what the game requires, and `fix`: what to change. Both come from a reviewed catalogue (`error-explanations.json`) of the messages the game's own log writes, each with its evidence: the log of a named game build or the game's documentation. `matched` says where they came from: `catalogue`, a reviewed `known_mistake`, or only the message's `category`.
- `source`: the file, the line and its layer (`mod`, `dependency`, `game`), with up to 5 lines around it. A line from the game's own files says so in `note`: it appears without the mod too.
- `subject`, the command, key or tag the message names, with `documentedAs` (whether the installed documentation lists it as an effect, trigger or modifier), `definedBy` (a scripted effect or trigger that a loaded file defines) and up to 3 `suggestions`. A value read as a trigger suggests its `has_` trigger first, such as `has_stability` for `stability`.
- `next`: the call that narrows it down, `hoi4.script_validate` on a mod file.

```json
{ "line": "Invalid trigger 'stability' in events/my_events.txt line : 12" }
```

## Find invented commands in new script

`hoi4.script_guard` checks the files an agent wrote: every effect, trigger and modifier in them that the installed game's documentation does not list and no loaded file defines as a scripted effect, scripted trigger or modifier. Each invented name comes with its kind, file, line, the definition it is in and the closest real name. Pass `paths` (up to 50 mod files), or leave them out to check the mod's script files changed in the last `sinceMinutes` (120 by default). File times choose the files, so no Git command runs in the mod. The engine's whole-mod check (`hoi4-engine check`) judges every `name = value` command, and `hoi4.script_validate` adds the names it cannot resolve, such as a trigger compared with `>`. Without the engine the tool answers `ENGINE_UNAVAILABLE`.

```json
{ "paths": ["events/my_events.txt"] }
```

## Check a whole mod

`hoi4.mod_health` runs the existing audits in one call and returns the 10 problems that matter most (`limit` lowers it):

- `error_log`: the mod's own entries of the last launch's `error.log`. A log from a launch without the mod is ignored, and a log older than the mod's files counts for less.
- `engine_check`: the engine's whole-mod check: unknown effects, triggers and modifiers, duplicate ids, event namespace collisions, broken and dropping overrides and missing localisation keys.
- `script`: `hoi4.script_validate` on the mod's script files, those the other audits named first and the newest after them, within 30 seconds.
- `localisation` and `assets`: the localisation audit and the sprite and flag audits.

Findings of one kind form one problem with its count, two examples, its fix and the tool to call next. Two audits that report the same kind, such as a missing localisation key, count once. Problems rank by severity, then by how much they hurt a player (the game failing to read a file first), then by count. `checks` says which audits ran, which ran partly and why, and which could not run (the engine audits need `hoi4-engine`). `verdict` is `healthy` only when every audit ran and found nothing, and `incomplete` when nothing was found but an audit could not run. Choose audits with `checks`. A large mod takes up to a minute.

```json
{ "limit": 5 }
```

## Index the mod and pick free IDs

`hoi4.mod_index` with `mode: "overview"` summarizes the mod without reading every file:

- `descriptor`: the `descriptor.mod` name, version, supported game version, tags, dependencies, `replace_path` entries and Workshop ID;
- `kinds`: how many definitions of each kind the mod contains, such as events, focuses, decisions and scripted effects;
- `folders`: file counts and sizes per top-level folder, and per `common/` subfolder;
- `namespaces`: each event namespace with its number of events, lowest and highest number, and file count.

Set `layer: "all"` to count active definitions across the game, DLC, dependencies and the mod instead of the mod alone.

`mode: "next_id"` finds the next free numbered identifier for an event `namespace` or any `prefix` of one `kind` (`event`, `focus`, `decision`, `idea`, `leader` or `technology`).
It checks every source layer, so a new ID never collides with a game or dependency definition.
The result gives `nextId` after the highest used number, and `firstGapId` when a lower number is unused.

```json
{ "mode": "next_id", "kind": "event", "namespace": "my_mod" }
```

Both modes run on the shared Rust engine (`hoi4-engine mod-index`). Without a usable engine binary the call answers `ENGINE_UNAVAILABLE`; nothing is counted in TypeScript instead.

## Read the mod's skills

`hoi4.skill` serves the modding skills HOI4 Agentic Setup installed in the mod, so every client reads the same text.
Without `name` it lists them, with the description from each `SKILL.md`, the number of files, and a state.
With `name` it loads that skill's `SKILL.md`, or another file of the skill named in `file`, such as `references/events.md`.

The served text is the kit version the mod pins.
Setup's lock, `.hoi4-mod-setup/install.lock.json`, records the kit repository, revision, release and manifest hash, and the SHA-256 of every installed file.
Each result returns the kit identity, the file's `sha256` and the `pinnedSha256` from the lock, and its state:

- `pinned`: the installed bytes match the lock.
- `edited`: the bytes differ. Loading the file fails with `SKILL_TEXT_DRIFTED` unless `acceptLocalEdits` is true, and the result's validation fails either way. Rerun HOI4 Agentic Setup to restore the pinned text.
- `missing`: the lock names a file the mod no longer has (`SKILL_FILE_MISSING`).
- `unpinned`: the mod has no Setup lock, so its installed skills are served with their hashes but no kit version can be checked. `kit` is `null`.

Setup installs a copy for each client. The `.agents/skills` copy is served when it exists, otherwise the `.claude/skills` copy.
Only files named in the lock are served, and a file that resolves outside the mod is refused.
A call returns at most 20,000 bytes of text, cut after a line break. Continue from `nextOffset` until it is `null`.

The same `SKILL.md` text is the MCP resource `hoi4-agent://workspace/{workspaceId}/skill/{name}`, listed for the client's mod as `hoi4-agent://workspace/current/skill/<name>`.
Its `_meta` carries `sha256`, `state`, `kitRevision` and `kitRelease`, and an edited file is refused there too.

```json
{ "name": "hoi4-events" }
```

## Example

```json
{ "workspaceId": "current", "surface": "event", "question": "save_event_target_as" }
```

Call `hoi4.reference_context` with that input, then search `save_event_target_as` and pass the result's `id` and `revision` to `hoi4.reference_read`. Use `hoi4.source_lookup` for an exact event, effect, or other indexed symbol. Run `hoi4.event_inspect` and the relevant render/compare/scenario tools for the event itself; references do not validate a mod implementation.

The local index admits at most 512 files per source kind, 2 MB per file, 32 MB in total, and 20,000 sections. Search and read responses are bounded by the MCP result budget. `skipped` and per-source coverage expose incomplete ingestion instead of implying that an omitted source was checked. Registered external reference roots are operator configuration and remain private to the authorized workspace.

See [the measured Chaos Redux reference retrieval](research/reference-benchmark.md) for actual source coverage, held-out discovery results, and response sizes. Plain-word questions still miss when the documentation uses different vocabulary, for example "national spirit" for `ideas`; search the script name directly when it is known.
