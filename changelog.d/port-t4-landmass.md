- `hoi4.map_rewrite` has a new operation, `add_landmass`: it adds one island with relief to an existing map, in open sea. The island comes from a geography model on the map's frame (one land plus its ranges, passes, volcanoes, plateaus, rivers and lakes) or from a drawn mask image. One operation writes:
  - its land and lake provinces, in `provinces.bmp` and `definition.csv`;
  - the heightmap, rivers, terrain, trees and normal map;
  - the land and water colour maps;
  - its states (optionally owned by an existing country);
  - its own new strategic region, with weather;
  - building, unit and weather positions, and supply nodes and railways when asked;
  - sea crossings when asked.

  By default the island never changes an existing strategic region (issue 223). With the opt-in `absorbCoveredSeaProvinces`, a sea province the island covers whole becomes its land: it keeps its id and colour, and leaves its old region, which must stay non-empty and connected. The opt-in is refused, with each reference listed, when anything uses that province as sea (adjacencies, supply nodes, railways, naval building positions, states, fleets or scripts). Every sea province it takes pixels from keeps its id, its region and one connected piece, and becomes coastal where it now touches land. The write is refused with a named reason when the mask lies over or beside land, reaches the map edge, is not one piece, would empty or split a sea province, has a lake on its coast, exceeds the province id limit, or names an unknown owner, continent, state category or region. The map rewrite then validates the whole map against its baseline and blocks any new error-level finding, as for every map operation. The island is planned on the shared Rust engine (`map.add_landmass`); the relief, river, terrain and province synthesis of `create_world` is ported there for it and reused unchanged. Public schema addition: a new `add_landmass` member of the map operation schema.
