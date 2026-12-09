# ADR 0093: An island with relief on an existing map, as one map operation on the engine

Status: accepted (Agent Tools lead, packet T4, decisions D-152 and D-153)

## Context

A mod made from one short prompt often needs new land on the map it starts from. `create_world` builds a whole new map, and the province operations split, merge or move existing provinces, but no tool could add land with relief, rivers, terrain, states and a strategic region to an existing map.

Issue 223 is a map write that every validator passed and that still crashed the game at load. The exact property is unknown; the evidence points at a strategic region left in a shape the engine cannot handle. Any new land must therefore keep every existing strategic region exactly as it was.

The relief, river, terrain and province synthesis exists in TypeScript for `create_world`. ADR 0091 moves writers to the Rust engine as operations that return a rewrite plan.

## Decision

**One operation, `add_landmass`, of `hoi4.map_rewrite`.** It adds one island in open sea. The island comes from a geography model on the map's own frame (one land plus its ranges, passes, volcanoes, plateaus, rivers and lakes; the same schema `create_world` takes) or from a drawn mask image. Seas, regions, biomes, climate, straits, sites, roads and places are refused with the reason. The operation writes:

- the provinces, in `provinces.bmp` and `definition.csv`;
- the heightmap, rivers, terrain, trees and normal map;
- the land and water colour maps;
- the states, each grouped from neighbouring provinces (`growClusters`);
- one new strategic region, with weather;
- positions, and supply nodes, railways and sea crossings when asked;
- English names for the states, victory points and region.

**Planned on the engine (`map.add_landmass`).** The engine reads the scanned map files by path, with size and SHA-256 checks, as `map.validate` does. It returns every changed file and its source hash, and writes nothing. The TypeScript adapter resolves the geography with the existing resolver and reads a mask image from inside the workspace roots. It writes the names through the existing state localisation writer, which stays TypeScript until the workspace services are ported. The map rewrite then validates the whole map against its baseline and writes one transaction, as for every map operation.

**The relief is the port of `create_world`'s relief, unchanged.** The TypeScript `relief/`, province generation, terrain classes, colour maps, water, weather, positions and supply are ported file for file into `engine/crates/map/src/relief`, `positions.rs` and `supply.rs`. P13b's `create_world` port reuses them. `tests/relief_parity.rs` holds the port to the TypeScript output byte for byte, on fixtures `scripts/relief-parity.ts` writes from project-owned geographies.

**The relief runs on the whole map frame.** The synthesis scales its noise and features to the frame width. A cropped window would draw a small island at continent scale. Only the island's pixels and the sea shelf beside them are written back. Every other pixel keeps its bytes, and a bitmap keeps its headers and palette.

**Existing strategic regions never change by default.** Every new province (land and lakes) goes into one new region, one connected piece by construction. No existing region file is in the plan unless `absorbCoveredSeaProvinces` is set (below).

**Sea provinces stay whole.** Each sea province the island takes pixels from keeps its id and region.

- A sea province the island would cover entirely is refused, unless the request opts in with `absorbCoveredSeaProvinces`. Then the province becomes island land:
  - it keeps its id and colour, and its `definition.csv` row becomes a land row;
  - its land is split like the rest of the island: the id and colour stay on the piece that covers most of its old pixels, and the other pieces are new provinces (#363);
  - it joins the island's region and one of its states;
  - its old region file loses exactly that id, byte for byte otherwise.

  The opt-in is refused in these cases:
  - `MAP_LANDMASS_SEA_REFERENCED`, with every reference listed: anything uses the province as sea.
    - The engine checks adjacencies (from, to and through), supply nodes, railways, naval building positions, states, and the `sea_starts` and `lakes` lists of `default.map`.
    - The TypeScript adapter reads the map reference folders and every other `common/` script. It refuses fleets in `history/units` and any other script that names the province.
    - A script that does not parse is searched as text. It refuses only when it holds the province id as a whole number: the base game itself ships unparsable scripts, which would otherwise block every absorb.
    - A province name (`PROV<id>`) written for the sea gives the warning `MAP_LANDMASS_ABSORBED_NAME`, and the write still happens.
  - `MAP_LANDMASS_REGION_EMPTY`: its old region would be left empty.
  - `MAP_LANDMASS_REGION_SPLIT`: its old region would fall into more pieces without it.
  - `MAP_LANDMASS_UNREPRESENTABLE`: a lake of the island lies over it.

  This is the one write that touches an existing region. It keeps that region non-empty and connected, which the issue 223 evidence points to. It is opt-in, and the in-game check adds a case with an absorbed province.

- A piece the island cuts off from a sea province's main body is handled by size:
  - a sliver of up to 24 pixels becomes the island's land;
  - a larger piece goes to the neighbouring sea province it borders most, one of its own strategic region first.
- No strategic region may end up in more connected pieces than it had. Otherwise the write is refused with `MAP_LANDMASS_REGION_SPLIT`.
- Coast corners where four provinces would meet are repaired one pixel at a time, and refused when no repair keeps every province connected.
- Coastal flags are recomputed in both directions for every sea province that changed.
- Positions that end up outside their own province or region are planned again; every other record is kept.

**Refusals carry a named reason.** The codes are:

| Code                             | Reason                                                                            |
| -------------------------------- | --------------------------------------------------------------------------------- |
| `MAP_LANDMASS_OVER_LAND`         | the island lies over or beside land or a lake                                     |
| `MAP_LANDMASS_AT_EDGE`           | it reaches the map edge                                                           |
| `MAP_LANDMASS_NOT_ONE_PIECE`     | it is more than one piece                                                         |
| `MAP_LANDMASS_SEA_SPLIT`         | it would empty a sea province, or cut off a piece no other sea province borders   |
| `MAP_LANDMASS_REGION_SPLIT`      | it would leave a strategic region in more pieces                                  |
| `MAP_LANDMASS_REGION_EMPTY`      | absorbing a sea province would leave its old region empty                         |
| `MAP_LANDMASS_SEA_REFERENCED`    | a sea province it would absorb is used as sea (each reference listed)             |
| `MAP_LANDMASS_PROVINCE_LIMIT`    | it would pass the 65,535 province id limit                                        |
| `MAP_LANDMASS_TOO_SMALL`         | it is too small for one province                                                  |
| `MAP_LANDMASS_UNREPRESENTABLE`   | it has a lake on the coast, or input the relief cannot represent                  |
| `MAP_LANDMASS_UNKNOWN_REFERENCE` | it names an unknown owner, continent, state category, crossing province or region |
| `MAP_LANDMASS_SOURCE_UNSAFE`     | a map file cannot be edited safely                                                |

## Consequences

The water colour maps are written uncompressed, as `create_world` writes them, so a base-game map's DXT5 water maps grow. A BC3 encoder is a possible follow-up for file size.

An island's terrain classes come from elevation quantiles over the island alone, as a new world's come from its own land.

The packet counts as done only after a game start, run by Live Tools and never by the tool. Load to the menu, start as the island's owner and run 30 days.
