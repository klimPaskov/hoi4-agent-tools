# Maps

Generate a new world, split states and reshape provinces. Preview the map and update the scripts that refer to it.
Use `hoi4.map_inspect` and `hoi4.map_rewrite` for provinces, states, regions, supply, railways, positions, ownership, resources, buildings and localisation.

## Generate a world from one image

Put a PNG, JPEG or WebP reference in your mod workspace, then call `hoi4.map_rewrite`:

```json
{
  "operations": [{ "kind": "create_world", "reference": { "imagePath": "references/sketch.png" } }]
}
```

For a first run, copy the project-owned [synthetic hand sketch](images/reference-maps/sketch.png) to `references/sketch.png` in your mod. The [synthetic flat political map](images/reference-maps/political.png) is another ready-made input; copy it to `references/political.png` and change `imagePath` accordingly. The examples are intentionally small and contain no third-party artwork.

The server generates the complete map and supporting country/state files in one validated atomic rewrite. No country list, manual masks, coordinates or separate apply call is required. `workspaceId` defaults to the current mod, and the operation ID defaults to `world`. The default reference world is 5632 by 2048 pixels; the artwork retains its aspect ratio within sea padding. Set `width` and `height` to choose other multiples of 256 within the map pixel budget. Reference defaults group 12 provinces per state, 60 land provinces or 30 sea provinces per strategic region, and request 80 rivers; explicit values override these defaults.

Add `"preview": true` at the top level to return offline reference, terrain and political PNGs, a comparison and counts without changing mod files. Repeat the request without `preview` to apply it. Preview uses the same extraction, generation and validation as application, and never launches the game.

Use a cleaned, unlabelled raster for production generation. Handwriting, sheet joins and map frames can become false islands or relief. Keep the original unchanged, remove these marks in a separate reference, compare its coastlines with the original, then inspect the terrain preview before writing. Supply reviewed names through `reference.labels` and `reference.cities`; an explicit label list, including an empty list, prevents OCR from adding unreviewed names. The server does not automatically redraw artwork or promise lossless interpretation of every map. Offline validation is separate from [native campaign acceptance](https://github.com/hoopsmc/hoi4-agent-tools/blob/v4.1.0/docs/evaluations/worldgen_acceptance_2026-10-15.md).

Reference worlds enable `startingScenario` by default; procedural worlds keep it off unless requested. The starter includes a bookmark, country histories, provisional councils, recruitable infantry templates, two equipped divisions per country, stockpiles, an infantry production line, supply and building positions. `worldName` sets the bookmark title. Demographics, industry and ownership remain provisional. Existing world events, decisions, startup hooks and country-specific AI strategy folders are replaced; shared game systems remain dependencies and can report unused-definition warnings. Generated names use the localisation replacement folder, and explicit country color declarations match the flags. Inherited country tags receive inactive histories. The adjacent launcher `.mod` file must mirror the generated `descriptor.mod` replacement paths. The server cannot enable a launcher playset or test a campaign.

Regeneration records generated paths and hashes in `.hoi4-agent-world.json`. A recorded path outside what a world manages (such as a file another tool registered) is left alone, dropped from the inventory and reported as `MAP_WORLD_OUTPUT_RECORD_IGNORED`; an unsafe or duplicate path refuses the inventory. It removes obsolete recorded outputs through the same atomic rewrite and refuses to overwrite recorded files edited since generation. Preserve that inventory. Unrelated authored files are not deleted; validation can block a rebuild if they conflict with the generated world. Large world diffs remain linked evidence so counts and preview images fit within the MCP response budget.

Automatic interpretation recognizes visual land/water and terrain cues, derives relief and drainage, and uses flat political colors when available. Offline English OCR supplies candidate names and city locations; recognized text bounds are masked before terrain classification so ocean labels do not become islands. Masks near a coastline can soften its detail and produce a review warning. Decorative text, handwriting, unknown languages and visually ambiguous borders may be missed or misclassified; diagnostics identify uncertain interpretation and deterministic defaults. Population, resources, buildings and country ownership inferred from artwork are generated assumptions, not historical facts or a balance assessment.

Optional `reference` controls refine the same call:

| Field                                                       | Meaning                                                                                                                                                                                                                                                                                                                                                                                           |
| ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `politicalImagePath`, `terrainImagePath`, `heightImagePath` | Additional aligned workspace images for political regions, terrain cues or grayscale height.                                                                                                                                                                                                                                                                                                      |
| `mode`                                                      | `auto`, `illustrated`, `satellite`, `sketch`, `political` or `grayscale`.                                                                                                                                                                                                                                                                                                                         |
| `crop`                                                      | `{x,y,width,height}` in original source pixels.                                                                                                                                                                                                                                                                                                                                                   |
| `ignoreMasks`                                               | Polygons that exclude legends, frames or decorative areas.                                                                                                                                                                                                                                                                                                                                        |
| `annotations`                                               | `{kind,polygon}` semantic polygons: sea, land, plains, lake, forest, desert, mountain, snow, volcano, hills, marsh or jungle.                                                                                                                                                                                                                                                                     |
| `riverAnnotations`                                          | Paths for known rivers.                                                                                                                                                                                                                                                                                                                                                                           |
| `palette`                                                   | `{kind,color:{r,g,b}}` color cues for the same semantic kinds, plus `impassable_mountain`: mountain land no army may enter (ADR 0079), which reads as mountain for terrain, colour, snow and relief and becomes impassable states.                                                                                                                                                                |
| `coastDetail`                                               | Detail preservation from 0 to 1.                                                                                                                                                                                                                                                                                                                                                                  |
| `paletteMatch`                                              | `nearest` (default) snaps each pixel to the closest `palette` colour. `exact` requires every pixel to equal a palette colour and trusts the classes as painted (no text masking, cleanup, smoothing or political inference; thin painted water stays water); any other colour fails with `MAP_REFERENCE_PALETTE_UNKNOWN_COLOR`, listing up to 16 colours with counts and five source pixels each. |
| `fit`                                                       | `contain` (default) centres the picture with sea padding. `frame` maps the picture, or its `crop`, onto exactly `width` x `height` (both required, same shape within 1%, else `MAP_REFERENCE_FRAME_ASPECT`) and reads it at the frame resolution instead of the 3,072-pixel working copy.                                                                                                         |
| `cities`                                                    | `{name,x,y,countryTag?}` reviewed city and optional capital anchors. `countryTag` must name a generated country.                                                                                                                                                                                                                                                                                  |
| `labels`                                                    | `{name,x,y,kind}` reviewed names for `state`, `country`, `city`, `sea`, `region`, `mountain` or `geography`; useful for handwritten or ambiguous labels.                                                                                                                                                                                                                                          |

Land drawn as `snow` is plains in play and ordinary land in `terrain.bmp`, with seasonal snow, as the base game's northern lands are: a strategic region drawn mostly as snow takes the weather of at least latitude 0.7 (0 at the equator, 1 at the map's top and bottom), so its winters bring snow. Permanent snow, which the game draws as bright ice, is kept to drawn snow in the tenth of rows nearest each pole (ice caps, index 19), drawn snow at height 150 or more (index 16), and the snow lines of ranges and painted mountains (index 16). The operation's `permanentSnow` moves the two thresholds, `{ "iceCapLatitude": 0.97, "peakHeight": 200 }` for a world whose inhabited north reaches the top rows (1 turns ice caps off, 256 high ground), or `"snowlines"` keeps permanent snow only above the snow lines. With `relief.painted`, drawn high ground stands well above the base game's, so a `peakHeight` of 150 to 200 can take whole painted ranges: start near 230 and read the share note. Painted mountains, volcanoes and impassable land also keep permanent snow above a snow line of their own, from 232 at the equator to 140 at the poles; `permanentSnow.paintedHeight` keeps that line at or above its height, and 256 removes it. On a 5,120 by 2,560 world with 29% of its land drawn as snow, `0.97` and `230` left 0.9% permanent snow, and the defaults 9.5%. `MAP_PERMANENT_SNOW_SHARE` reports the permanent-snow share of the land against the base game's 0.76%, with the `rim` and `wall` seam ranges counted apart, the thresholds used, and `bySource`, which counts the pixels above range snow lines, above painted snow lines and on drawn snow apart; it is a warning above four times that share. A `synthesisCheck` preview estimates the same share without a write, as `MAP_PERMANENT_SNOW_ESTIMATE` and `synthesisCheck.permanentSnow`: it applies the same rule to the half-resolution relief the check builds, so try thresholds there and read the exact share at the write. On the test world the estimate was within 1% of the written share; the full-resolution detail of the heights makes the difference.

`create_world` gives a world an Earth-like climate by default: warm at the middle row and cold toward the top and bottom edges. `climate.temperatureRamp` replaces it with the annual mean temperature (-30 to 30 C) at rows of the map, `y` from 0 at the top edge to 1 at the bottom edge, linear between rows. For example `{ "temperatureRamp": [{ "y": 0, "temperature": -12 }, { "y": 1, "temperature": 26 }] }` makes a world that is cold in the north and warm all the way to the south edge. Region weather, terrain classes and ice caps follow the ramp, with northern seasons everywhere. The snow line of painted mountains still follows the default latitude.

Reviewed geography labels preserve names for lakes, rivers, forests and other features in localisation and generated-world provenance. They do not invent a native HOI4 map entity or turn a geographic label into a city or victory point.

All annotation positions and polygons use normalized 0 to 1 coordinates relative to the original, uncropped reference, with the origin at its top left. Crop uses source pixels instead. Explicit `countries` on the operation supplies reviewed country tags, names, colors and relative shares. If borders or names cannot be inferred reliably, the server generates named defaults and reports the assumptions. Manual controls are optional and never change the original image.

### Registered drawings and import evidence

A picture made of several drawn sheets, each at its own place, scale or orientation, is registered onto the world frame with `reference.sheets` (inline) or `reference.sheetsPath` (a workspace-relative `.json` file read with the same guards as `geographyPath`). The document is [reference-sheets version 1](../schemas/reference-sheets.schema.json):

```json
{
  "version": 1,
  "source": { "width": 17520, "height": 12720 },
  "fill": "sea",
  "sheets": [
    {
      "id": "cold",
      "box": [0, 0, 0.395, 0.245],
      "anchor": [0.043, 0.087],
      "target": [0.04, 0.17],
      "scale": [1.037, 1.506]
    },
    {
      "id": "east",
      "box": [0.036, 0.5, 0.4, 1],
      "anchor": [0.142, 0.7],
      "target": [0.89, 0.618],
      "scale": [-1.13, 1.66],
      "order": 1
    }
  ]
}
```

Each sheet maps picture coordinates to world coordinates as `world = target + scale * (picture - anchor)` per axis (a negative scale mirrors), or by `affine: [a, b, c, d, e, f]`. `box` is the sheet's part of the picture, `clip` an optional polygon that cuts it out of its box, and `order` decides which sheet wins where targets overlap; two overlapping sheets of equal order are refused. World pixels outside every sheet are open sea (`fill: "sea"`) or an error (`"error"`). `source` pins the picture size and optionally its SHA-256, so registrations made for one picture are never applied to another. Sheets imply `fit: "frame"`; `width` and `height` are required.

The picture is read once at the resolution the sheets need (one working pixel per world pixel for the most enlarged sheet, at most 32 million pixels), each world pixel is sampled from its sheet (nearest under `paletteMatch: "exact"`, bilinear otherwise), and the registered picture is classified as one frame-aligned picture from which every map layer derives. With sheets, `annotations`, `ignoreMasks`, `riverAnnotations`, `labels` and `cities` use world coordinates, and recognised text is never used as a name. `crop` and the aligned political, terrain and height pictures cannot be combined with sheets yet.

A request with sheets, `fit: "frame"`, `paletteMatch: "exact"` or a geography model beside the picture returns import evidence: `map-import-report.json` (sheet coverage and hidden pixels, class shares and, with a model, the land agreement: intersection over union, land only in the picture or only in the model, the twelve worst 128-pixel cells, and model sites, volcanoes and river ends on the wrong surface), `map-import-classes.png`, `map-import-alignment.png` (the picture darkened, its coast in red and the model's in yellow) and, with sheets, `map-import-registration.png`. Land agreement below `reference.agreement.minLandIou` (default 0.85) is the error `MAP_IMPORT_SOURCES_DISAGREE`, which blocks the write; below `warnLandIou` (default 0.95) it is a warning. A preview with a model checks the model, the registration and the agreement without planning a map and reports the figures in `data.import`. See ADR 0067.

Only relative paths inside the authorized mod workspace are accepted. URLs, absolute paths, traversal, generated storage and symlink escapes are refused. The source is bounded to 1 GiB and 300 million decoded pixels; analysis uses a reduced working PNG up to 3072 pixels per side, or, with `fit: "frame"`, a copy at the frame resolution (never enlarged, at most 32 million pixels; nearest-neighbour reduction under `paletteMatch: "exact"`, so no new colours appear). The verified source handle is streamed into an exclusive private temporary snapshot, and the same copied bytes are hashed and decoded; the snapshot is removed on completion, failure or cancellation. The original SHA-256 is checked again before writing, using a streaming read, so replacing the source after preparation blocks application. CI image fixtures are synthetic and project-owned. Attributed comparison images may be published separately with permission and remain outside the npm package.

## Describe a world as a geography model

A reference picture says where land and water are. A geography model says what the world is: seas, lands, mountain ranges with passes, volcanoes, rivers from a lake to a sea, lakes, forests and deserts, straits, sites and climate, each with an id and a name. `create_world` accepts one as `geography` (inline) or `geographyPath` (a workspace-relative `.json` file of at most 4 MiB; prefer the file for anything beyond a few hundred vertices). It may stand alone or accompany a `reference` picture. [geography-model.schema.json](../schemas/geography-model.schema.json) is the complete schema; [ADR 0055](adr/0055-geography-model-input.md) records the design.

Preview it before anything else:

```json
{
  "preview": true,
  "operations": [
    {
      "kind": "create_world",
      "width": 5120,
      "height": 2560,
      "geographyPath": "geography/world.json"
    }
  ]
}
```

The preview validates the model, resolves its ids and areas, and returns `map-geography-overlay.png` (every feature drawn with its id; defects outlined in red for errors and orange for warnings) and `map-geography-report.json` (resolved ids, areas in frame units and pixels, lengths, resolved references, climate and every diagnostic), with a summary in `data.geography`. It reads only the model: no map is planned and no mod file changes. The overlay is an offline drawing, not a game screenshot.

A request without `preview` builds the world from the model: land, relief, lakes and rivers are synthesised (see [Relief and rivers from a model](#relief-and-rivers-from-a-model)). A model with errors is blocked with `MAP_GEOGRAPHY_INVALID`. Biomes, climate, fertility, region terrain shares and sea ice belong to a later stage: a model that declares them is blocked with `MAP_GEOGRAPHY_SYNTHESIS_UNAVAILABLE`, whose message names the parts, and the preview's `data.geography[].synthesis` and `unsupported` say so beforehand. Nothing is written when a request is blocked.

A model is one object with `"version": 1` and any of these arrays. Unknown keys are refused.

| Array       | Feature and main fields                                                                                                                                                                                                           |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `seas`      | `polygons` (outer rings), optional `holes`, `depthClass` (`shelf`, `open`, `abyss`), `ice` 0 to 1, `kind` (`ocean`, `sea`, `gulf`, `bay`, `fjord`)                                                                                |
| `lands`     | `polygons`, `holes`, `kind` (`continent`, `island`, `archipelago`, `peninsula`), `region`, default `biome` and `fertility`, `elevationBase`, `coastDetail`                                                                        |
| `regions`   | `polygons` (optional), `terrain` target shares, `density` (`provincesPerState` as `[smallest, usual, largest]`, `provinceAreaPx`), `impassable` (the land inside its `polygons` becomes impassable states and the highest ground) |
| `ranges`    | `path` (points, each optionally with `halfWidth` and `peak`), `closed`, `halfWidth`, `peak`, `profile` (`ridge`, `massif`, `escarpment`, `wall`), `asymmetry`, `snowline`, `spurs`, `barrier` (`none`, `impassable`, `fort-line`) |
| `passes`    | `range` with `at` (0 to 1 along the range), or a `position` point (the range is found for you), `width`, `depth`, `fort` 0 to 5                                                                                                   |
| `volcanoes` | `at`, `radius`, `peak`, `crater`, `active`                                                                                                                                                                                        |
| `plateaus`  | `polygons`, `height` (a low value makes a basin or chasm), `edge` (`cliff`, `ramp`)                                                                                                                                               |
| `rivers`    | `source` (point or `{lake}`), `mouth` (point, `{sea}`, `{lake}` or `{river}` for a tributary), `via` points, `size` 1 to 5, `delta`                                                                                               |
| `lakes`     | `polygons` or `center` with `radius`, `depthClass`, `outflow` (a river id), `gameplay` (`lake`, `inland-sea`)                                                                                                                     |
| `biomes`    | `kind` (`forest`, `desert`, `marsh`, `ice`, `plains`, `farmland`, `jungle`, `steppe`, `tundra`, `hills`), `polygons`, `density`, `fertility`, `z` priority                                                                        |
| `straits`   | `between` (two points on land or `{land}` ids), a `path` through the water, or both; `rule` (`open`, `army-closed`, `navy-closed`), `width`                                                                                       |
| `sites`     | `kind` (`capital`, `city`, `fortress`, `port`, `ruin`, `temple`, `mine`, `landmark`), `at`, `importance` 1 to 5, `country`, `onWater`, `lake`                                                                                     |
| `roads`     | `path`, `importance` 1 to 3                                                                                                                                                                                                       |
| `places`    | `kind` (`cape`, `bay`, `gulf`, `peninsula`, `reef`, `landmark`, `other`), `at`: a name for later naming stages, on any surface                                                                                                    |
| `climate`   | `windFrom` (compass bearing the wind comes from), `temperature` (`warm` and `cold` degrees Celsius), `warmBandY`, `rainScale`, `seasonality`                                                                                      |

Every feature also takes `id` (letters, digits, `_`, `.`, `-`; unique across the whole model), `name`, `tags` and `note`. Coordinates are normalised to the whole world frame, origin top left, x east and y south, like `reference.labels`; a point is `{"x":0.3,"y":0.4}` or `[0.3, 0.4]`. Lengths (`radius`, `halfWidth`, `width`) are fractions of the map width, so a circle stays round at any aspect ratio. Heights (`peak`, `height`, `elevationBase`) are 0 to 1 of the relief scale. A polygon has 3 to 2,000 vertices, a path 2 to 2,000; a model has at most 4,000 features and 200,000 vertices and points. Order does not matter: features are sorted by id, rings oriented and defaults filled, and the report carries a `modelHash` that is the same for the same world however it was written.

A model that needs an edit is reported by `MAP_GEOGRAPHY_*` diagnostics that name the feature. Errors: `ID_DUPLICATE`, `RING_DEGENERATE`, `RING_SELF_INTERSECTION`, `POLYGONS_OVERLAP`, `HOLE_OUTSIDE`, `HOLES_WITHOUT_POLYGONS`, `REF_UNKNOWN`, `REF_KIND`, `PASS_SHAPE`, `PASS_OFF_RANGE`, `RIVER_SOURCE_NOT_LAND`, `RIVER_MOUTH_NOT_WATER`, `RIVER_CYCLE`, `LAKE_SHAPE`, `LAKE_NOT_IN_LAND`, `LAKE_OUT_OF_FRAME`, `VOLCANO_NOT_ON_LAND`, `VOLCANO_CRATER_RADIUS`, `STRAIT_SHAPE`, `STRAIT_ENDPOINT`, `STRAIT_SAME_LAND`, `SITE_IN_WATER`, `BIOME_CONFLICT` (different kinds overlap at the same `z`), `BIOME_OVER_WATER`, `PATH_DEGENERATE`, `CLIMATE_TEMPERATURE_ORDER`, `REGION_DENSITY_ORDER`, `NO_LAND` (no lands and no reference picture), `LIMIT_FEATURES` and `LIMIT_POINTS`. Warnings: `LAND_OVERLAP`, `SEA_OVER_LAND`, `LAKE_TOO_SMALL`, `LAKE_OUTFLOW_MISMATCH`, `PASS_OVERLAP`, `VOLCANO_OVERLAP`, `RANGE_ON_WATER`, `PATH_SELF_INTERSECTION`, `RIVER_VIA_NOT_LAND`, `STRAIT_PATH_ON_LAND`, `STRAIT_NO_WATER`, `SITE_DUPLICATE_POSITION`, `REGION_EMPTY`, `REGION_TERRAIN_SUM`, `NAME_DUPLICATE`, `RING_DUPLICATE_VERTEX`, `PATH_DUPLICATE_VERTEX`, `FEATURE_IN_EDGE_BAND` and `DIAGNOSTICS_TRUNCATED` (more than 1,000 findings; the worst severity is kept). A file that cannot be used at all fails the call instead, with `MAP_GEOGRAPHY_PATH_INVALID`, `SOURCE_TOO_LARGE`, `JSON_INVALID`, `SCHEMA_INVALID` or `SOURCE_AMBIGUOUS`. A point within 0.003 map widths of a coast counts as land, so a river mouth or a port drawn on the shore does not fail on a simplified coastline; the error for an inland mouth reports its `inlandDistance` so it can be snapped.

`FEATURE_IN_EDGE_BAND` marks land, plateaus, ranges, volcanoes, sites, passes and river points inside `max(192 pixels, 4% of the width)` east and west or 64 pixels north and south of the frame, because the game wraps the map horizontally. It is a warning, and an error when the request sets `edge.mode` to `sea-band` (`rim`, `wall` and `none` skip it).

`geographyPath` follows the rules of `reference.imagePath`: relative paths inside the authorized mod workspace only; URLs, absolute paths, traversal, symlink and junction escapes are refused; the file is read once, its SHA-256 is taken from the bytes that are parsed, and a change after preparation blocks the write as stale. A file that is not JSON or does not match the schema is an error, not a partial preview. CI models are synthetic and project-owned.

### Relief and rivers from a model

`create_world` with a geography writes `heightmap.bmp`, `world_normal.bmp`, `rivers.bmp`, the land and lake mask, and the permanent-snow terrain from the model; every other output follows the usual generator. Without a geography nothing changes. [ADR 0056](adr/0056-terrain-relief-and-hydrology-synthesis.md) records the design.

| Input            | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| ---------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `relief.scale`   | `vanilla` (default), `low` (everything above the lowland 25% lower) or `dramatic` (15% higher).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `relief.detail`  | 0 to 1, default 0.5: full-resolution roughness.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `relief.painted` | With a reference picture: `true` or `{falloffPx, mountainPeak, hillsPeak, volcanoPeak, impassablePeak}`. Raises the macro relief toward the picture's painted mountain, hills and volcano classes before the rivers are routed, so the drawn ranges stand out and the model's rivers flow around them. Each class is blurred over `falloffPx` (default 24; below 16 the slopes steepen fast), mountains follow ridged noise, a cell keeps the model's height where that is higher, and painted mountains get permanent snow above a height that falls from 232 at the equator to 140 at the poles. Peaks are 0 to 1 on the range scale (defaults 0.82, 0.27, 0.9, 0.95). A declared pass keeps the saddle carved for it: inside its corridor the raise is capped at the saddle level, so a painted or impassable range over a pass does not fill it (`MAP_PASS_NOT_LOWER`). Impassable land is raised even when this is off. `MAP_RELIEF_PAINTED` reports the cells raised. |
| `rivers`         | `{ "density": 0.02 }`: the share of land pixels the unnamed network covers (0 to 0.04, default 0.02; never more than 2.5% of the land or 130,000 pixels in all). An integer instead limits the number of unnamed river systems.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |

What each feature becomes. Heights are heightmap values: land from 96, sea 89 (ADR 0053), a crest of `peak` stands at `100 + 148 * peak`, a plateau of `height` at `96 + 148 * height`, and the base game reaches 239 (the synthesis stops at 252).

- **Lands** take `elevationBase` for their lowland (`100 + 38 * elevationBase`, about 106 by default) and `coastDetail` for the roughness of their coast; the coast ramps from 96 over six pixels.
- **Ranges** rise along their path to their `peak` and fall to the lowland over their `halfWidth`: `ridge` has a sharp crest over a foothill apron, `massif` flat shoulders, `escarpment` a steep face on the side the `asymmetry` points to (right of the path as drawn when it is 0 or positive) and a long back slope, `wall` almost vertical sides. `asymmetry` widens one side; `spurs` (0 to 1) sets how many side ridges leave the crest; a `snowline` turns the ground above it into permanent-snow terrain; a `barrier` of `impassable` or `fort-line` marks the range in the barrier field outside its pass gaps. Crests wander up to 30% of the half-width off the drawn path.
- **Passes** cut a saddle `depth` deep and about two and a half pass widths long into the crest of their range.
- **Volcanoes** are cones from the rim of a `crater`, with radial gullies; the crater bowl is eight height units deep or more.
- **Plateaus** blend to their height inside the polygon with a short cliff or a ramp; height 0 is the land floor and, inside higher ground, a chasm.
- **Lakes** are carved out of the land and lie at 89; a lake with an `outflow` river starts that river on its lowest or nearest free shore.
- **Rivers** are routed over the land from the source (or lake shore) through the `via` points to the mouth, with bends (a point mouth that the course already passes through, as when the last `via` lies within a half-resolution cell of it, ends the river there), so a mouth that lies across a range or on another landmass is an error. Tributaries (`mouth: { river }`) join with a red pixel (index 1), a `delta` river splits into two distributaries that start in a yellow pixel (index 2), the main branch of every connected river has one green source (index 0), and widths from 3 to 11 follow the catchment and never narrow downstream. The network of unnamed rivers drains the rest of the land into them. Rivers avoid the high ground, keep a pixel apart, never form a 2 x 2 block and flow downhill in the written heights.

The synthesis checks its own output and reports: `MAP_RELIEF_SYNTHESIZED` (info: land median, 99th percentile, maximum, mean step per half-resolution pixel, river pixels and share, the first named rivers), `MAP_PASS_NOT_LOWER` (error: a pass that is not lower than the crest either side), `MAP_RIVER_UNREACHABLE_MOUTH` (error: a named river that cannot reach its mouth over land or would climb more than 22 height units), `MAP_RANGE_CREST_LOW`, `MAP_VOLCANO_NO_CRATER`, `MAP_RELIEF_FLAT`, `MAP_RIVER_STRAIGHT_RUN` (more than 3% of river pixels on straight 41-pixel stretches; the base game has 1.1%), `MAP_RIVER_DENSITY` and `MAP_RIVER_PIXEL_ROUTE_INCOMPLETE` (warnings), and `MAP_LAKE_ENDORHEIC` and `MAP_RIVER_STREAMS_DROPPED` (info). They need the model, so `hoi4.map_inspect` cannot repeat them on an existing mod; the [appearance validators](#appearance-validation) read every file written.

Measured on the project's synthetic large fantasy model at 5,120 x 2,560 (13.1 million pixels): land median 110, 99th percentile 222, maximum 244, mean height step 1.02 per half-resolution pixel (base game: 107, 213, 239 and 0.97), 6.0 million land pixels with 129,987 river pixels (2.16%, 88 connected rivers, no 2 x 2 block, one source each, 1.6% of river pixels on straight stretches), and about six seconds and 450 MB for the synthesis.

Not synthesised yet: biomes, climate, fertility, tree and colour-map classes from the model, sea ice, and the render layers for relief and rivers. [ADR 0094](adr/0094-connected-terrain-system.md) records the direction: one chain of fields (uplift, erosion, drainage, rivers, temperature, moisture, then terrain, colours and trees per pixel) that replaces the special rules step by step, never reading terrain or trees from province borders. Straits, passes, walls, ports, development and names are described in [Crossings, ports, development and names from a model](#crossings-ports-development-and-names-from-a-model). With a reference picture the picture still gives the coast and the terrain classes; its elevation and river hints are replaced. A reference picture's rivers are not routed.

## Inspect and navigate the complete map

`hoi4.map_inspect` finds map problems and returns a full-map PNG plus a searchable, clickable HTML navigator by default. The navigator supports pan, zoom, fit-to-map, search by numeric ID, localisation key, or localised name, and exact click lookup for province, state, and strategic-region IDs. Hovering reports both top-left bitmap coordinates and bottom-left HOI4 map coordinates.

The linked JSON catalog contains every active province definition, state, and strategic region with resolved names, alternate localisation values, source paths and lines, raster bounds and centers, memberships, neighbors, victory points, resources, buildings, ports, supply nodes, railways, normal and special adjacencies, building positions, unit positions, weather positions, and entity locators. Large catalog and render data remain in MCP resources instead of filling the agent prompt.

Use `query` for a compact name or ID result list and `coordinates` for exact pixel or map-coordinate lookup. Use `provinceIds`, `stateIds`, and `regionIds` for focused records. Up to 32 selected provinces can also produce exact geometry as maximal `[y, startX, endXExclusive]` row runs. When none of the requested ids exists, the call answers `MAP_ENTITY_ID_NOT_FOUND` with the highest id of each kind, before any validation or render. A selection with some known ids reports the unknown ones.

Set `lookupOnly: true` for coordinate, query, and selected-ID lookups without full validation, the complete catalog artifact, overview rendering, or province geometry export. The lookup artifact contains only the requested matches and source revision. Use full inspection for allocation previews or province row runs.

`hoi4.map_inspect` accepts these fields:

| Field                | Default and limits               | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                |
| -------------------- | -------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `provinceIds`        | `[]`, at most 32                 | Province records to return, with exact geometry row runs.                                                                                                                                                                                                                                                                                                                                                              |
| `stateIds`           | `[]`, at most 1,000              | State records to return.                                                                                                                                                                                                                                                                                                                                                                                               |
| `regionIds`          | `[]`, at most 1,000              | Strategic-region records to return.                                                                                                                                                                                                                                                                                                                                                                                    |
| `query`              | optional, at most 256 characters | Name, localisation key, or ID search.                                                                                                                                                                                                                                                                                                                                                                                  |
| `queryLimit`         | 100, range 1 to 1,000            | Maximum `query` matches.                                                                                                                                                                                                                                                                                                                                                                                               |
| `coordinates`        | `[]`, at most 100                | `{ "kind": "pixel", "x", "y" }` with top-left bitmap pixels, or `{ "kind": "map", "x", "z" }` with HOI4 map coordinates.                                                                                                                                                                                                                                                                                               |
| `lookupOnly`         | `false`                          | Return only the requested lookups, as described above.                                                                                                                                                                                                                                                                                                                                                                 |
| `includeOverview`    | `true`                           | Render the full-map PNG and navigator; set `false` to skip the overview render.                                                                                                                                                                                                                                                                                                                                        |
| `allocationRequests` | `[]`, at most 100                | Preview the next free identifiers: `{ "kind": "state", "requestedId"? }` or `{ "kind": "province", "requestedId"?, "requestedColor"? }`, where `requestedColor` is `{ "r", "g", "b" }`. Not accepted with `lookupOnly`.                                                                                                                                                                                                |
| `quality`            | `false`                          | Also measure border naturalness (see [Border naturalness](#border-naturalness)). Full inspection only; not accepted with `lookupOnly` or a rendered view.                                                                                                                                                                                                                                                              |
| `qualityScope`       | none                             | With `quality`: measure only the borders of the states `owners` own or of `stateIds` (either adds provinces), cut to a pixel `box` `{ x, y, width, height }`. A border counts when either side is inside, so a country is measured against its neighbours; `data.quality.scopePixels` gives the size. A scope that selects nothing is reported as `MAP_BORDER_QUALITY_UNAVAILABLE` (`MAP_BORDER_QUALITY_SCOPE_EMPTY`). |

Give `hoi4.map_inspect` a `layer`, `overlays`, `scale`, `tile` or `area` to render that view instead of validating; the result is the same complete catalog and navigator drawn with the chosen base layer and overlays, and lookups (`query`, `coordinates`, IDs) belong in a separate call. Base layers include province, state, strategic region, terrain, continent, owner, controller, cores, claims, and coast. Overlays include coastlines, ports, victory points, resources, state and province buildings, supply nodes, railways, adjacencies, building, unit, and weather positions, and `border-quality` (see [Border naturalness](#border-naturalness)).

A rendered view takes `layer` (default `province`), up to 12 `overlays`, and an integer `scale` from 1 to 16 (default 1).

Pass `tile: { x, y, width, height }` for a reusable bounded PNG, JSON, and HTML view of one top-left bitmap area. The tile preserves the selected base layer and overlays, and its JSON records raster dimensions and province IDs in the area. Identical source revisions and render settings produce identical artifact hashes.

Pass `area: { provinceIds, stateIds, regionIds, padding }` to render the exact bounding area of those map entities with optional pixel padding. The result reports the resolved tile coordinates. An unknown ID or an area larger than 2,048 pixels in either direction is explicit, so a narrower selection can be requested.

### The look layer

`layer: "look"` draws the chosen `tile` or `area` the way the game draws the map, so a change to the map's textures, colour map, heightmap, terrain or rivers can be judged without starting the game. It reads the mod's map files with the base game's as fallback (`terrain.bmp`, `heightmap.bmp`, `rivers.bmp`, `world_normal.bmp`, and in `map/terrain/` the ground atlas and its normal maps, the land and water colour maps, the sea floor, the snow textures and the border textures). The maths is the game's own shader maths, reimplemented from the shader files that ship with the game:

- the ground: the atlas texture of each `terrain.bmp` index (the `texture` of its `common/terrain` entry) blended between the four nearest pixels, the colour map overlaid at the game's strength, the atlas detail normal turned into the world normal map's frame, and the day light of the game's ambient cube and sun;
- snow, when `look.snow` is above 0: the snow texture over the flat ground, with the game's noise and snow normal;
- the water: drawn where the heightmap is under the shore height, a sea floor texture lit and mixed with the water colour map by depth, half reflection, darkened and lit as the game's water shader does;
- borders: province, state and country lines from the game's own border textures at the game's border width, with the game's camera fade, and sea province and sea region lines;
- rivers from `rivers.bmp`, thin and pale.

`look.width` (256 to 4096, default 1920) is the output width in pixels and so the zoom: the box is scaled to it. `look.mode` is `terrain` (default) or `political`, which adds the game's gradient border: each owner's colour rises toward its border, with a dark thick edge, on land and over the sea next to its coast.

The result lists in `data.look.notDrawn` every game effect the render leaves out (the camera tilt, weather and the place of snow, fog of war, bloom, shadows and specular light, water waves, tree and building models, names and icons), and which values are estimated because the game sets them at run time (the sun direction, the exposure, the gradient border width and the camera height). `data.look.missing` names a texture it could not read (the render then runs without it) and `data.look.files` the files it used. It is an approximation to judge the look of the map by, never a capture. The PNG and its JSON record are the artifacts. A before and after pair needs two calls, one for each mod root.

Political mode needs owners: when no land province of the box has one, the call answers `MAP_LOOK_NO_OWNERS` rather than drawing the terrain picture. Check that `history/states` is read; a folder reached through a junction or symbolic link is not indexed.

## Border naturalness

A map can be structurally valid and still look artificial because its borders ignore the land. `hoi4.map_inspect` with `quality: true` measures how well province, state, strategic-region and country borders follow natural lines, and the `border-quality` overlay shows where they do not. The measurement is offline, deterministic and bounded; it reads `provinces.bmp` and the definitions, the states and regions, and (when present and the size of the province map) `heightmap.bmp`, `rivers.bmp` and `terrain.bmp` with the `common/terrain` entries. A bitmap that is absent or of another size is skipped, listed in `data.quality.skippedInputs` and reported as `MAP_BORDER_INPUT_MISSING`.

A **border** is a land-to-land pixel edge between two different groups of provinces (the east-west seam counts); the coast is counted apart. A border lies on a **natural feature** when it is within 2 pixels of a river, within 1 pixel of a steep height gradient (central difference of at least 2 per pixel), within 1 pixel of a lake, or within 1 pixel of a change between obstacle terrain classes (mountain, forest, jungle, marsh) in `terrain.bmp`. Each layer reports:

| Field                    | Meaning                                                                                                                                                                                       |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `alignment`              | Share of border length in the barrier set (rivers, slopes, lake shores).                                                                                                                      |
| `baseRate`, `enrichment` | Share of all land on the same features, and `alignment / baseRate`. 1 is chance; vanilla is 1.35 to 1.46, the engineering target 1.6. Null (`not-meaningful`) when the base rate is under 2%. |
| `naturalShare`           | The plain share of border length on any natural feature, terrain changes included; `naturalShareWithCoast` also counts the coast as a natural line.                                           |
| `straightFraction`       | Share of samples (every seventh border pixel) whose 24-pixel window of the same border is a straight line (RMS under 0.9 pixel). Vanilla country borders 0.11, target at most 0.12.           |
| `longRunShare`           | Share of border length in straight segments longer than 60 pixels after simplification (tolerance 3).                                                                                         |
| `artificialRuns`         | Count and longest length of stretches that follow no feature.                                                                                                                                 |
| `worstRuns`              | The longest artificial runs (three inline, twenty in the artifact) with both sides, ends, length and chord, so a fix can target them.                                                         |

`MAP_BORDER_ARTIFICIAL_REVIEW` (warning) names a layer below the targets (enrichment 1.6 for every layer; straightness 0.12 for region and country, 0.25 for state, none for province because province borders are shorter than the window). `MAP_BORDER_NOT_MEANINGFUL` (info) means the map has almost no rivers or slopes to align to. `MAP_BORDER_QUALITY_UNAVAILABLE` (warning) means the map has no raster or exceeds the border-edge budget (8 million edges; a vanilla-size map has about 0.4 million). These diagnostics never fail validation. The complete report is the artifact `map-border-quality.<revision>.json`.

Measured with this implementation (the plan's script gave the enrichment values in brackets):

| Map                                           | Layer    | Enrichment  | Natural share | Straight samples |
| --------------------------------------------- | -------- | ----------- | ------------- | ---------------- |
| Installed vanilla 1.19.3 (earliest bookmark)  | province | 1.35 (1.37) | 0.69          | 0.67             |
|                                               | state    | 1.40 (1.42) | 0.70          | 0.20             |
|                                               | region   | 1.39        | 0.70          | 0.11             |
|                                               | country  | 1.46 (1.53) | 0.73          | 0.11 (0.093)     |
| A generated mod map of 2026-10-18             | province | 0.94 (0.94) | 0.08          | 0.99             |
|                                               | state    | 0.70 (0.69) | 0.07          | 0.37             |
|                                               | region   | 0.59        | 0.06          | 0.13             |
|                                               | country  | 0.50 (0.52) | 0.09          | 0.22 (0.178)     |
| Procedural `create_world`, 1024 x 512, seed 7 | state    | 1.03        | 0.32          | 0.24             |

A 13.1 million pixel map takes about 1.5 seconds and 100 MB of additional memory. The mod map rows use the installed game's `common/terrain` for the terrain classes. The last row is the repository's own procedural output: its borders sit at chance level against rivers and slopes, which is what the metric exists to show. The same functions are available to other code: `measureBorderNaturalness` for a full report, `buildBorderEdgeTable` and `scoreBorderAssignment` to score many candidate groupings of provinces without reading the raster again, and `checkBorderTargets` for an acceptance check such as a rule that at least 85% of state-border length and 70% of country-border length follows nature (vanilla itself reaches 0.70 and 0.73 with the default feature radii, so fix the radii in the check).

The `border-quality` overlay is added to any base layer (state is the natural choice): state borders are green where they follow a feature and orange where they do not, and the worst artificial run of each layer is drawn two pixels wide (province white, state red, region yellow, country magenta). It works with `tile` and `area`, and scans the river and terrain bitmaps for that render only.

## Natural lands

`hoi4.map_inspect` with `lands: true` cuts the land provinces into natural lands: the pieces the ground suggests, such as river valleys, ranges, forests and coastal basins. It is a full inspection, offline and deterministic, and reads `provinces.bmp`, the definitions (the terrain column of `definition.csv` classes each province) and, when present and the size of the province map, `heightmap.bmp` and `rivers.bmp`. A bitmap that is absent or of another size is skipped and listed in `data.lands.skippedInputs`.

A line runs between two neighbouring land provinces when their border:

- follows a **major river**: at least `riverShare` (0.4) of its pixel edges touch a `rivers.bmp` pixel with a width index from `riverMajorIndex` (6) to 11 on either side;
- is a **crest**: the mean heightmap value along its pixels, minus the mean of the higher province, is at least `crestExcess` (3.5);
- separates two **terrain classes**: forest (`forest`, `jungle`), upland (`hills`, `mountain`), marsh, desert, and open ground (every other category, so plains, urban and farmland are one class). `terrainClasses` classes a mod's own categories, for example `{ "elder_wood": "forest" }`;
- is **impassable**: the two provinces are joined by an `impassable` row of `adjacencies.csv`, or exactly one of them belongs to a state with `impassable = yes` (a border inside impassable land is not a line). Code that calls the service with a barrier plane (`walls`) also gets an impassable line where the border lies on value 255, the synthesis wall, on the river share of its edges; a scanned map has no such plane, and the walls `create_world` writes are impassable states.

Impassable lines are hard. The two sides of one are never in the same land: when a piece reaches round the end of an impassable row, it is split between the two sides, each province going to the side it is fewer steps from. No merge, of basins or of small lands, crosses an impassable border, so a land that has only impassable neighbours stays below the minimum.

Provinces of one class that no line separates form a piece. Every piece that is not upland is cut into drainage basins: each province drains to its lowest neighbour in the piece (by mean height), and provinces on a coast or a lake shore are sinks, as is a province with no lower neighbour. Basins smaller than `minBasinProvinces` (default `minProvinces`) merge over their lowest pass, the lowest mean border height they share with another basin of the piece. With `maxBasinProvinces`, a larger basin is split at branch points of its drainage tree: the largest tributary that fits is cut off, then the rest, as long as both parts keep `minBasinProvinces`. Upland pieces are ranges and are not drained; a crest between two upland provinces does not cut a range unless `splitRangesAtCrests` is true. Last, lands smaller than `minProvinces` (6) merge into the neighbour across their weakest line, smallest first. The strength of a line is the length-weighted mean of its borders (impassable 2, river and crest 1, terrain 0.5, divide 0.2); ties go to the longer line, then to the land with the smaller id.

| Field of a land      | Meaning                                                                                                                                                                                                 |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`                 | `L` and the smallest province id of the land, stable for the same map and options.                                                                                                                      |
| `kind`               | The majority class: `range` (upland), `forest`, `marsh`, `desert`, or open ground as `basin` (with a heightmap) or `plains` (without one).                                                              |
| `provinces`          | Province ids, ascending.                                                                                                                                                                                |
| `terrain`            | Share of provinces per terrain category.                                                                                                                                                                |
| `coast`, `lakeShore` | Whether the land touches the sea, and a lake.                                                                                                                                                           |
| `meanHeight`         | Pixel mean of the heightmap, null without one.                                                                                                                                                          |
| `lines`              | Per neighbouring land: the shared `length` in pixel edges and how much of it is `river`, `crest`, `terrain`, `impassable` or `divide` (none of these). A border can count as river and terrain at once. |

```json
{
  "workspaceId": "my-mod",
  "lands": true,
  "landOptions": { "minProvinces": 6, "minBasinProvinces": 10, "maxBasinProvinces": 40 }
}
```

`data.lands` holds the count, the count per kind, the inputs used, the number of lands still below `minProvinces` (islands with no land neighbour) and the first 50 lands (`id`, `kind`, province count, `coast`). The artifact `map-natural-lands.<revision>.json` holds every land with its provinces, terrain shares and lines, and the options used. `MAP_NATURAL_LANDS_UNAVAILABLE` (warning) means the map has no province raster. The schema refuses `landOptions` without `lands`, `lands` with `lookupOnly` or a rendered view, and options out of range (`maxBasinProvinces` must be at least twice `minBasinProvinces`).

`assign_territory` takes the same lands: `landIds` in `forced`, `blocked`, `cores`, `claims` and `unowned`, and `{ "land": "L120" }` as a seed (the province of the land nearest its centre). The operation's `landOptions` cut the lands, so pass the options of the inspection that listed the ids; an id those options do not produce is refused with `MAP_NATURAL_LAND_UNKNOWN`.

Not covered yet: the ranges of a geography model are not read (ranges come from hills and mountain provinces only), an upland province is not moved to the side it drains to, and closed basins (rings) and their spill heights are not reported.

## Catalog consistency

Validation reads the active `common/terrain/*.txt` categories and `map/continent.txt` (or the continent file `default.map` names) along with the map files.
A province whose terrain no category defines reports `MAP_TERRAIN_UNKNOWN`, and a land province with a continent number beyond the continents listed reports `MAP_CONTINENT_UNKNOWN`; continent IDs follow their order in the file.
Seas and lakes must use a category with `is_water = yes` (`MAP_SEA_TERRAIN_INVALID`, `MAP_LAKE_TERRAIN_INVALID`), land provinces must not (`MAP_LAND_TERRAIN_WATER`), and a strategic region's `naval_terrain` must name a category with `naval_terrain = yes` (`MAP_REGION_NAVAL_TERRAIN_INVALID`).
When no terrain category file is available, seas and lakes are checked against the base game's `ocean` and `lakes` names instead, and unknown terrain is not reported.

The engine stops reading `adjacencies.csv` at its first `-1` row.
Rows after it are not read and report `MAP_ADJACENCY_AFTER_TERMINATOR`; a file without that row reports `MAP_ADJACENCY_TERMINATOR_MISSING` as a warning, because the offline wiki describes it as required although at least one published mod omits it.

## Rewrite requests

`hoi4.map_rewrite` takes an ordered list of 1 to 100 operations in `operations`, an optional integer `diffScale` from 1 to 16 for the comparison render (default 1; it magnifies the picture, so 1 is already the full map size and a large map takes no higher value), and an optional `requestKey` for background retries:

```json
{
  "operations": [
    {
      "id": "create-western-state",
      "kind": "create_state",
      "provinceIds": [120, 121, 122],
      "displayName": "Western State"
    }
  ],
  "diffScale": 2
}
```

An operation list may hold up to 100 operations and is applied in order.
Every operation has a unique `id` (1 to 256 characters), an optional `summary`, and a `kind`.
The supported kinds are:

- whole maps: `create_world`;
- states: `create_state`, `split_state`, `merge_states`, `move_state_provinces`, `update_state`, `update_states`;
- countries and whole maps: `assign_territory`, `repartition_states`;
- provinces: `create_province`, `split_province`, `merge_provinces`, `remove_province`, `update_province_definition`;
- strategic regions: `move_region_provinces`;
- identifiers and script references: `renumber_map_entity`, `remap_map_references`;
- derived data: `regenerate_map_positions`, `rebuild_supply`;
- adjacency: `add_normal_adjacency`, `remove_normal_adjacency`, `add_adjacency`, `remove_adjacency`;
- supply and railways: `add_supply_node`, `remove_supply_node`, `add_railway`, `remove_railway`;
- positions: `upsert_building_position`, `remove_building_position`, `upsert_unit_position`, `remove_unit_position`, `upsert_weather_position`, `remove_weather_position`;
- entity locators: `update_entity_locator`.

The complete operation schema is [map-operation.schema.json](../schemas/map-operation.schema.json).
The examples below show single operations; each goes inside the `operations` array.

### Writes over a map that already has errors

Without further input, every validation error blocks a write, including errors the map had before the write.
Each such error also adds a `MAP_VALIDATION_OPERATION_UNOWNED` blocker.
On a map with many pre-existing errors, no write can pass.

A write can opt in to a stated baseline ([ADR 0090](adr/0090-stated-map-baseline.md)):

1. Run a full `hoi4.map_inspect` on the untouched map. Its result carries `baselineFingerprint`: a hash of the tool version and of every scanned map source.
2. Pass that value as `baselineFingerprint` in `hoi4.map_rewrite`.

The server recomputes the fingerprint on the current source.
If the map changed since the inspect, the write is refused with `MAP_BASELINE_STALE`, so a caller cannot invent a baseline.
With a matching fingerprint, both validations keep every finding (up to 50,000) instead of 2,000, and each pre-existing error is judged against the write's footprint:

- An error that belongs to nothing the write touches no longer blocks. It is reported as a warning with `attributionStatus: "accepted-baseline"` and `baselineSeverity`. Repeated codes roll up into one entry per code, with its count and samples, so they count once each against the 100-diagnostic review limit.
- An error inside the footprint still blocks, as before.
- Every new error still blocks.

An error belongs to the objects its location and related locations name, and to the provinces its details name (`province`, `provinceId`, `provinceIds`, `provinces`).

- A location in a file the write leaves unchanged is untouched.
- A location on a row of a changed `definition.csv` is the province on that row. That province is touched when the write changes its definition row or any of its pixels.
- Any other location in a changed file is touched.
- An error that names no object at all counts as touched.

The result reports `baseline: { stated, matched, accepted, insideFootprint }`.
A stated baseline does not apply to `create_world`, which replaces the whole map ([ADR 0070](adr/0070-whole-map-validation-and-river-check.md)), and is refused there with `MAP_BASELINE_NOT_APPLICABLE`.

## Create states

The compact `create_state` form needs selected provinces and a `displayName` or `name`:

```json
{
  "id": "create-western-state",
  "kind": "create_state",
  "provinceIds": [120, 121, 122],
  "displayName": "Western Ireland"
}
```

When all selected provinces belong to one state, the tool infers that source state, allocates the state ID, creates `STATE_<id>` localisation, divides manpower, resources, and slot buildings (factories, dockyards, refineries and other buildings that share state slots) by land-pixel share in whole units, keeps level buildings such as infrastructure, air bases, anti-air and radar at their level in both parts, carries dated history to both parts, copies owner, controller, cores, and claims, and moves province-bound records with their provinces. Supply, railway, port, victory-point, building-position, and strategic-region references remain connected.

Pass `sourceStateId`, `stateId`, `name`, `fileName`, `localisation`, or the complete distribution object when the defaults are not the intended design. `split_state` retains the explicit contract for callers that want every policy written out.

## Create provinces

The compact `create_province` form needs a source province and exact geometry:

```json
{
  "id": "create-western-province",
  "kind": "create_province",
  "sourceProvinceId": 4812,
  "geometry": {
    "kind": "rectangle",
    "origin": { "x": 2330, "y": 740 },
    "width": 12,
    "height": 9
  }
}
```

Geometry may be a rectangle, an even-odd polygon, explicit pixels, or a hash-bound raster mask. The tool allocates an unused contiguous province ID and unused RGB color after scanning game, dependencies, and mod sources. By default it inherits the source definition, state and strategic-region membership, and retains connected data on the source unless the new province itself must receive it.

Pass `provinceId`, `definition`, or the full distribution object when an exact override is needed. All selected pixels must belong to the named source province; this keeps a creation request deterministic.

## Change IDs

The game needs every state id from 1 to the highest; a missing one crashes it at setup ("Missing State ID"). So a write never leaves a hole of its own: when `merge_states`, `assign_territory` or another operation removes a state below the highest id, the highest states move into the holes in the same write, with their script references, building positions and `STATE_<id>` localisation, and the result lists the moves in `MAP_STATE_IDS_COMPACTED`. A state id the request names (`stateId`, or the `toId` of `renumber_map_entity`) is never moved, so a named id that would leave holes below it is refused with `MAP_STATE_ID_GAP`: name the next free id instead. Holes the mod already had are reported as a `MAP_STATE_ID_GAP` warning with the ids, and every write still runs, so you can close each with `renumber_map_entity`, the highest state into the hole. Building positions in `map/buildings.txt` that named a removed state move to the state that holds their province (`MAP_BUILDING_POSITIONS_REASSIGNED`). A state the write creates or reshapes (`create_state`, `split_state`, `merge_states`, `assign_territory` with the province unit) also gets the state-level building lines it lacks, such as air bases, rocket sites and the industrial slots, placed as `regenerate_map_positions` with mode `missing` places them (`MAP_STATE_BUILDING_POSITIONS_ADDED`). A building type counts as state-level when every state had a line for it before the write. Existing lines are never moved, and a state the write did not change is left alone.

Use `renumber_map_entity` for `province`, `state`, or `strategic-region` IDs:

```json
{
  "id": "swap-state-ids",
  "kind": "renumber_map_entity",
  "entity": "state",
  "fromId": 12,
  "toId": 18
}
```

If the destination exists, the default behavior swaps the two IDs. Province swaps update definitions, state and region membership, victory points, province buildings, adjacency, supply nodes, railways, unit positions, building sea references, and standard province and victory-point localisation keys. State swaps update state records, standard state localisation keys, and building-position state references. Strategic-region swaps update region records, standard localisation keys, and weather-position references. Province and strategic-region operations preserve their required contiguous ID sets.

Renumbering also inspects active event, focus, decision, scripted helper, on-action, idea, character, and country-history source for typed scalar map fields. It rewrites only parsed values in `province`, `province_id`, `start_province`, `target_province`, `state`, `state_id`, `start_state`, `target_state`, `owns_state`, `controls_state`, `transfer_state`, `transfer_state_to`, `strategic_region`, and `strategic_region_id`. Other numbers, comments, and identifiers remain untouched. A matching reference in a read-only game or dependency source blocks the operation with its path and field. A script that cannot be safely parsed also blocks the operation.

Set `collision` to `reject` to require an unused destination. Set `renameLocalisation` to `false` only when custom localisation-key handling is intentional.

## Move provinces between states

`move_state_provinces` hands provinces from one state to another.
Without a `distribution` (or with `"distribution": "proportional"`) the values follow the land: the target receives the moved provinces' share of the source's land pixels of its manpower (the state's population), resources and slot buildings (factories, dockyards, refineries and the like), in whole units.
Level buildings (infrastructure, air bases, anti-air, radar) stay at their level in the source, and the target takes the higher level of the two.
Victory points and province buildings follow their province, and the moved provinces take the target's owner, controller, cores and claims because they are now part of the target.
The provinces must share the target's strategic region, or the operation stops; set `strategicRegion: "move-to-target-region"` in a full `distribution` to move them to the target's region.
Moving provinces can leave a strategic region that crashes the game while it loads. The game takes the mean of the region's province boxes. If that point lies in none of these boxes and on the same column as the middle of the region, the game divides by zero and ends without a message. Map validation reports it as the error `MAP_STRATEGIC_REGION_CENTER_CRASH`, names a state whose move repairs it when there is one, and `hoi4.map_rewrite` does not write such a region.
Pass a full `distribution` with `stateValues: "retain-in-current-states"` to leave manpower, resources and buildings where they are, or `"proportional-by-land-pixels"` to write the automatic choice out.

```json
{
  "id": "give-province-to-neighbour",
  "kind": "move_state_provinces",
  "sourceStateId": 64,
  "targetStateId": 65,
  "provinceIds": [3314]
}
```

Nothing is lost or duplicated: for any split, merge or move, the sums of manpower, each resource and each slot building over all states are the same before and after.

## Assign territory to countries

`assign_territory` gives the land of a whole map to up to 512 countries in one call, so that their borders follow rivers, ranges and shores. `repartition_states` regroups the provinces of existing states along the same natural lines, and `update_states` edits up to 5,000 states in one validated rewrite. [ADR 0060](adr/0060-territory-assignment-service.md) records the design.

```json
{
  "operations": [
    {
      "id": "politics",
      "kind": "assign_territory",
      "unit": "province",
      "seed": 7,
      "countries": [
        { "tag": "AAA", "weight": 3, "seeds": [{ "state": 41 }, { "x": 1810, "y": 902 }] },
        {
          "tag": "BBB",
          "weight": 2,
          "seeds": [{ "province": 3318 }],
          "blocked": { "regionIds": [12] }
        },
        {
          "tag": "CCC",
          "weight": 1,
          "seeds": [{ "state": 108 }],
          "overlord": "AAA",
          "regions": [4]
        }
      ],
      "stateSize": { "min": 3, "max": 12 },
      "ownership": { "cores": "owner", "claims": "clear" },
      "borderQuality": "report"
    }
  ]
}
```

| Field of a country      | Meaning                                                                                                                                                                                                                           |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `tag`, `weight`         | Three capital letters or digits, and the relative target size (default 1). A tag no `common/country_tags` file declares is assigned with a warning (`MAP_TERRITORY_TAG_UNDEFINED`), or refused with top-level `strictTags: true`. |
| `seeds`                 | `{ state }`, `{ province }`, a pixel `{ x, y }` of the province map or a natural land `{ land }`; the first is the capital. A seed in the sea is refused.                                                                         |
| `forced`, `blocked`     | `{ stateIds, provinceIds, regionIds, landIds }`: land the country always or never owns. `regionIds` are strategic regions, `landIds` [natural lands](#natural-lands).                                                             |
| `regions`               | Strategic regions the country prefers to grow in (a step into another country's preferred region costs more).                                                                                                                     |
| `overlord`, `mergeInto` | A subject is grown inside its overlord's territory. `mergeInto` relabels the finished territory to another listed country and keeps its tag as a core.                                                                            |
| `cores`, `claims`       | Extra states the country holds a core on or claims.                                                                                                                                                                               |
| `fixed`                 | The country owns exactly its seeds and `forced` land and never grows, for a realm whose land is settled. Smoothing and corridors leave it alone.                                                                                  |

Top-level fields: `unit` (`state`, the default, assigns whole states; `province` assigns provinces and regroups the states a border cuts), `scope` (`stateIds`, `regionIds`, `owners`: only these states take part), `unowned` (land nobody owns), `barriers` (`natural` or `none`, which grows on distance alone), `rules.connectedMainland` (default true) and `rules.islandPolicy` (`one-owner`, `nearest` or `unowned` for landmasses without a seed), `smoothing` (`passes` 0 to 20, `maxShareChange`), `shareTolerance` (default 0.15), `seed` (the same seed gives the same borders), `ownership` (`controller`: `owner` or `keep`; `cores`: `keep`, `owner` or `add-owner`; `claims`: `keep` or `clear`; `unowned`: `clear` or `keep`), `stateSize` (province unit: fragments below `min` provinces join a neighbour of the same owner and strategic region), `remapReferences` (`refuse` or `override`, as for `merge_states`), `borderQuality`, `borderTargets`, `borderQualityScope` and `landOptions` (the thresholds of the [natural lands](#natural-lands) that `landIds` and `{ land }` seeds name). `groups` (`{ provinceId: group }`) draws culture or people lines: a growth step across one costs `1 + groupPenalty` times more (default 2), like a ridge, so borders move to the lines but balancing can still cross them; with `groupHard: true` growth never crosses a line, so a people's pocket is never entered from outside. A state takes the group of most of its provinces. Besides `map-territory-report.json`, the result has `map-territory-assignment.json`: the provinces of each owner and of each new or changed state, compact enough to read after a preview. A seed in water is refused with the nearest land province in the message and `details.nearestLandProvince`.

How it works: a multi-source shortest-path growth from the seeds over the province or state graph, where a step costs the distance between centres times `1 + 6 * barrier` (the barrier is the strength of the rivers, slopes, lake shores and terrain changes along the shared border, measured by the metric of [Border naturalness](#border-naturalness)); country multipliers are corrected until sizes are within the tolerance of their targets; a country cut apart on its capital's landmass is joined by a corridor; and a local search moves boundary atoms when that shortens the artificial border without disconnecting the donor or leaving the size tolerance. Targets follow the weights, corrected for what the land allows (a country alone on an island owns the island).

The province unit writes the new borders exactly: each state is split by owner, small fragments are merged, and states are rewritten in one pass. Population, resources and slot buildings follow the land by pixel share in whole units (every total is conserved), levels keep their value, victory points and province buildings follow their provinces, cores and claims are the union of the states that contribute, and new states are named `STATE_<id>` in `hoi4_agent_map_l_english.yml` after the state they were cut from, with a number. A state may hold provinces of one strategic region only; dated history that would be lost or rewritten, and provinces without geometry, refuse the operation.

`repartition_states` takes `countries` (owners), `stateIds`, `provincesPerState` (`min` 3, `target` 6 and `max` 10 by default) and `remapReferences`. States are clustered per owner and strategic region; a cluster equal to an existing state is left alone.

`update_states` takes `updates: [{ stateId, changes }]` with the changes of `update_state`. The index is built once; a state may appear once, and an unknown state refuses the whole list.

`borderQuality` is `report` by default: the result adds `MAP_BORDER_QUALITY_MEASURED` with the enrichment, natural share and straightness of the proposed country and state borders, and the artifact `map-territory-report.json` holds every number. `enforce` blocks the write when a layer misses the targets (enrichment 1.6; straightness 0.12 for countries and 0.25 for states; override with `borderTargets`) with `MAP_TERRITORY_BORDER_ARTIFICIAL`; `off` skips it. `borderQualityScope` (`owners`, `stateIds`, `box`, as `qualityScope` of `hoi4.map_inspect`) measures and judges only the borders of the region being redrawn; the measured note then says `inside the scope`, and an empty scope is `MAP_BORDER_QUALITY_UNAVAILABLE`, a blocker in `enforce`. `data.territory` returns, per operation, the sizes against targets (worst eight countries), the border score, the same seeds grown on distance alone (`distanceOnly`), and the counts of states changed, created and removed. Previews work as for any rewrite and write nothing.

Unowned land: states in `unowned`, and landmasses without a seed under `islandPolicy: "unowned"`, are not grown into. With `ownership.unowned: "clear"` (the default) their owner is removed, and their controller too when `controller` is `owner`; `"keep"` leaves them as they were. States outside `scope` are never edited. Provinces that belong to no state cannot be owned and are left out.

Refusals name the cause and the state or province of the request: `MAP_TERRITORY_SEED_IN_WATER`, `_STATE_UNKNOWN`, `_PROVINCE_UNKNOWN`, `_REGION_UNKNOWN`, `_SCOPE_UNKNOWN`, `_POINT_OUTSIDE_MAP`, `_PROVINCE_WITHOUT_STATE`, `_SEED_MISSING` (a country with no seed), `_SEED_UNAVAILABLE` (a seed or forced land is unowned, outside the scope or outside its overlord), `_FORCED_CONFLICT` (two countries claim one state or province), `_FORCED_BLOCKED` (forced or a seed and blocked for the same country), `_FORCED_UNREACHABLE` (blocked or forced land cuts a seed off from its capital), `_TAG_INVALID`, `_TAG_DUPLICATE`, `_WEIGHT_INVALID`, `_TOO_MANY_COUNTRIES` (above 512), `_TOO_MANY_SEEDS` (above 64), `_OVERLORD_INVALID` (unknown, itself or a cycle), `_MERGE_INVALID`, `_OPTION_INVALID`, `_STATE_OVERLAP`, `_STATE_SIZE_INVALID`, `_STATE_SIZE_NEEDS_PROVINCE_UNIT`, `_NO_LAND`, `_MAP_MISSING`, `_NOTHING_TO_REPARTITION`, and `MAP_UPDATE_STATES_DUPLICATE` for a state listed twice in `update_states`. The schema refuses more than 512 countries, more than 64 seeds, an empty seed list, a tag that is not three capital letters or digits, a weight of zero or less, and more than 5,000 `update_states` entries before anything is planned. Warnings: `MAP_TERRITORY_SHARE_OFF` (a country is more than the tolerance from its target) and `MAP_TERRITORY_DISCONNECTED`; info: `MAP_TERRITORY_ASSIGNED`, `MAP_TERRITORY_REPARTITIONED` and `MAP_TERRITORY_NO_FEATURES` (no height, river or terrain bitmap, so borders fall back to distance), `MAP_TERRITORY_STATE_SIZE_UNMET` (a fragment below `stateSize.min` has no neighbour of the same owner and strategic region to join) and `MAP_TERRITORY_STATE_SKIPPED` (`repartition_states` leaves states that span several strategic regions or share provinces).

Measured on project-owned synthetic fixtures (ADR 0060): country-border enrichment 3.1 to 3.6 against 1.2 to 2.5 for the same seeds grown on distance alone on a partitioned world with rivers and ridges; on a generated total-conversion map of 13.1 million pixels with about 300 countries and 1,500 states, 15 seconds by state and 26 seconds by province.

## Other map changes

`hoi4.map_rewrite` also moves and merges states, moves provinces between strategic regions, merges or removes provinces, changes province definitions and types, adds or removes normal and special adjacency, and updates supply, railway, building, unit, weather, and entity-locator records. Send one ordered operation list when several connected changes belong together.

Every rewrite returns changed-area, changed-ID, semantic, affected-file, diagnostic, and rendered comparison evidence. A failed operation does not leave a partial multi-file result. The before and proposed renders (`map-before.*`, `map-proposed.*`) draw every overlay but list building, unit and weather positions only as counts (`positionRecords: "counts"`); `hoi4.map_inspect` returns the records. `map-diff.json` lists at most 2,000 changed building, unit and weather positions per kind and gives the full number in `positionChanges`. The review of a replaced world, where every position changes, would otherwise reach hundreds of megabytes.

## Check script references

Set `references: true` on `hoi4.map_inspect` to also read events, focuses, decisions, scripted effects and triggers, on-actions, ideas, characters, AI strategies and areas, and country and unit history.
It reports:

- `MAP_SCRIPT_REFERENCE_MISSING`: a state, province or strategic region named by number that the map does not define, as `owns_state = 64`, `has_full_control_of_state = 64`, `transfer_state = 64`, `set_state_controller = 64`, `capital = 64`, a state scope `64 = { ... }`, a `prioritize = { 64 65 }` list, a `state`, `to_state` or `start_state` argument, a province argument such as `set_province_controller` or `province = { id = 3314 }`, a strategic region in `region = 12` or `ships_in_area`, a unit `location`, or an AI area's `strategic_regions`; an error in the mod's own files and a warning in game or dependency files; `state = 0` (as in `NOT = { state = 0 }`, a test for a valid state) is not a reference;
- `MAP_SCRIPT_PRIORITIZE_PROVINCE`: a number in a `prioritize` list that the map defines as a province, not a state; `prioritize` takes state ids, so the entry is reported on its own (a warning in the mod's files, information in game or dependency files) and not as a missing reference;
- `MAP_STATE_TAG_UNKNOWN`: a state owner, controller, core or claim whose tag no `common/country_tags` file declares;
- `MAP_COUNTRY_CAPITAL_NOT_OWNED`: a country that owns states but has its capital in another country's state.

The data's `scriptReferences` counts the references checked and the missing ones. Numeric keys inside `random_list` and other weighted blocks are weights and are not read as states.

## Keep scripts in step with geography

`remap_map_references` rewrites the script references of one entity kind after a split, merge, removal or renumbering:

```json
{
  "id": "brandenburg-split",
  "kind": "remap_map_references",
  "entity": "state",
  "mapping": [
    { "from": 64, "to": [64, 1082] },
    { "from": 917, "to": null }
  ],
  "readOnlySources": "override"
}
```

One target replaces the number. Several targets keep the first and copy the whole referencing assignment for each further target, so `64 = { add_core_of = ROOT }` becomes one block per successor and `owns_state = 64` becomes one condition per successor. In a list such as `prioritize = { 64 65 }` the extra targets join the list.
Keys that take exactly one value (`capital`, `state`, `to_state`, `start_state`, `province`, `region` and the like) are never copied or deleted: they change to the first target, and when their state has no successor they stay as they are and are reported as `MAP_REFERENCE_NEEDS_REVIEW` with the file and line, so that you choose the new target. They also remain visible to `references: true`. `null` removes the referencing assignment. Game and dependency files are never edited: with `readOnlySources: override` the files that need the change are copied into the mod with it, and otherwise the operation refuses and lists them. `pathPrefixes` limits the rewrite to some folders. Run it in the same request as the split so the review shows both.

`merge_states`, `create_state` and `split_state` can do this themselves: add `"remapReferences": "refuse"` (or `"override"`, which copies the game files that need it into the mod) and the merged-away states are renamed to the survivor, or the source state's references are extended to the new part, in the same plan.

### Crossings, ports, development and names from a model

A world built from a geography also gets its gameplay facts from the model (ADR [0062](adr/0062-straits-passes-and-impassable-ranges.md) and [0063](adr/0063-geography-driven-ports-development-names-and-railways.md)). A world without a geography is unchanged.

| Model feature                        | What the world gets                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `strait`                             | A named `sea` row in `adjacencies.csv` (land to land through a sea province; sea to sea through land when the path crosses an isthmus) and a rule in `adjacency_rules.txt` whose access follows `rule`: `open`, `army-closed` or `navy-closed`. The closest shores give the crossing line.                                                                                                                                           |
| `range` with `barrier: "impassable"` | `impassable` rows for every pair of land provinces whose border crosses the range's path, except at its passes; a border that touches across the path at a single pixel counts. The partition cuts along the path itself, also where the synthesis draws the range's barrier band many pixels wide, so provinces do not straddle it and their borders run on it. `MAP_RANGE_NOT_CLOSED` samples the provinces that meet at the path. |
| `pass`                               | A gap in the wall: the province pairs whose border passes through it carry no row. `fort` above 0 puts `bunker = level` on both provinces of the gate (the same for `fort-line` ranges, which write no rows).                                                                                                                                                                                                                        |
| `lake` with `gameplay: "inland-sea"` | Sea provinces, so ships and naval bases can use it; a canal row joins a sealed one to the nearest ocean unless a declared strait does. Other lakes stay `lake` provinces and cannot hold a port.                                                                                                                                                                                                                                     |
| `site`                               | Victory points and names for capital, city, port and fortress sites (importance 1 to 5 gives 3 to 20 points); a port site holds a port; a `mine` site gives its `resource` (steel by default); a `country` anchor chooses that country's capital.                                                                                                                                                                                    |
| fertility, rivers, coast, passes     | Population, state category, infrastructure, factories and the harbour score of each coastal province, with no random rolls.                                                                                                                                                                                                                                                                                                          |
| names                                | State, strategic region, victory-point and lake-province names from sites, lake shores, river valleys, ranges, regions, lands and seas by containment; shared names get a compass adjective.                                                                                                                                                                                                                                         |

Impassable land (ADR 0079) comes from painted `impassable_mountain` pixels and from model `regions` with `impassable: true`. A land province with most of its pixels in it becomes part of an impassable state, written as the base game writes its impassable states: `impassable = yes`, `force_link_ownership_to` the nearest passable state and its owner, category `enclave` where the mod defines it, infrastructure 0 and nothing built. Generated capitals and ports avoid it; a city on it, or a workspace capital in one of its provinces, is the error `MAP_FEATURE_IN_IMPASSABLE`. The relief raises it toward `relief.painted.impassablePeak`. Range lines with `barrier: "impassable"` and their gated passes are unchanged and work beside it. Whenever impassable land or rows exist, `MAP_REALM_CUT_OFF` (warning) lists land of a realm that impassable land or borders separate from its capital, and `MAP_REALM_ENCLOSED` (warning) a realm whose land reaches no other realm except through them; islands are never reported.

Options of `create_world`: `development: { model }` (`geography`, the default for a geography world, or `legacy` for the random economy) and `autoStraits` (`true` or `{ maxGapPx }`, default 24 pixels, about 170 km) to also write a rule-less crossing for every narrow channel the model did not declare. Both need a geography (`MAP_DEVELOPMENT_REQUIRES_GEOGRAPHY`, `MAP_AUTO_STRAITS_REQUIRES_GEOGRAPHY`).

Railways of a geography world follow a terrain-aware cost (ground, climb across the border, rivers, gates, model roads) and never cross a wall except at a gate; trunk lines of level 2 reach the cities of 8 or more victory points. The supply-node rule is unchanged.

Diagnostics raised when a world is created (they need the model): `MAP_CROSSINGS_PLANNED`, `MAP_DEVELOPMENT_PLANNED` and `MAP_INLAND_SEA_CREATED` (info), `MAP_STRAIT_UNRESOLVED`, `MAP_STRAIT_DUPLICATE`, `MAP_STRAIT_NOT_NARROW`, `MAP_PASS_BLOCKED`, `MAP_RANGE_NOT_CLOSED`, `MAP_INLAND_SEA_SEALED`, `MAP_PORT_LAKE_UNSUPPORTED`, `MAP_PORT_SITE_NOT_COASTAL`, `MAP_SITE_UNPLACED` and `MAP_NAME_PLACEHOLDER` (warnings; the last counts the states, strategic regions and victory points still called "District N", "Region N" or "Settlement N"), and `MAP_IMPASSABLE_ROW_LIMIT` (refusal above 2,000 wall rows). Raised on any map by `hoi4.map_inspect`: `MAP_ADJACENCY_RULE_MISSING`, `_DUPLICATE` and `_INVALID` (errors), `MAP_ADJACENCY_RULE_UNUSED`, `MAP_IMPASSABLE_NOT_ADJACENT` and `MAP_UNIT_POSITION_MISSING` (information, or warnings when they are a pattern), `MAP_IMPASSABLE_NOT_LAND`, `MAP_ADJACENCY_ROW_LIMIT`, `MAP_STRAIT_NOT_NARROW` and `MAP_RAILWAY_CROSSES_IMPASSABLE` (warnings). The installed game raises nothing above information.

Not done: passes cut as corridors through impassable land (a pass still opens a range line only), the engine's handling of impassable rows by supply and the AI and of a naval base on an inland sea is not verified, and `positions.txt` stays empty as in the base game. Measured on the project's 5,120 x 2,560 synthetic model with about 6,000 provinces, the gameplay layer adds about 6 seconds to a 30 second `create_world` and the whole run peaks near 0.8 GiB.

## Positions and supply

`regenerate_map_positions` places building, unit-stack and weather positions from province geometry. By default (`mode: missing`) it only adds what is absent: positions for each building model a state or province lacks (from `show_on_map` and the spawn points in `common/buildings`), a full unit-stack set for provinces without one, and a small and a big weather object for strategic regions without one. `mode: replace` rewrites the positions of the selected `stateIds`, `provinceIds` and `regionIds`. Interior points keep away from province borders, naval bases face the sea province they open onto, and floating harbours sit on the water and name their land province. `positions` limits it to `buildings`, `units` or `weather`; heights come from the heightmap.

`rebuild_supply` places a supply node in a state's capital province (its `capital`, else its highest victory point, else its largest land province) and joins nodes to their country's hub, the state with the most victory points, by the cheapest railway through land that belongs to a state, preferring the country's own provinces and avoiding impassable borders. `mode: connect` (the default) handles named `stateIds`, or without them only states with a supply gap: no node within three land provinces. `mode: replace` rebuilds the whole network. `railwayLevel` (default 1) and `capitalRailwayLevel` (default 3, for lines through the hub) set railway levels.

## Create a new world

`create_world` writes a complete map for a total-conversion mod:

```json
{
  "id": "world",
  "kind": "create_world",
  "width": 2048,
  "height": 1024,
  "seed": 7,
  "landCoverage": 0.35,
  "continents": 3,
  "countries": [
    { "tag": "AUR", "name": "Aurelia" },
    { "tag": "BOR", "name": "Borea", "share": 2, "ideology": "democratic" },
    { "tag": "CAL", "name": "Calder", "color": { "r": 160, "g": 40, "b": 40 } }
  ],
  "continentNames": ["Aster", "Brum", "Corvel"]
}
```

Width and height are multiples of 256 with at most 13,238,272 pixels. Land comes from noise around `continents` centres to the requested `landCoverage`, or from `landPolygons` in pixel coordinates; the map's east-west seam and polar rows stay sea in generated worlds, while a reference picture keeps its own edges unless you set `edge` (see [Water, colour and the world edge](#water-colour-and-the-world-edge)). Provinces grow evenly from spread seeds (or follow natural lines, see [Feature-aware provinces, states and strategic regions](#feature-aware-provinces-states-and-strategic-regions)) (`landProvincePixels`, default 400, and `seaProvincePixels`, default 2,500, both capped so no province exceeds an eighth of the map), stay connected, avoid four-province corners and are at least 20 pixels. Lakes are cut at the sea size. Extra provinces in high and wet land redistribute the requested size rather than add to it, so the land holds about its area divided by `landProvincePixels`. Before partitioning, the province count is estimated from the land and water areas: when neither size is given and the estimate exceeds 14,000, both sizes grow so the world holds about 13,000 provinces, the base game's count (`MAP_WORLD_PROVINCE_SIZE_RAISED`); sizes you choose that give more than 21,000 are refused (`MAP_PARTITION_PROVINCE_COUNT_HIGH`), because the generated text tables stop loading beyond that. A coast that crosses the east-west seam is moved by one pixel at the seam, where provinces cannot join (`MAP_WORLD_SEAM_CORNER_REPAIRED`). Enclosed water becomes land or, when large, a lake.

The operation writes `provinces.bmp`, `definition.csv`, `default.map`, `continent.txt`, `heightmap.bmp`, `terrain.bmp`, `rivers.bmp` (rivers run downhill to the coast), `trees.bmp`, `cities.bmp`, `world_normal.bmp`, the land and water colour maps, `adjacencies.csv`, strategic regions (`landProvincesPerRegion`, `seaProvincesPerRegion`) with weather by latitude, states (`provincesPerState`) with population, category, buildings, resources, victory points and ports, country tags, country files, history and three-band flags, a bookmark, localisation, and every position, supply node and railway. Countries grow from spread-out capitals in proportion to `share`; each state lies within one country and one strategic region.

Continents are the largest landmasses, numbered `world_continent_1` and up and named by `continentNames`; smaller islands join the nearest one. Impassable land (the `wall` edge, painted `impassable_mountain` and impassable model regions) joins no landmass: two lands that only impassable land connects get separate continents, and each connected piece of impassable land takes the continent of the largest landmass it borders, or of the nearest passable province when it borders only water. Strategic regions never cross impassable land either: a piece no larger than a region joins the passable region it borders most, and a larger piece, or one beside only water, forms regions of its own, so no region or state spans the seam over the wall. Countries, generated or workspace realms, grow over passable land only and never cross impassable land or the wall from one edge to the other; land reached only that way follows the island rule (`realms.islands` for workspace realms, the nearest capital otherwise). Impassable provinces take no owner while countries grow: their states take the owner of the passable state they link to with `force_link_ownership_to`.

`continent.txt` lists the generated continents first, then by default every continent of the active `continent.txt`, so scripts and portraits that name the base game's continents still load; the in-game trade window then shows a filter for each of them. Set `inheritedContinents: "drop"` (default `"keep"`) to write only the generated continents. The call then reads the scripts that stay active after the write (all of `common`, `events`, `history/countries` and `portraits`, after the `replace_path` folders the world adds) and reports every reference to a dropped continent as `MAP_CONTINENT_DROPPED_REFERENCED` (warning) with its file and line: `is_on_continent = europe`, `continent = europe` (the state set of `any_state_in` and its effects), an AI area's `continents = { europe }` and a portrait pool's `continent = { name = europe }`. `MAP_CONTINENTS_DROPPED` (information) lists the dropped keys and counts the references. An AI strategy's `area = europe` names an AI area, not a continent, and is not reported; localisation keys of the dropped continents are not read.

Each write records its generated files in `.hoi4-agent-world.json`. A later `create_world` deletes the recorded files it no longer writes (retires them) in the same transaction and refuses with `MANAGED_OUTPUT_EDITED` when a recorded file was edited since. `MAP_WORLD_OUTPUTS_RECONCILED` and `data.outputs` give the counts of written, retired and released files with up to 200 paths each; `map-world-outputs.json` lists them all.

Every map rewrite keeps that record current with its own edits. When `update_states`, `move_state_provinces` or any other operation writes a recorded file, in a later call or later in the `create_world` call, the same transaction records the file's new hash (`MAP_WORLD_OUTPUTS_REFRESHED`), a recorded file it deletes leaves the record, and a file it creates where the world keeps its outputs (state files, strategic regions, map files, world localisation; not country files) joins the record. A recorded file that was edited by hand before the call keeps its old hash, and the note is then a warning that names it, so the next `create_world` still refuses it. To take the current bytes of every recorded file as the world's own, for example in a mod whose record a version before 4.16.0 left stale, run `{ "kind": "record_world_outputs" }`. It changes only `.hoi4-agent-world.json`, drops recorded state and strategic-region files that are gone, keeps other recorded files it did not read (`unscannedPaths`) with their recorded hash, and reports the counts in `MAP_WORLD_OUTPUTS_RECORDED`. It reads the bitmaps, colour maps and world scripts as `create_world` does. It also adds the mod's files at those paths that the record lacks, such as state files created before this fix, and lists them in `addedPaths`; `"adoptUnrecorded": false` re-hashes the listed entries only. Afterwards the next `create_world` overwrites those files without refusing them. Without a record it is refused with `MAP_WORLD_OUTPUTS_MISSING`. Edits made through other tools (localisation, GUI, focus) are not recorded.

Every applied map rewrite also returns `data.changedSummary` with the number of changed files (`total`, `created`, `removed`, `modified`) and the same counts for the 40 folders with the most changes (two levels deep, `.` for the mod root, `omittedFolders` for the rest), so the size of a write is visible even when the inline `changedFiles` list is cut.

### Countries the mod already owns

A mod that writes its own country tags, country files, histories, orders of battle, flags and names gives `countries` as an object instead of an array (ADR 0069):

```json
"countries": {
  "source": "workspace",
  "realms": [
    { "tag": "AUR", "capital": { "x": 812, "y": 340 }, "weight": 2 },
    {
      "tag": "BOR",
      "capital": { "x": 1210, "y": 300 },
      "seeds": [{ "x": 1300, "y": 420 }],
      "claim": [[{ "x": 1180, "y": 250 }, { "x": 1290, "y": 250 }, { "x": 1290, "y": 380 }]],
      "exclude": [[{ "x": 1000, "y": 500 }, { "x": 1100, "y": 500 }, { "x": 1100, "y": 600 }]]
    }
  ],
  "unowned": [[{ "x": 600, "y": 700 }, { "x": 680, "y": 700 }, { "x": 680, "y": 760 }]],
  "islands": "nearest"
}
```

Points and polygon vertices are world pixels with the origin at the top left. A capital or seed names the land province under it; a land province with more than half its pixels inside a claim belongs to that country, inside an exclusion never does, and inside `unowned` belongs to nobody. Countries grow from their capitals, seeds and claims by `weight` (default 1). Land that growth does not reach goes, on a landmass a country already holds, to the nearest country that may own it; a landmass no country starts on follows `islands`: `nearest` (each province to the nearest capital), `one-owner` (the whole landmass to the country nearest its centre) or `unowned`. At most 512 countries.

Every capital and seed is checked against the generated coast before any province is built, and all problems are reported together (`MAP_WORLD_REALM_POINTS_INVALID`, `details.problems`; one problem keeps its own code): a point outside the world, in water (with the nearest land and its distance), in the unowned area, in the realm's own exclusion or in another realm's claim, and points of different realms closer than 10 pixels. `synthesisCheck` runs the same check. In the feature-aware partition each capital and seed is the centre of a province of its own, so capitals only 10 to 40 pixels apart each get a province and a state.

Every tag must be declared by an active `common/country_tags` file other than the world's own (`MAP_WORLD_REALM_TAG_UNKNOWN`) and not only as a dynamic tag (`MAP_WORLD_REALM_TAG_DYNAMIC`). A point outside the world (`MAP_WORLD_REALM_POINT_OUTSIDE`) or in water (`MAP_WORLD_REALM_POINT_WATER`), a point in unowned land, in the country's own exclusion or on another country's point (`MAP_WORLD_REALM_POINT_CONFLICT`), and claims that overlap each other or unowned land (`MAP_WORLD_REALM_CLAIM_OVERLAP`) are refused with the tag and position. A reference picture's political colours are not used with this form.

The world then writes no country tag file, country file, `colors.txt`, country history, order of battle, flag, country name or bookmark. Unowned land forms states with no `owner`, `controller` or `add_core_of` (`MAP_WORLD_STATE_UNOWNED`, and `MAP_STATE_OWNER_MISSING` for each); whether the game build accepts unowned land is the mod's to verify. `MAP_WORLD_REALMS_PLACED`, `data.realms` and `map-world-realms.json` give each country's capital state and province, states, provinces and land share against its target. The country histories stay the mod's: a `capital` in a state the country does not own is the existing warning `MAP_COUNTRY_CAPITAL_NOT_OWNED`.

A recorded country file of an earlier generated world that the mod has since edited is released: left in place, dropped from `.hoi4-agent-world.json` and listed as released (`MAP_WORLD_OUTPUT_RELEASED`). Unedited ones are retired. Other edited recorded files still refuse. To keep a file the mod changed, leave its recorded hash as the world wrote it.

Every `create_world` reports the country tags declared after the write (`MAP_WORLD_TAG_COUNT`: static, written by the world, dynamic, total) and warns above 439 (`MAP_WORLD_TAG_COUNT_HIGH`), the count at which one measured game build overflowed its flag sheet; this is an observation, not a documented limit, and never blocks.

With `replaceBaseGame` (default `true`) it adds `replace_path` lines for `history/states`, `history/countries`, `history/units`, `map/strategicregions`, `map/supplyareas` and `common/bookmarks` to `descriptor.mod`, and its info diagnostic reminds you that the launcher's `.mod` file beside the mod folder needs the same lines. Base-game events, focuses and decisions still name base-game states; `map_inspect` with `references: true` lists them for replacement or remapping. The same seed always gives the same world. Refine it with the other operations.

### Rivers, carved valleys and the river check

A river the model draws is authoritative over the synthesised relief (ADR 0071). Where its course crosses a divide more than 22 height units above its bed (the cone of a volcano, a foothill, the tip of a range), the bed is cut through it as a gorge, and each crossing is reported as the warning `MAP_RIVER_CARVED_CROSSING` with the river, the climb and the divide (world pixel, height, and the nearest range or the volcano whose cone it crosses). Move the river or the feature in the model if the gorge is unwanted.

Only a course that cannot exist is refused with `MAP_RIVER_UNREACHABLE_MOUTH`: a mouth on another landmass or not reachable over land, an unreachable source or via point, a lake without a free shore. The error lists every such river in `details.rivers` with its reason, or `blockedBy` another failed river.

A declared pass is a saddle lower than the crest on both sides (ADR 0072): the heights in its corridor are capped at the saddle level after all relief is composed, so a volcano cone or plateau on the pass is cut down there (move the volcano if the cone should stay whole). Another range's body is not touched.

To check all of this without a write, call `hoi4.map_rewrite` with `preview: true` and `synthesisCheck: true` on the `create_world` operation: it runs the relief and river synthesis only, writes nothing and returns `MAP_SYNTHESIS_CHECK_READY` or `MAP_SYNTHESIS_CHECK_BLOCKED` with `data.synthesisCheck` (unreachable rivers, carved crossings and passes that are not lower than their crest). It reports every blocking problem it finds in one answer, each in `blockers`: realm points that cannot be placed, cities and capitals on impassable land, rivers that cannot reach their mouths, and passes that are not lower than their crest, checked after a river fails too. A write still stops at its first blocking problem. Leaks through a wall (`MAP_RANGE_NOT_CLOSED`) and capitals in provinces that are only mostly impassable need the partition, so only a write finds them. It does not run the partition, the countries or the climate stage (ADR 0070). A world that fails to generate returns only its own blockers, never the findings of the map it would replace.

### Feature-aware provinces, states and strategic regions

By default provinces grow evenly from spread seeds and states and regions grow by breadth-first clusters, which ignore rivers, ridges and shores. Set `partition: "feature-aware"` (default `legacy`; a world given a `geography` defaults to it) to cut along natural lines instead (ADR 0058):

- Province borders are pulled onto rivers, steep slopes and ridges, wall ranges and lake shores (a watershed whose step cost rises on them). A province that still straddles a river or wall is cut along it.
- Province size follows the land: small in fertile valleys, on coasts and beside rivers, large on mountains and wasteland (`landArea.fertile`, `hills`, `mountain`, `waste`, in pixels), and per geography region through its `density.provinceAreaPx`. Without bands they follow `landProvincePixels` (0.35, 1, 2.2 and 3.4 times, scaled so the mean stays `landProvincePixels`). Sea provinces are small near a coast and large on the open sea (`seaArea.coastal` and `open`, from `seaProvincePixels`), and a channel no wider than `narrowStraitPx` (24) gets two sea provinces across it. A lake province covers about `lakeArea` pixels (default 6,000, at most an eighth of the map), so a lake no larger than that stays one province.
- `areaByRow` scales the land province area by position: `[row, factor]` points, row 0 at the top edge and 1 at the bottom, in increasing row order, with factors from 0.25 to 8, linear between the points and held beyond the ends. The factor multiplies the area after the plan is scaled to `landProvincePixels`, so rows with factor 1 keep their sizes. States keep their province counts, so they grow by the same factor. `[[0, 3], [0.3, 1.6], [0.45, 1], [1, 1]]` gives provinces about three times larger at the top edge and the usual size from the middle south. On a 512 by 256 test world the northern band (rows 0 to 0.3) had a mean of 246 pixels against 116 in the south, and 138 states instead of 171. `MAP_PARTITION_AREA_BY_ROW` reports, for each band between two points, the land provinces whose centre lies there, their mean area and its ratio to the band with the smallest factor; out-of-order rows or factors outside the range are refused with `MAP_PARTITION_AREA_BY_ROW_INVALID`. The area cap of an eighth of the map still applies.
- States and strategic regions are clusters over the province graph that avoid joining across rivers and ranges, prefer like ground, never mix geography regions or named seas, and respect `provincesPerState` (`[smallest, largest]`, or a region's own `density.provincesPerState`) and `regionSize`.
- `barrierStrength` (0 to 60, default 20) sets how hard borders are pulled onto natural lines; `minProvincePixels` (default 40) is the smallest planned province.

```json
{
  "id": "world",
  "kind": "create_world",
  "width": 5120,
  "height": 2560,
  "partition": "feature-aware",
  "landProvincePixels": 400,
  "partitionTuning": {
    "landArea": { "fertile": 120, "hills": 400, "mountain": 800, "waste": 1100 },
    "provincesPerState": [6, 12],
    "barrierStrength": 24
  }
}
```

All the engine rules hold as before: provinces are connected, no box exceeds an eighth of the map, no four provinces meet at a corner, provinces are at least 20 pixels where a same-kind neighbour exists, and at most 65,000 exist. A plan that needs more than 21,000 provinces is refused with `MAP_PARTITION_PROVINCE_COUNT_HIGH` and the fields to change; both partitions warn with that code above 14,000 provinces. Contradictory bands (`MAP_PARTITION_AREA_BANDS_CONTRADICTORY`), reversed ranges, a map too small for `minProvincePixels` (`MAP_PARTITION_MAP_TOO_SMALL`) and `partitionTuning` with `legacy` are refused before anything is written. Info notes report the provinces cut along rivers or straits (`MAP_PARTITION_SPLITS`) and coast pixels adjusted because a 2 x 2 block touched its own kind only at a corner (`MAP_PARTITION_MASK_SMOOTHED`). Check the result with `hoi4.map_inspect` and `quality: true` (border naturalness), or ask for it in the same call with `borderQuality`: `report` adds the measured province, state, region and country borders of the new world to the result, and `enforce` blocks the write below the targets (it needs the feature-aware partition and is refused with `legacy`, whose borders are at chance level). Countries of a feature-aware world without a reference picture are grown along natural lines by the territory service ([Assign territory to countries](#assign-territory-to-countries)).

Code that needs the same cut calls `partitionWorld` (`src/hoi4_agent_tools/map/partition.ts`): it takes `PartitionFields` (distance to river, ridge strength, slope, terrain class, region id, fertility and a barrier mask; `partitionFieldsFromBitmaps` computes a basic version from `heightmap.bmp`, `terrain.bmp` and `rivers.bmp`, `partitionFieldsFromGeography` adds regions and walls) and returns the provinces, the barrier raster, the size distribution and a weighted province graph (`buildProvinceGraph`, `provinceEdgeCosts`) that the territory assignment service reuses.

Measured on project-owned synthetic fixtures: a 1,024 x 512 world with a dense river net goes from province and state border enrichment 1.02 and 0.98 to 1.34 and 2.22 (natural share of state borders from 0.24 to 0.55). On a 5,120 x 2,560 fixture (400 and 2,500 pixel provinces) the legacy partition has 25,514 provinces and enrichment 0.97 and 0.90, the feature-aware one 17,061 (land mean 399 pixels, p10 228, p90 507; sea mean 2,345) and enrichment 1.75 and 3.38; it partitions in about 9 seconds and 0.8 GiB, and the whole `create_world` takes about 20 seconds. Province borders cannot be more enriched than the length of the natural lines allows; the numbers are in ADR 0058.

## Water, colour and the world edge

Three behaviours shape how a generated map looks in the game. The tool computes them offline from the engine's own formulas; it never runs the game, so the first in-game look still needs your review.

### Lakes

The engine draws water everywhere with an opacity that depends on the heightmap: a pixel at height 91 or lower is fully opaque, 93 is 56% opaque and 95 or higher is invisible. Every `create_world` therefore writes lake interiors at the sea height 89, with a one to two pixel bank toward the shore (93, then 91), and gives lake pixels the graphical terrain of the ocean (index 15 in the base game). A graphical terrain entry with `texture = 255`, such as the base game's `lakes` entry, names no atlas tile and is never chosen for a category.

Water that does not read as a lake is not written as one. Enclosed water below 60 pixels becomes land (`MAP_LAKE_TOO_SMALL`), and lake water that touches the open sea becomes sea (`MAP_LAKE_CONNECTED_TO_SEA`). Both appear as warnings with the pixel count and a location, so a reference picture's pond is never silently lost. The water colour maps use a shelf-to-deep gradient fitted to the base game and a lighter lake tint. This changes the output of every request that has lakes; the old output was a defect (see the changelog).

### Colour map and graphical terrain

`colormap.profile` is `legacy` (the original flat tints, kept so existing requests do not change) or `calibrated`. `look` (`vanilla-temperate`, `fertile`, `arid` or `custom`) chooses a palette set and selects the calibrated profile; `custom` needs `colormap.palette` with `{ "plains": { "r", "g", "b" }, ... }` for any of plains, farmland, forest, hills, desert, mountain, marsh, jungle, snow, urban, lakes and ocean. The calibrated map follows the base game's measurements (land mean value about 74, over a thousand distinct colours): dark class colours varied by low-frequency noise, hillshade, wetness and a slow hue drift, with permanent snow tinted as snow instead of plains. It also writes farmland (index 5) on wet flat plains, sparse forest (4) in thinned forest and grassy mountain (20) on wet mountains, when the active terrain files define those indices.

```json
{
  "id": "world",
  "kind": "create_world",
  "reference": { "imagePath": "references/world.png" },
  "look": "fertile",
  "edge": {},
  "ambientFrame": true
}
```

### The world edge

The engine wraps the map horizontally, so land that touches the first or last column is cut by a straight line where the world repeats. Without `edge` nothing changes and validation reports `MAP_EDGE_LAND_CUT` for such rows. With `edge`:

| `edge` field  | Default                                                      | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------- | ------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `mode`        | `sea-band` when `edge` is given                              | `sea-band` clears land from the east and west edges and the poles to open sea with a ragged outline; `rim` ends land at the seam in an impassable snow range; `wall` closes the seam with impassable land over the full height; `none` opts out.                                                                                                                                                                                                                                                                                  |
| `bandPx`      | `max(192, 4% of the width)`, at most a quarter of the width  | East and west sea band.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `polarPx`     | 64, at most a quarter of the height                          | North and south sea band; 0 lets land reach the top and bottom edges.                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `rimPx`       | 160 for `rim`, 48 for `wall`, at most a quarter of the width | Width of the rim range for `rim` or of the wall for `wall`. Heights rise from 150 to 230, the colour map darkens, and every land province on the first or last column becomes an impassable state. No adjacency row crosses the seam: the game draws one as a line across the whole map (`MAP_ADJACENCY_ACROSS_SEAM`, error).                                                                                                                                                                                                     |
| `wallTerrain` | `auto`                                                       | `wall` only: the look of the wall. `auto` takes, for each row and side, the terrain of the nearest land beyond the wall within four wall widths (snow where the land is snowy), or snow in the outer fifths of the map and mountain elsewhere where it meets only water, smoothed over about half a wall width of rows. A list of `{y0, y1, kind}` segments (rows from the top, inclusive; kind one of `snow`, `mountain`, `hills`, `desert`, `forest`, `plains`, `marsh`, `jungle`) sets it by rows; uncovered rows stay `auto`. |

A band wider than a quarter of the world is refused (`MAP_EDGE_BAND_TOO_WIDE`). A city inside a band that would be cleared is an error (`MAP_EDGE_FEATURE_IN_BAND`) naming it; land that is cleared is reported with its pixel count (`MAP_EDGE_LAND_CLEARED`). `ambientFrame: true` writes the north and south frame borders and the logo frame into `ambient_object.txt` at the base map's positions scaled to the world height (the north frame at `z = height + 142`, the south frame at `z = -140`); by default the file is a comment, which drops the frame. The wrap cannot be removed with data; the band makes it invisible and the rim makes it a wall. Which looks better in the game is for you to judge with a probe map. Rivers are routed before the rim is raised, so keep them out of a rim.

A `rim` leaves sea at the seam as sea, and ships sail across it, because the sea at both edges is one connected sea and an `impassable` adjacency is only known to separate land provinces (the base game's 93 all do). `wall` closes the seam for armies and fleets alike:

- A band between 60% and 100% of `rimPx` wide at the east and west edges, over the full height, becomes land; sea and lakes in it are filled (`MAP_EDGE_WALL_FILLED`, information). Its inner edge follows fractal noise, so it reads as a coast or cliff line rather than a ruled line. It gets the rim's heights and darker colours, the look `wallTerrain` sets, and the impassable rows across the seam.
- The seam is closed at any width, because the seam columns themselves are land. The default of 48 pixels keeps the wall at least one default land province (400 pixels, about 20 across) wide even where it is narrowest; for other province sizes, about 1.7 times the square root of `landProvincePixels` does the same.
- A land province with most of its pixels in the band belongs to the wall. The wall joins no landmass, strategic region or country across the seam (see [Create a new world](#create-a-new-world)): each side of it takes the continent of the land beside it, and its states the owner of the state they link to. The wall's provinces form their own states with `impassable = yes`, `force_link_ownership_to` the nearest passable state (counted in province steps over land and water) and that state's owner, as the base game's 21 impassable states do; the category is `enclave` where the mod defines it, with infrastructure 0 and no buildings, resources, victory points, ports or forts. A province that straddles the inner edge of the band goes wholly to the side holding most of its pixels.
- A city in the band (`MAP_EDGE_FEATURE_IN_BAND`) or a workspace capital in a wall province is an error. Capitals are never placed in the wall.
- Validation of a `wall` world reports water on the first or last column as `MAP_EDGE_WALL_OPEN` (error) instead of `MAP_EDGE_LAND_CUT`.
- With `polarPx: 0` land runs off the top and bottom edges, which validation reports as `MAP_POLAR_LAND` (information); the frame borders are drawn over those rows.

### Appearance validation

`hoi4.map_inspect` and every `create_world` check the files that decide the look, for the files the mod ships: `heightmap.bmp`, `terrain.bmp`, `rivers.bmp`, `trees.bmp`, `cities.bmp`, `world_normal.bmp` and the colour maps. Format and size defects are errors; statistical deviations are warnings. Severities are set so the installed base game raises no error.

| Code                                                                                   | Severity         | Meaning                                                                                                                                                                        |
| -------------------------------------------------------------------------------------- | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `MAP_LAKE_SURFACE_TOO_HIGH`                                                            | error or warning | Lake pixels above height 91 away from the shore; an error when more than 5% of the lake.                                                                                       |
| `MAP_LAKE_TEXTURE_UNRENDERED`                                                          | error            | A pixel uses a graphical terrain with `texture = 255`.                                                                                                                         |
| `MAP_LAKE_TOO_SMALL`, `MAP_LAKE_CONNECTED_TO_SEA`, `MAP_HEIGHT_LAKE_ABOVE_SURFACE`     | warning          | A lake body under 60 pixels, a lake province bordering the sea, lake pixels at or above the water surface.                                                                     |
| `MAP_HEIGHT_FORMAT`, `_SIZE`, `_LAND_BELOW_COAST`, `_SEA_ABOVE_SURFACE`, `_SEAM_STEP`  | error or warning | Heightmap depth and size, land under 94, sea above 94 and a step between the first and last column.                                                                            |
| `MAP_TERRAIN_BITMAP_FORMAT`, `_SIZE`, `_INDEX_UNDEFINED`                               | error or warning | Terrain bitmap depth, size and palette indices no `common/terrain` entry defines (an error when widespread).                                                                   |
| `MAP_RIVER_FORMAT`, `_SIZE`, `_INDEX_INVALID`, `_BLOCK`                                | error            | River bitmap depth, size, indices other than 0 to 11, 254 and 255, and 2 x 2 blocks of river pixels (a warning when rare).                                                     |
| `MAP_RIVER_PALETTE_COUNT`, `_NOT_ORTHOGONAL`, `_SOURCE_COUNT`, `_ON_WATER`, `_DENSITY` | warning          | Header colour count other than 0, pixels with no orthogonal river neighbour, rivers without exactly one source, river pixels on sea, more than 2.5% of land or 130,000 pixels. |
| `MAP_TREES_FORMAT`, `_SIZE`, `_INDEX_INVALID`, `_ON_WATER`                             | error or warning | Tree bitmap depth, size (75/256 of the map), indices beyond the palette and trees over open water.                                                                             |
| `MAP_COLORMAP_SIZE`                                                                    | error            | A colour map that is not half (land) or 1/2, 1/4, 1/8 (water) of the province map.                                                                                             |
| `MAP_COLORMAP_RANGE`, `MAP_WATER_COLORMAP_FLAT`                                        | warning          | Land mean value outside 50 to 100, fewer than 400 distinct 5-bit colours or a deviation under 15; a flat water map.                                                            |
| `MAP_NORMAL_SIZE`, `_NOT_UNIT`, `_RESPONSE`, `MAP_CITIES_SIZE`, `_INDEX_UNDEFINED`     | error or warning | Normal map size and unit length, its response to the height step (the base game's is about 2.6) and the city map.                                                              |
| `MAP_EDGE_LAND_CUT`                                                                    | warning or error | Land on the first or last column; an error when the world was created with `sea-band`.                                                                                         |
| `MAP_EDGE_WALL_OPEN`                                                                   | error            | Water on the first or last column of a world created with `wall`.                                                                                                              |
| `MAP_SEAM_LAND_ADJACENCY`, `MAP_POLAR_LAND`, `MAP_COLORMAP_ALPHA_CITY`                 | info             | Land provinces that meet across the seam (and how many are blocked), land in the top and bottom rows, city lights over water.                                                  |

Not implemented: a check that river widths never narrow downstream (it needs a flow direction the file does not hold), and a mesh check for `trees.bmp` beyond the declared palette. Bitmaps are read in row strips and validation yields between strips, so a 13-million-pixel map stays cancellable and within memory.

## Worked example: build a world, then reshape it

1. Create the world. The same seed always gives the same world.

   ```json
   {
     "operations": [
       {
         "id": "world",
         "kind": "create_world",
         "width": 1024,
         "height": 512,
         "seed": 11,
         "countries": [
           { "tag": "AUR", "name": "Aurelia" },
           { "tag": "BOR", "name": "Borea", "share": 2 }
         ]
       }
     ]
   }
   ```

2. Inspect it. `hoi4.map_inspect` with `references: true` lists scripts that still name base-game states. Fix those with `remap_map_references` (to a new state) or by replacing the script.

3. Reorganise in one request. The merge folds state 12 into state 11 and rewrites every script that named 12; the move gives one province to a neighbour with its share of population, resources and factories.

   ```json
   {
     "operations": [
       {
         "id": "merge",
         "kind": "merge_states",
         "targetStateId": 11,
         "sourceStateIds": [12],
         "remapReferences": "override"
       },
       {
         "id": "move",
         "kind": "move_state_provinces",
         "sourceStateId": 11,
         "targetStateId": 13,
         "provinceIds": [402]
       }
     ]
   }
   ```

4. Repair what a change leaves behind. `rebuild_supply` joins new or changed states to their country's supply network, `regenerate_map_positions` adds missing building, unit and weather positions, and `hoi4.map_inspect` with `references: true` must report no `MAP_SCRIPT_REFERENCE_MISSING` and no `MAP_REFERENCE_NEEDS_REVIEW` follow-ups before the mod is released.

`tests/unit/map-reorganise.test.ts` runs this sequence on a generated world and checks that totals of manpower, resources and factories are unchanged.

## Dated state history

Map inspection reads active `common/bookmarks/*.txt` sources and uses the earliest valid bookmark date as the state-history basis. Supported owner, controller, core, claim, victory-point, and building commands in earlier dated blocks contribute to the inspected state and its rendered owner or controller layer. If no bookmark date is available, dated state fields retain their direct values and inspection reports `MAP_STATE_DATED_HISTORY_UNRESOLVED`.

Map rewrites preserve dated source blocks byte-for-byte. An update to a field overridden by an applicable dated block returns `MAP_DATED_STATE_HISTORY_CONFLICT`. Province membership changes also block when a dated victory point or building entry would need remapping. A split divides dated blocks like the undated values: dated ownership, cores and other effects apply to both parts, dated victory points and province buildings follow their provinces, level buildings keep their level and slot buildings divide by the same land share. A merge carries the source states' dated blocks into the target, but refuses a source whose dated history sets building levels (`MAP_DATED_STATE_DISTRIBUTION_UNSUPPORTED`), because each part's later value replaces its own and the two cannot be combined; move those provinces with `move_state_provinces` or edit the block first. A merge keeps the highest level building and sums slot buildings, and its distribution policy may be omitted. A direct edit with only later dated changes may proceed; those later commands remain and can supersede the direct value at later bookmarks. Edit the dated source deliberately when that later behavior is the intended change.

`floating_harbor` placement rows differ from fixed `naval_base_spawn` ports. Their XYZ coordinates normally identify a sea placement, while the final numeric field names a land target. The map catalog does not count floating-harbor placements as starting naval-base locators. A missing or non-land target is an error. An off-sea position or an unusual state/coastal association is a review warning because those patterns also occur in installed vanilla map data; the warning retains the exact source line.
