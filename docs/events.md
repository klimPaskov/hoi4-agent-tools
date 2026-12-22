# Event chains

Follow event chains, see the choices they offer and find broken calls.
The event tools analyze the mod, its dependencies and vanilla sources. The agent uses the results with its file editor to create or fix events.

## Inspect

A selector may also be a plain string: an event ID such as `my_mod.12`, a namespace such as `my_mod`, or a file path such as `events/my_events.txt`. An object without `kind` is read the same way from its `eventId`, `namespace`, `path` and `line` fields.

`hoi4.event_inspect` provides eight focused modes:

- `scan`: inventory event definitions, namespaces, call sites, and unresolved references.
- `roots`: find likely entry points and explain why they are roots.
- `trace`: follow bounded incoming or outgoing routes from an event.
- `explain_path`: explain a selected route edge by edge with exact source locations.
- `state_flow`: report flags, variables, targets, scopes, and other tracked state read or changed along a route.
- `lint`: find missing targets, unreachable events, suspicious cycles, conflicting definitions, invalid timing, and unresolved dynamic calls.
- `impact`: identify callers, descendants, state dependencies, and files affected by a proposed event change.
- `helper_expansion`: stream bounded source-linked helper-call paths, dispatches, and state accesses with revision-bound continuation.

Use narrow identifiers, direction, and depth limits when the task concerns one chain.
Broad scans build the structural event graph without expanding every scripted helper into duplicate paths.
Focused trace, path, and selector-based inventory requests may defer workspace-wide helper projections and lifecycle passes. When every event source was scanned and no blocking diagnostics remain, validation accepts the requested direct-source evidence while the linked artifacts continue to record that deferred boundary.
Focused trace and path calls collapse only the selected bounded route.
For a large helper closure, use [bounded helper expansion](helper-expansion.md) to receive resumable pages without first materializing every projection.

The compact response summarizes the result. Small scan resources contain the complete graph; large scan resources contain exact totals, grouped inventories, representative diagnostics, and the revision needed for focused follow-up queries. Large focused scans keep direct event and on-action evidence, call sites, state accesses, and source locations while leaving helper expansion and workspace-wide lifecycle analysis explicit as deferred boundaries. This keeps an agent's prompt and artifact storage bounded without allowing a broad scan to exhaust the MCP process.

`data.summary` answers the request inline before the linked report is opened. `scan`, `lint` and `state_flow` return the number of findings in the selection, counts by classification, the ten most frequent codes and the ten most severe findings with their path, line and subject. `trace` adds the traced node, edge and event counts with up to twenty event IDs. `roots` returns entry-point counts by kind, automatic and callerless triggered events, and cycle counts. `data.counts` still describes the whole analyzed graph, including vanilla events.

`explain_path` adds whether a route was found, its step count, event IDs and failure reason; `impact` adds direct, upstream, downstream, affected-root and disconnection counts.

Workspace-wide modes expand scripted helpers up to a fixed work ceiling. On a very large mod the expansion stops there with an `EVENT_HELPER_PROJECTION_LIMIT` finding that names the completed and total roots; calls from the remaining roots stay structural, and a namespace, event or file selector or `helper_expansion` mode covers them. An unselected overview render returns the overview and as many branch renders as the request's raster budget allows, reporting the rest in `omittedBranchRenders`.

A `scan` retains the complete graph as a snapshot artifact only up to 128 MiB of canonical JSON. A larger graph, such as a mod with thousands of events and hundreds of thousands of state accesses, returns the scan report with the info diagnostic `EVENT_GRAPH_SNAPSHOT_OMITTED`; comparisons then use the revisions this server holds in memory.

An assignment such as `custom_effect = yes` is reported as a missing helper only where it can execute: in effect blocks of events, decisions, focuses and on-actions, inside scope and loop effects, and in conventionally named effect blocks (`on_*`, `*_effect`, `*_effects`) of other definition files. Arguments of native effects such as `add_building_construction = { instant_build = yes }`, condition blocks such as `visible`, `available`, `allowed`, `ai_will_do`, `NOT` or `any_*`, and data fields of ideas, raids, special projects and scripted GUIs are not calls.

A read is linked to a writer of the same name when the writer is a temporary variable, a write inside a scripted helper (whose scope is decided by its caller), a scope-prefixed name such as `GER.value`, or the array behind `entries^num`. `event_target:name` reads targets saved by `save_event_target_as` and `save_global_event_target_as`; `global_event_target:name` reads only global targets. A finding is kept per owner and subject, so different flags or targets read in one event remain separate findings.

Selectors use one of these forms:

```json
{ "kind": "event", "eventId": "namespace.1" }
{ "kind": "namespace", "namespace": "namespace" }
{ "kind": "file", "sourcePath": "events/example.txt" }
{ "kind": "source", "sourcePath": "events/example.txt", "line": 40 }
{ "kind": "node", "nodeId": "event:namespace.1" }
{ "kind": "manifest", "manifest": { "eventIds": ["namespace.1", "namespace.2"] } }
```

`trace` uses `selector`; `explain_path` uses `from` and `to`; and `state_flow` may add a `stateSubject` object with `kind` and `name`. Allowed state kinds are `country_flag`, `global_flag`, `state_flag`, `variable`, `global_variable`, `array`, `event_target`, `global_event_target`, and `saved_scope`. A subject narrows the findings as well as the flow, and `data.summary.flow` gives its producers and readers inline. `scan`, `roots`, `lint` and `state_flow` apply a `selector` too. A selector that matches nothing answers `EVENT_NOT_FOUND`, `EVENT_NAMESPACE_NOT_FOUND`, `EVENT_NODE_NOT_FOUND` or `EVENT_SOURCE_NOT_FOUND` with close names, and a subject nothing uses answers `EVENT_STATE_NOT_FOUND`.

`impact` requires an `impactSubject` object with `kind` and `name`. Allowed impact kinds are `event`, `helper`, `flag`, `variable`, `array`, `event_target`, and `saved_scope`. Set `refresh: true` after source changes when a prior graph may be cached.

`maxDepth` defaults to 8 (range 1 to 64), `maxNodes` defaults to 500 (range 1 to 5,000), and `maxEdges` defaults to 2,000 (range 1 to 20,000).
`direction` defaults to `both`.
`expandHelpers` defaults to `true` for `explain_path` and `false` for the other modes.
`refresh` defaults to `true` for `scan` and `false` for the other modes.

Example `hoi4.event_inspect` arguments:

```json
{
  "mode": "trace",
  "selector": { "kind": "event", "eventId": "namespace.1" },
  "direction": "downstream",
  "maxDepth": 8,
  "maxNodes": 500,
  "maxEdges": 2000,
  "expandHelpers": false,
  "refresh": false
}
```

Example `explain_path` arguments, which explain the route from one event to another:

```json
{
  "mode": "explain_path",
  "from": { "kind": "event", "eventId": "my_namespace.1" },
  "to": { "kind": "event", "eventId": "my_namespace.5" },
  "maxDepth": 8
}
```

`from` and `to` accept any selector form and are both required in this mode.

## Render

`hoi4.event_render` produces deterministic, source-linked views of a chain. The exact `view` values are `overview`, `neighborhood`, `options`, `entries`, `reachability`, `timing`, `state`, `targets`, `scope`, `terminals`, `unresolved`, and `window`. JSON is the authoritative graph; SVG and PNG provide visual review, with HTML available for bundled navigation when requested.

### Event window preview

`view: "window"` draws the popup a player sees for an event. For one event, pass a selector of kind `event`. The workspace must have the game's `interface/eventwindow.gui` in its scan (the game folder, or a mod copy). The tool reads the event's own source and renders the vanilla window through the GUI renderer, so the result carries the GUI renderer's PNG and SVG artifacts and the cropped window as an inline image.

```json
{ "view": "window", "selector": { "kind": "event", "eventId": "namespace.1" } }
```

The window follows the event type: `country_event` and `state_event` use `EventWindow`, `news_event` uses `EventWindow_News`, `unit_leader_event` uses `EventWindow_leader`, and `operative_leader_event` uses `EventWindow_Operative`. The first three show the event's `picture`. The leader and operative windows have no event picture, so `picture` is not drawn there. Title, description and option names are localisation keys, resolved from the scanned localisation.

The result is an offline representation (`offlineRepresentation: true`), never an in-game capture. Its `fidelityNote` and `approximations` list what the preview does not reproduce:

- The engine stretches the description section to fit its text and positions the options dynamically. The preview keeps the window's source layout.
- With several `desc` or `title` blocks, the preview shows the first one without a `trigger`, or the first one when all have triggers, and reports the choice as `EVENT_WINDOW_TEXT_VARIANT_APPROXIMATED`. Triggers are not evaluated.
- Every option is listed, including options with a `trigger` (`EVENT_WINDOW_OPTION_TRIGGERS_NOT_EVALUATED`).
- An option without `name` gets the engine's default text in the game. The preview leaves it empty and warns with `EVENT_WINDOW_OPTION_NAME_MISSING`.
- An event without `picture` is drawn without a picture (`EVENT_WINDOW_PICTURE_MISSING`, info). A picture that no `.gfx` file defines is a warning (`EVENT_WINDOW_PICTURE_SPRITE_MISSING`).
- Leader portraits, operative portraits and agency logos show their default art.

The window layout is the game's, so the GUI renderer's layout lint of it (resolution drift and the like) is left out of the diagnostics and counted in `omittedGuiFindings`. If no scanned interface file defines the window, the tool answers `EVENT_WINDOW_GUI_UNAVAILABLE`.

A hidden event (`hidden = yes` or `hide_window = yes`) opens no window, so the tool answers `EVENT_WINDOW_HIDDEN_BLOCKED` and renders nothing.

For many events, pass a selector of kind `file`, `namespace` or `manifest`. The tool reads the sources once and draws the windows one after another, each as one cropped PNG artifact. `windows` lists every picture with its artifact name and finding codes, and no picture is inline.

```json
{ "view": "window", "selector": { "kind": "file", "sourcePath": "events/my_events.txt" } }
```

```json
{
  "view": "window",
  "selector": { "kind": "manifest", "manifest": { "eventIds": ["my_mod.1", "my_mod.2"] } }
}
```

A call covers 20 events, or `maxWindows` (up to 30), in source order. When more are left, the answer has `nextAfterEventId`. Repeat the call with the same selector and that value as `afterEventId`. Hidden events and unknown IDs count as covered and are listed in `skipped` with the reason.

Large overview requests return a compact overview plus bounded branch JSON/SVG/PNG resources and a coverage manifest. The manifest indexes every generated data artifact by canonical MCP resource URI, including artifacts omitted from the compact tool response. Follow those links instead of asking the agent to reason from one unreadable all-node image.

Dynamic and meta-generated targets that cannot be resolved statically remain explicit unresolved edges. The renderer never invents a destination.

`maxDepth` defaults to 4 (range 1 to 64) and `maxNodes` defaults to 120 (range 1 to 240).
`direction` defaults to `both`, and `expandHelpers`, `includeHtml`, and `refresh` default to `false`.

Example `hoi4.event_render` arguments:

```json
{
  "view": "neighborhood",
  "selector": { "kind": "event", "eventId": "namespace.1" },
  "direction": "both",
  "maxDepth": 4,
  "maxNodes": 120,
  "expandHelpers": false,
  "includeHtml": false,
  "refresh": false
}
```

## Compare

`hoi4.event_inspect` with `mode: compare` compares whole workspace event graphs. `before` and `after` each accept exactly one graph reference: `{ "revision": "<sha256>" }` or `{ "artifactUri": "hoi4-agent://..." }`. If no reference or overlay is supplied, the tool compares the previous cached revision with a fresh scan of the current source and reports an error when no prior revision is available. Comparisons refresh current source by default so normal agent file edits are detected; set `refresh: false` only when intentionally comparing cached graphs.

Set `selector` to an event, namespace, file, source location, node, or manifest to view the downstream chain in both revisions. `maxChainNodes` bounds each traversal, defaults to 1,000, and reports `selectionTruncated` when the chain exceeds the boundary. The artifact retains the full comparison and graph hashes, and its `selection` reports selected, omitted, and unattributed changes explicitly. Diagnostics without a chain owner remain unattributed. The rendered view uses the selected changed nodes.

Alternatively, compare the current graph with `proposedSources`, an in-memory list of `{ relativePath, source, expectedSourceHash? }` overlays. Set `source` to a string to add or replace source, or to `null` to delete an existing mod source. `after` and `proposedSources` are mutually exclusive. Proposed sources are analyzed without being written. The result reports added, removed, and changed definitions, edges, options, state operations, diagnostics, and route reachability.

Example `hoi4.event_inspect` comparison arguments:

```json
{
  "mode": "compare",
  "proposedSources": [
    {
      "relativePath": "events/example.txt",
      "source": "add_namespace = namespace\ncountry_event = { id = namespace.1 }\n"
    },
    {
      "relativePath": "events/obsolete.txt",
      "source": null
    }
  ],
  "render": true,
  "maxRenderNodes": 120,
  "refresh": true
}
```

## Agent workflow

A coding agent can combine the viewer with repository instructions, skills, and other tools:

1. call `hoi4.event_inspect` with `scan` or `roots` to locate the chain;
2. use `trace`, `explain_path`, `state_flow`, or `impact` for the current task;
3. read linked JSON evidence only when the compact summary is insufficient;
4. edit event source with the agent's normal file-editing workflow;
5. call `hoi4.event_inspect` with `mode: compare` and `lint`, then `hoi4.event_render` to review the result; comparison refreshes the edited source by default.

Static analysis cannot prove runtime conditions, random outcomes, delayed scheduling, or arbitrary meta-generated text. Those limits are reported in diagnostics and artifacts rather than hidden or guessed. The server never launches or captures Hearts of Iron IV.
