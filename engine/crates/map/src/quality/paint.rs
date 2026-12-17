//! The `border-quality` overlay of the offline render.
//!
//! Ported from `paintBorderQuality` in `src/hoi4_agent_tools/map/render.ts`, commit `b55a8aad`.
//! The state borders (the province borders when there are no states) are green where they follow
//! a river, slope, lake shore or terrain change and orange where they do not, and the worst
//! artificial run of every layer is drawn two pixels wide in the layer's colour.

use super::border::{BorderQualityOptions, border_edge_pixels, for_each_border_edge, measure_border_naturalness};
use super::input::border_quality_input_from_index;
use crate::model::{MapError, MapIndex};

const NATURAL: [u8; 3] = [86, 214, 126];
const ARTIFICIAL: [u8; 3] = [226, 128, 48];

/// `borderRunColors`, white for a layer that has no colour.
fn run_color(layer: &str) -> [u8; 3] {
    match layer {
        "state" => [255, 64, 64],
        "region" => [255, 224, 64],
        "country" => [255, 64, 255],
        _ => [255, 255, 255],
    }
}

/// Measures the map and calls `set_pixel(x, y, colour)` for every pixel the overlay paints, in the
/// order the TypeScript renderer paints them (later calls overwrite earlier ones).
pub fn paint_border_quality(index: &MapIndex, set_pixel: &mut dyn FnMut(usize, usize, [u8; 3])) -> Result<(), MapError> {
    let from_index = border_quality_input_from_index(index, None)?;
    let input = from_index.input;
    let options = BorderQualityOptions { collect_paint: true, ..Default::default() };
    let measured = measure_border_naturalness(&input, &options)?;
    let width = input.width;
    let surface = input.layers.iter().find(|layer| layer.name == "state").or_else(|| input.layers.first());
    if let Some(surface) = surface {
        for_each_border_edge(&measured.table, &surface.labels, &mut |key, natural| {
            let [pixel, _] = border_edge_pixels(width, key);
            set_pixel(pixel % width, pixel / width, if natural { NATURAL } else { ARTIFICIAL });
        });
    }
    for layer in &input.layers {
        let color = run_color(&layer.name);
        let Some(paint) = &measured.paint else { continue };
        for (name, runs) in paint {
            if *name != layer.name {
                continue;
            }
            for keys in runs {
                for &key in keys {
                    for pixel in border_edge_pixels(width, key) {
                        set_pixel(pixel % width, pixel / width, color);
                    }
                }
            }
        }
    }
    Ok(())
}
