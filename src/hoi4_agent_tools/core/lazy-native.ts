import { createRequire } from 'node:module';
import type SharpFunction from 'sharp';
import type * as Fontkit from 'fontkit';

/**
 * Loads the image and font libraries on first use instead of when the server starts. The
 * rendering modules are imported by the tool surface, so a plain `import 'sharp'` reads about
 * forty library files and the native image library before the stdio server can answer
 * `initialize`. On a cold or loaded Windows machine that was most of the 14 s start. Only the
 * tools that render or measure text pay for them now, on their first call.
 */
const nodeRequire = createRequire(import.meta.url);

let sharpFunction: typeof SharpFunction | undefined;
function loadedSharp(): typeof SharpFunction {
  sharpFunction ??= nodeRequire('sharp') as typeof SharpFunction;
  return sharpFunction;
}

/** The `sharp` function and its static members (`kernel`, `cache`, `versions`), loaded on first use. */
const sharp = new Proxy((): void => undefined, {
  apply: (_target, thisArgument, argumentList: unknown[]): unknown =>
    Reflect.apply(loadedSharp(), thisArgument, argumentList),
  get: (_target, property): unknown => Reflect.get(loadedSharp(), property),
}) as unknown as typeof SharpFunction;

export default sharp;

let fontkit: typeof Fontkit | undefined;

/** `fontkit.create`, with the font library loaded on the first call. */
export const createFont: typeof Fontkit.create = (
  ...argumentList: Parameters<typeof Fontkit.create>
) => {
  fontkit ??= nodeRequire('fontkit') as typeof Fontkit;
  return fontkit.create(...argumentList);
};
