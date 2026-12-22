# ADR 0094: One connected terrain system built from shared pixel fields

Status: accepted as the direction (Agent Tools lead, 17 December 2026). It is built in steps, and each step that lands updates this record and [the map guide](../map.md).

## Context

`create_world` and `add_landmass` draw land, sea and lakes first and then fit the relief to that mask. Relief comes from the drawn areas: plateaus with smoothstep rims, ranges, passes and full-resolution detail noise. A coast ease lowers high ground toward the sea. Nothing erodes the land. Rivers are routed over a priority flood and carved on the half-resolution grid with the same rain everywhere, then traced at full resolution over heights they do not cut. Temperature depends on the row only, and moisture is plain noise. Terrain types, trees and colours read the class of each province, which comes from its mean height and moisture against quantiles. So they change at province borders, not with the land.

Each fault found on generated maps has so far been fixed by one more special rule: the coast ease and ramp, plateau rim shapes, lake banks, snow thresholds, a tree density table and the colour classes. Each fix moved the artificial look somewhere else. On generated maps, rims run straight along the drawn outlines, wide flat tables share one height, a terrain band of constant width follows the shore, and trees stop at straight province borders.

## Decision

Relief, mountains, rivers, coasts, climate and vegetation come from one connected chain of pixel fields. Every later field reads the earlier ones. The drawn input stays a constraint: users draw the land, the sea and the named features, and the chain makes them believable. This is how mapgen4 treats drawn maps.

### The chain

1. **Uplift.** Ranges, plateaus and volcanoes from the model, a picture's painted relief, and land elevation become an uplift field, warped by noise so no drawn outline survives as a ruler-straight rim. They no longer set finished heights.
2. **Erosion.** An implicit stream-power solver (Braun and Willett 2013, the core of FastScape) runs a few dozen steps, with the sea as base level. A thermal pass then caps slopes, and a short droplet pass adds fine gullies. Valleys, spurs, varied scarps and coastal slopes all come from this pass.
3. **Drainage.** At full resolution, Priority-Flood with epsilon (Barnes, Lehman and Mulla 2014) fills depressions, so every pixel drains. D8 flow then gives the accumulation. Lakes are the filled basins. The erosion step uses the same graph.
4. **Rivers.** A threshold on accumulation picks the rivers, which are traced on the eroded heights and widened with flow. Model rivers stay as constraints.
5. **Temperature.** The latitude curve of the model's climate, minus a lapse rate times height, with a small moderating term near the sea.
6. **Moisture.** Wind belts by latitude, or the model's `windFrom`, carry moisture from the sea. Air loses it on rising ground, which leaves a rain shadow behind ranges. Rivers and lakes add moisture. The resulting rainfall also feeds the drainage of step 3.
7. **Terrain type and colours.** Both are set per pixel from height, slope, temperature and moisture, by a Whittaker-style lookup. A province's terrain is the majority of its pixels.
8. **Trees.** Stands are placed by Poisson-disk sampling with a variable radius. Density comes from the biome, moisture and slope, aiming at the base game's share of about 10% of all pixels. Islands get their share too.

### Two rules for every step

- **Fields, not borders.** No field is read from province borders or province classes. Provinces, states and regions follow the land, not the other way round.
- **Judged from far and close.** Each step is judged on the whole map at strategic zoom and on three close-ups beside the base game at the same size. A reviewer with a fresh context judges it, and the step's author never does. A set of fictional example maps reruns after every step. Each input picture must stay recognisable in the result, and coastlines laid over each other are the check.

### How it is built

The chain is built in steps, and each step replaces special rules. Drainage replaces the half-grid routing and the lake banks. Erosion replaces the plateau rim rule, the coast ease and ramp, and the shared table height. Climate replaces noise moisture and row-only temperature. Per-pixel terrain replaces province quantile terrain, the variant rules and the class colours. Trees replace the density table. Every step lands in TypeScript and Rust with bit parity, as the relief does today (ADR 0091).

### Methods and code

The methods, with their licences and status, are in the [terrain methods register](../research/terrain-methods.md). The solver, Priority-Flood and the Poisson sampler are our own code, ported from the papers. MIT, BSD and Apache code is read and may be adapted with its notice: WorldEngine, mapgen4, StreamPowerErosion and fastscape. GPL code is a method reference only and is never copied or linked: fastscapelib, RichDEM and the `richdem` crate. Public-domain elevation data serves as a test reference for slope and relief statistics, never as input: GMTED2010 and ETOPO 2022 (CC0) for shelf slopes.

### Rejected

- **More special rules per fault.** This was the old method. Wider rim noise and a longer coast ease each moved the fault elsewhere, and none of those fixes passed a fresh review.
- **Droplet erosion alone.** It gives local gullies but no connected valleys or drainage.
- **Plate tectonics simulation** (WorldEngine's pyplatec). Our users draw where land and ranges are, so simulating plates would fight their drawing.
- **Köppen classes.** They need monthly data, and the chain models no seasons yet. Deferred until it does.
- **Linking an existing Rust erosion crate.** The candidates are new, unaudited or GPL, and a port keeps the TypeScript and Rust parity.

## Consequences

- This direction supersedes parts of ADR 0056 (the coast ramp, the plateau rims and the half-resolution river routing) and the province-class trees, terrain and colours of the world generator. Those remain in force until their step lands. Each step records what it replaced.
- Coast and tree changes made before this record (the coast ease and the climate-banded trees) are first steps with named faults. The chain replaces them, and they get no further repairs.
- Generated maps change bytes at each step, so fixture hashes and parity fixtures are regenerated with each one.
- Erosion costs time. Each step reports the wall time of `create_world` at the base game's map size, and the solver's step count is bounded so a world still builds in minutes.
