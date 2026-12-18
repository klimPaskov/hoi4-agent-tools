/**
 * A caller-supplied climate for `create_world` (issue 265). Without one, a world is Earth-like:
 * warm at the middle row and cold toward both edges. With a temperature ramp, the annual mean
 * temperature follows the ramp from the top of the map to the bottom instead, so a world can be
 * cold in the north and warm all the way to the south edge.
 *
 * The rest of the generator reads latitude (weather, terrain classes, ice caps). A ramp is turned
 * into the latitude at which the default world has the same annual mean, so every stage follows
 * the requested climate without a second climate model.
 */

/** A row of the map (0 the top edge, 1 the bottom edge) and its annual mean temperature in C. */
export interface ClimateRampPoint {
  y: number;
  temperature: number;
}

export interface WorldClimateInput {
  /** At least two rows; linear between them and flat beyond the first and the last. */
  temperatureRamp: readonly ClimateRampPoint[];
}

/** The default world's annual mean at the middle row, and its drop from there to an edge row. */
export const DEFAULT_EQUATOR_TEMPERATURE = 30;
export const DEFAULT_POLE_DROP = 45;
/** The annual means a ramp may ask for. */
export const CLIMATE_TEMPERATURE_MIN = -30;
export const CLIMATE_TEMPERATURE_MAX = 30;

/** Annual mean temperature of the ramp at `y` (0 the top edge, 1 the bottom edge). */
export function rampTemperature(climate: WorldClimateInput, y: number): number {
  const points = [...climate.temperatureRamp].sort((a, b) => a.y - b.y);
  const first = points[0]!;
  const last = points[points.length - 1]!;
  if (y <= first.y) return first.temperature;
  if (y >= last.y) return last.temperature;
  for (let index = 1; index < points.length; index += 1) {
    const right = points[index]!;
    if (y > right.y) continue;
    const left = points[index - 1]!;
    const span = right.y - left.y;
    const t = span <= 0 ? 1 : (y - left.y) / span;
    return left.temperature + (right.temperature - left.temperature) * t;
  }
  return last.temperature;
}

/**
 * The signed latitude at which the default world has the ramp's annual mean at `y`: 0 for 30 C,
 * 1 for -15 C, up to 4/3 for -30 C. It is always positive (northern seasons), because a ramp
 * world has no equator to mirror its seasons across.
 */
export function climateLatitude(climate: WorldClimateInput, y: number): number {
  const temperature = Math.min(
    CLIMATE_TEMPERATURE_MAX,
    Math.max(CLIMATE_TEMPERATURE_MIN, rampTemperature(climate, y)),
  );
  return (DEFAULT_EQUATOR_TEMPERATURE - temperature) / DEFAULT_POLE_DROP;
}
