# Technology trees

Preview technology trees and doctrines. Follow research paths, unlocks and bonuses, and find missing links or misplaced items.
The tools reconstruct classic technologies and legacy and current doctrines from the mod, its dependencies and vanilla sources.

## Inspect

`hoi4.tech_inspect` provides nine focused modes:

- `scan`: build the technology graph and report its inventory, diagnostics, analysis limits, and revision. Small graphs include the complete graph in the report; large graphs return exact counts, grouped findings, samples, and the revision for focused follow-up queries.
- `folders`: list folder roots and source placements, or inspect one `folderId`.
- `trace`: follow prerequisites, descendants, or both from a `technologyId` with bounded depth and node limits.
- `explain`: collect one technology's definition, placements, paths, exclusivity, metadata, effects, unlocks, grants, bonuses, and unresolved references.
- `unlocks`: filter unlock relationships by technology, target kind, or target ID.
- `bonus_coverage`: show which technologies or categories are covered by discovered research bonuses.
- `lint`: filter source-linked findings by classification, diagnostic code, folder, or technology.
- `impact`: find the definitions, placements, edges, grants, bonuses, unlocks, localisation, sprites, and files affected by a proposed removal or rename.
- `helper_expansion`: stream source-linked scripted-effect call paths and helper-owned technology references with bounded pages and revision-bound continuation.

Request fields select the records each mode reads:

| Field                    | Used by                                                            | Meaning                                                                                                       |
| ------------------------ | ------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------- |
| `technologyId`           | `trace`, `explain` (required); `unlocks`, `bonus_coverage`, `lint` | Technology to trace or explain, or a filter for the other modes.                                              |
| `folderId`               | `folders`, `lint`                                                  | Folder to inspect, or a lint filter.                                                                          |
| `categoryId`             | `bonus_coverage`                                                   | Technology category whose research-bonus coverage is reported.                                                |
| `targetKind`             | `unlocks`                                                          | Unlock target kind: `equipment`, `equipment_module`, `sub_unit`, `building`, `ability`, `tactic`, or `other`. |
| `targetId`               | `unlocks`                                                          | Unlock target ID.                                                                                             |
| `direction`              | `trace`                                                            | `prerequisites`, `descendants`, or `both` (default).                                                          |
| `maxDepth`               | `trace`                                                            | Traversal depth, 1 to 256, default 32.                                                                        |
| `maxNodes`               | `trace`                                                            | Traversed nodes, 1 to 25,000, default 2,000.                                                                  |
| `includeSubTechnologies` | `trace`                                                            | Follow sub-technology edges as well as prerequisites; default `true`.                                         |
| `classifications`        | `lint`                                                             | Up to 4 of `confirmed_error`, `probable_defect`, `design_warning`, and `unresolved_analysis`.                 |
| `codes`                  | `lint`                                                             | Up to 100 diagnostic codes.                                                                                   |
| `impact`                 | `impact` (required)                                                | Removal or rename subject, described below.                                                                   |
| `helperExpansion`        | `helper_expansion`                                                 | Bounded helper-expansion request; see [bounded helper expansion](helper-expansion.md).                        |

Example trace:

```json
{
  "mode": "trace",
  "technologyId": "infantry_weapons",
  "direction": "both",
  "maxDepth": 12,
  "maxNodes": 2000
}
```

Impact mode takes a subject with `kind` set to `technology`, `category`, `folder`, or `unlock_target`. A rename also requires `replacementId`:

```json
{
  "mode": "impact",
  "impact": {
    "kind": "technology",
    "id": "old_technology",
    "operation": "rename",
    "replacementId": "new_technology"
  }
}
```

Findings are separated into confirmed errors, probable defects, design warnings, and unresolved analysis. Roots, grant-only technologies, early dates, zero AI weights, repeated effects, and routing nodes are evaluated in context instead of being treated as automatic defects. The viewer keeps its authoritative graph in memory while the linked scan artifact remains a bounded summary; use its revision with the focused inspect modes or a render resource to inspect the relevant records.

Ordinary technology inspection uses the materialized graph and its explicit helper-depth and projection limits.
Workspaces with a game root, more than 1,000 scanned files, or more than 4,096 helper calls retain direct references and expose deferred helper expansion as incomplete coverage; `helper_expansion` pages provide bounded paths for those workspaces.
A truncated helper expansion reports incomplete coverage.
For a large helper closure, [bounded helper expansion](helper-expansion.md) uses the structural call inventory and streams source-linked paths without first materializing the full projection.
It preserves separate conditional call sites and identifies source, cycle, and depth boundaries without simulating trigger outcomes.

## Render

`hoi4.tech_render` returns authoritative JSON with deterministic SVG and PNG resources; set `includeHtml` when a bundled static report is useful. Folder renders read the actual `techtree_<folder>_item` and `techtree_<folder>_small_item` geometry, choose the small item for technologies that do not unlock equipment or explicitly force it, and place the source GUI's year labels. Available views are `summary`, `folder`, `dependencies`, `technology`, `doctrine`, `exclusive`, `memberships`, `bonuses`, `grants`, `unlocks`, `metadata`, `assets`, and `unresolved`.

Folder renders use folder assignments, gridbox geometry, technology coordinates, and item dimensions found in source. File-local `@` constants in technology coordinates are resolved before placement. A technology with multiple prerequisite roots can use its own declared gridbox. The item template supplies its unavailable, available, or researched skin, icon center, name position, and design-team icon position when the corresponding sprites resolve. `sub_technology_slot_<index>` geometry and its source `picture` sprite position each declared subtechnology icon; the technology-id icon is a fallback when the slot does not declare art, and a missing slot stays visible as unresolved placement metadata. The folder's tiled panel sprite fills the canvas, and source `*_techtree_bg` sprites render behind technology nodes at their declared GUI positions; when the GUI omits a sprite size, the decoded dimensions supply it. Year labels retain their source font, box dimensions, alignment, orientation, and colour declarations in the graph. Sprite declarations and texture files resolve through the active load order across the mod, configured dependencies, and the detected or configured game installation. The authoritative JSON and SVG expose `layoutSize`, rendered sprite coverage, and unresolved sprite names without embedding image data in JSON. `sourceAccurate` describes source pixel placement only; it is not a percentage of visual agreement with a game screenshot. The game may change the visibility of design-team icons and status corners at runtime. Dependency and other semantic views are labelled as generated analysis layouts.

A `small` 72-pixel item can still display its source `GFX_*_medium` artwork at full card size; the layout name does not select smaller icon art.

Render validation is scoped to the requested view: folder source placement, omitted nodes, and unresolved sprites determine whether that render passes. Graph-wide semantic diagnostics remain available through technology inspection and do not falsely invalidate an otherwise complete source-backed folder render. Deferred whole-workspace helper projection remains an explicit analysis boundary and does not by itself invalidate a complete direct-source render.

Subtechnology cards use the sprite declared by their source GUI slot before any technology-id fallback. Slot-declared textures are included in the bounded asset scan even when no ordinary technology icon references the same file.

`hoi4.tech_render` accepts `folderId` (required for the `folder` view), `technologyId`, `categoryId`, `targetId` and `relativePath`. With `relativePath` (a technology file or a folder of them, for example `common/technologies/my_mod.txt`) a `folder` render reads technology definitions only from that path instead of indexing the whole game, which turns a multi-minute render of a mod folder into seconds. Technologies defined outside the path are unresolved.
`technologyId` selects the traced neighbourhood in the `dependencies` and `technology` views and filters the `bonuses`, `grants`, and `unlocks` views.
`categoryId` filters the `memberships`, `bonuses`, and `grants` views, and `targetId` filters the `unlocks` view.
`maxNodes` ranges from 1 to 2,000 and defaults to 1,000.

Example folder render:

```json
{
  "view": "folder",
  "folderId": "infantry_folder",
  "maxNodes": 1000,
  "includeHtml": false
}
```

Pass `scenario: { "year": 1936, "researchedTechnologyIds": ["infantry_weapons"] }` to `hoi4.tech_render` to display known researched technologies, exclusive conflicts, and missing source prerequisites. Folder renders select the corresponding item skin when its sprite is available. The JSON lists the missing prerequisite IDs and years ahead of the scenario date for each displayed technology. A `structural_candidate` status means the supplied research set has no known structural blocker; country conditions and other dynamic requirements remain unresolved. Unknown researched IDs are rejected.

Large dependency requests return a bounded overview plus focused folder resources and a coverage manifest. The graph itself is not truncated: use the manifest and linked `hoi4-agent://` resources to inspect the relevant folder or branch without loading the entire system into the prompt.

## Compare

`hoi4.tech_inspect` with `mode: compare` compares cached revisions, graph resources, current source, or proposed in-memory source overlays. It reports added, removed, renamed, or moved technologies; graph and placement changes; metadata, category, tag, unlock, grant, bonus, localisation, and icon changes; introduced and resolved findings; and newly reachable or disconnected content.

`before` and `after` each accept `{ "revision": "<sha256>" }` or `{ "artifactUri": "hoi4-agent://..." }`. Proposed overlays take `{ relativePath, source, expectedSourceHash? }`; use `source: null` to model deletion. Overlays are analyzed without writing them.
A request takes between 1 and 128 overlays, and `after` and `proposedSources` are mutually exclusive.
The comparison render is produced unless `render` is `false`; `maxRenderNodes` ranges from 1 to 2,000 and defaults to 500.

```json
{
  "proposedSources": [
    {
      "relativePath": "common/technologies/example.txt",
      "source": "technologies = { example_tech = { start_year = 1936 } }\n"
    }
  ],
  "render": true,
  "maxRenderNodes": 500
}
```

## Agent workflow

For an unfamiliar technology system, an agent can scan it, discover folders, trace or explain the relevant path, render only the needed views, edit Clausewitz source through its normal repository workflow, and compare the result. The same graph and revision back every query and artifact, so folder placement, dependency structure, unlock impact, and cross-file references stay aligned.

This is static analysis. Exact runtime research time, AI choices, balance, arbitrary dynamic grants, and unsupported visibility behavior are not inferred. Dynamic expressions remain in the results with their confidence and blockers, and no destination is invented.

Folder rendering scans technology definitions, GUI layouts, unlock targets, localisation and assets. It omits inbound event, decision, focus and history references; use `hoi4.tech_inspect` for grants, bonuses, impact and complete reference evidence. The render manifest records this source scope.
