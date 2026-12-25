//! Ported from `src/hoi4_agent_tools/map/world-preview.ts`: the offline evidence of a generated
//! world (`generatedWorldOperationIds`, `buildWorldPreviewArtifacts`).
//!
//! Bounded offline evidence, sampled directly from the generated map, never from the game. The
//! artifacts are returned as plain data ([`ArtifactWrite`]); the caller publishes them with the
//! artifact store, as the TypeScript caller passes them to `ArtifactStore.put`.
//!
//! Encoding: the TypeScript server draws, resizes and encodes with sharp (libvips and libpng). The
//! pixel arrays of the terrain and political panels, the label text and the JSON are the TypeScript
//! ones bit for bit. The PNG bytes are this encoder's, so a comparison with the TypeScript server
//! is by decoded pixels (as `hoi4-artifacts`' image diff). A reference picture of exactly the panel
//! size is placed unchanged, as libvips does; one of another size is resampled with a Lanczos3
//! kernel of this crate, which is not libvips' arithmetic (see [`resize_contain`]).

use std::collections::{HashMap, HashSet};
use std::io::Cursor;

use hoi4_artifacts::error::StoreError;
use hoi4_artifacts::image::RenderBudget;
use hoi4_artifacts::store::ArtifactWrite;
use hoi4_core::canonical::{canonical_json, compare_code_units};
use hoi4_core::diagnostics::{Diagnostic, Severity};
use serde_json::{Map, Value, json};

use super::preview_style::{PreviewColor, preview_graphical_terrain, preview_political_palette};
use crate::model::{MapError, MapIndex};
use crate::positions::HeightSampler;
use crate::relief::math::js_round;

/// `RENDER_MAX_DECODED_PIXELS` of `core/render-budget.ts`.
pub const RENDER_MAX_DECODED_PIXELS: u64 = 16_777_216;

/// `WorldPreviewReference`: the reference picture of one `create_world` operation.
#[derive(Debug, Clone)]
pub struct WorldPreviewReference {
    pub operation_id: String,
    pub bytes: Vec<u8>,
}

/// The part of a map plan `generatedWorldOperationIds` reads: the operations as `(kind, id)`, the
/// plan's diagnostics and its blockers.
#[derive(Debug, Clone, Copy)]
pub struct WorldPlanView<'a> {
    pub operations: &'a [(&'a str, &'a str)],
    pub diagnostics: &'a [Diagnostic],
    pub blockers: &'a [Diagnostic],
}

/// `generatedWorldOperationIds`: a rolled-back generation must never present the unchanged source
/// map as a new world.
pub fn generated_world_operation_ids(plan: &WorldPlanView) -> HashSet<String> {
    let requested: HashSet<&str> = plan.operations.iter().filter(|(kind, _)| *kind == "create_world").map(|(_, id)| *id).collect();
    let blocked: HashSet<&str> = plan.blockers.iter().filter_map(|blocker| blocker.operation_id.as_deref()).collect();
    plan.diagnostics
        .iter()
        .filter_map(|diagnostic| {
            let id = diagnostic.operation_id.as_deref()?;
            (diagnostic.code == "MAP_WORLD_CREATED" && requested.contains(id) && !blocked.contains(id)).then(|| id.to_string())
        })
        .collect()
}

/// The terrain colours of the preview (`terrainColors`), in the TypeScript key order.
const TERRAIN_COLORS: [(&str, [u8; 3]); 12] = [
    ("plains", [151, 177, 104]),
    ("hills", [128, 147, 98]),
    ("mountain", [139, 139, 130]),
    ("forest", [64, 115, 66]),
    ("jungle", [40, 93, 56]),
    ("marsh", [110, 154, 144]),
    ("desert", [219, 194, 128]),
    ("urban", [159, 144, 136]),
    ("ocean", [40, 80, 116]),
    ("lakes", [68, 127, 159]),
    ("lake", [68, 127, 159]),
    ("snow", [232, 235, 232]),
];

/// The own property names of `Object.prototype`: `terrainColors[name]` is not `undefined` for them
/// in the TypeScript, so a province whose terrain bears such a name is not painted the fallback
/// colour but with `NaN` channels, which a `Buffer` stores as 0.
const OBJECT_PROTOTYPE_NAMES: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "__proto__",
    "toLocaleString",
];

/// `terrainColors[key] ?? terrainColors.plains` as the byte channels before shading, `None` when
/// the channels are `NaN` (a name of `Object.prototype`).
fn terrain_color(key: &str) -> Option<[u8; 3]> {
    if let Some((_, color)) = TERRAIN_COLORS.iter().find(|(name, _)| *name == key) {
        return Some(*color);
    }
    if OBJECT_PROTOTYPE_NAMES.contains(&key) {
        return None;
    }
    Some(TERRAIN_COLORS[0].1)
}

fn ocean() -> [u8; 3] {
    TERRAIN_COLORS[8].1
}

/// `glyphs` of the label bitmap font, one row string per scan line.
fn glyph(letter: char) -> Option<[&'static str; 7]> {
    Some(match letter {
        'A' => ["01110", "10001", "10001", "11111", "10001", "10001", "10001"],
        'C' => ["01111", "10000", "10000", "10000", "10000", "10000", "01111"],
        'D' => ["11110", "10001", "10001", "10001", "10001", "10001", "11110"],
        'E' => ["11111", "10000", "10000", "11110", "10000", "10000", "11111"],
        'F' => ["11111", "10000", "10000", "11110", "10000", "10000", "10000"],
        'G' => ["01111", "10000", "10000", "10111", "10001", "10001", "01111"],
        'I' => ["11111", "00100", "00100", "00100", "00100", "00100", "11111"],
        'L' => ["10000", "10000", "10000", "10000", "10000", "10000", "11111"],
        'N' => ["10001", "11001", "10101", "10011", "10001", "10001", "10001"],
        'O' => ["01110", "10001", "10001", "10001", "10001", "10001", "01110"],
        'P' => ["11110", "10001", "10001", "11110", "10000", "10000", "10000"],
        'R' => ["11110", "10001", "10001", "11110", "10100", "10010", "10001"],
        'T' => ["11111", "00100", "00100", "00100", "00100", "00100", "00100"],
        'V' => ["10001", "10001", "10001", "10001", "10001", "01010", "00100"],
        'W' => ["10001", "10001", "10001", "10101", "10101", "11011", "10001"],
        _ => return None,
    })
}

/// A packed RGB picture drawn onto; the labels of the side-by-side panel go through here.
struct Rgb {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Rgb {
    fn solid(width: usize, height: usize, color: [u8; 3]) -> Self {
        let mut data = Vec::with_capacity(width * height * 3);
        for _ in 0..width * height {
            data.extend_from_slice(&color);
        }
        Self { width, height, data }
    }

    /// Place an opaque picture at `(left, top)`, clipped to this one.
    fn place(&mut self, source: &[u8], source_width: usize, source_height: usize, left: usize, top: usize) {
        for y in 0..source_height {
            if top + y >= self.height {
                break;
            }
            let columns = source_width.min(self.width.saturating_sub(left));
            let from = y * source_width * 3;
            let to = ((top + y) * self.width + left) * 3;
            self.data[to..to + columns * 3].copy_from_slice(&source[from..from + columns * 3]);
        }
    }

    /// Place a picture with an alpha channel (`over`, rounding division by 255).
    fn place_rgba(&mut self, source: &[u8], source_width: usize, source_height: usize, left: usize, top: usize) {
        for y in 0..source_height {
            for x in 0..source_width {
                if left + x >= self.width || top + y >= self.height {
                    continue;
                }
                let pixel = &source[(y * source_width + x) * 4..][..4];
                let alpha = u32::from(pixel[3]);
                let target = ((top + y) * self.width + left + x) * 3;
                for (channel, &over) in pixel[..3].iter().enumerate() {
                    let below = u32::from(self.data[target + channel]);
                    self.data[target + channel] = ((u32::from(over) * alpha + below * (255 - alpha) + 127) / 255) as u8;
                }
            }
        }
    }

    /// `labelSvg`: 2 by 2 pixel squares of `#e8edf2` for every set bit of the label glyphs.
    fn labels(&mut self, labels: &[(&str, usize, usize)]) {
        for &(text, x, y) in labels {
            for (letter_index, letter) in text.chars().enumerate() {
                let Some(rows) = glyph(letter) else { continue };
                for (row, bits) in rows.iter().enumerate() {
                    for (column, bit) in bits.bytes().enumerate() {
                        if bit != b'1' {
                            continue;
                        }
                        let (left, top) = (x + letter_index * 12 + column * 2, y + row * 2);
                        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                            if left + dx < self.width && top + dy < self.height {
                                let at = ((top + dy) * self.width + left + dx) * 3;
                                self.data[at..at + 3].copy_from_slice(&[232, 237, 242]);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Encode 8-bit RGB as a PNG.
pub(crate) fn encode_png_rgb(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Balanced);
        encoder.set_filter(png::Filter::Adaptive);
        // Writing to a Vec cannot fail and the buffer matches the header.
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(rgb).expect("PNG data matches the header");
    }
    out
}

/// A `StoreError` of `hoi4-artifacts` as the `ServiceError` it stands for.
pub(crate) fn store_error(error: StoreError) -> MapError {
    MapError::new(error.code, error.message, error.details.unwrap_or_else(|| json!({})))
}

fn reference_invalid() -> MapError {
    MapError::plain("MAP_WORLD_PREVIEW_REFERENCE_INVALID", "The reference image could not be safely rendered")
}

/// The reference picture decoded to 8-bit RGBA, refused above `RENDER_MAX_DECODED_PIXELS`.
fn decode_reference(bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), MapError> {
    let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| reference_invalid())?;
    let (width, height) = reader.into_dimensions().map_err(|_| reference_invalid())?;
    if u64::from(width) * u64::from(height) > RENDER_MAX_DECODED_PIXELS {
        return Err(reference_invalid());
    }
    let decoded =
        image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| reference_invalid())?.decode().map_err(|_| reference_invalid())?;
    Ok((decoded.width() as usize, decoded.height() as usize, decoded.to_rgba8().into_raw()))
}

fn lanczos3(x: f64) -> f64 {
    if x == 0.0 {
        return 1.0;
    }
    if x.abs() >= 3.0 {
        return 0.0;
    }
    let pi_x = std::f64::consts::PI * x;
    3.0 * pi_x.sin() * (pi_x / 3.0).sin() / (pi_x * pi_x)
}

/// Separable Lanczos3 resampling of straight-alpha RGBA through premultiplied floats, the kernel
/// widened by the shrink factor so a reduction averages its source pixels.
fn resample_lanczos3(source: &[u8], source_width: usize, source_height: usize, width: usize, height: usize) -> Vec<u8> {
    let premultiplied: Vec<f64> = source
        .chunks_exact(4)
        .flat_map(|pixel| {
            let alpha = f64::from(pixel[3]) / 255.0;
            [f64::from(pixel[0]) * alpha, f64::from(pixel[1]) * alpha, f64::from(pixel[2]) * alpha, f64::from(pixel[3])]
        })
        .collect();
    let weights = |from: usize, to: usize| -> Vec<(usize, Vec<f64>)> {
        let scale = from as f64 / to as f64;
        let stretch = scale.max(1.0);
        (0..to)
            .map(|index| {
                let center = (index as f64 + 0.5) * scale - 0.5;
                let first = ((center - 3.0 * stretch).ceil().max(0.0)) as usize;
                let last = ((center + 3.0 * stretch).floor().min(from as f64 - 1.0)) as usize;
                let mut taps: Vec<f64> = (first..=last.max(first)).map(|at| lanczos3((at as f64 - center) / stretch)).collect();
                let total: f64 = taps.iter().sum();
                if total != 0.0 {
                    taps.iter_mut().for_each(|tap| *tap /= total);
                }
                (first, taps)
            })
            .collect()
    };
    let (across, down) = (weights(source_width, width), weights(source_height, height));
    let mut horizontal = vec![0.0f64; width * source_height * 4];
    for y in 0..source_height {
        for (x, (first, taps)) in across.iter().enumerate() {
            for channel in 0..4 {
                let mut sum = 0.0;
                for (offset, tap) in taps.iter().enumerate() {
                    sum += tap * premultiplied[(y * source_width + (first + offset).min(source_width - 1)) * 4 + channel];
                }
                horizontal[(y * width + x) * 4 + channel] = sum;
            }
        }
    }
    let mut out = vec![0u8; width * height * 4];
    for (y, (first, taps)) in down.iter().enumerate() {
        for x in 0..width {
            let mut sum = [0.0f64; 4];
            for (offset, tap) in taps.iter().enumerate() {
                let row = (first + offset).min(source_height - 1);
                for (channel, total) in sum.iter_mut().enumerate() {
                    *total += tap * horizontal[(row * width + x) * 4 + channel];
                }
            }
            let alpha = sum[3].clamp(0.0, 255.0);
            for channel in 0..3 {
                let straight = if alpha > 0.0 { sum[channel] * 255.0 / alpha } else { 0.0 };
                out[(y * width + x) * 4 + channel] = straight.clamp(0.0, 255.0).round() as u8;
            }
            out[(y * width + x) * 4 + 3] = alpha.round() as u8;
        }
    }
    out
}

/// `sharp(bytes).resize(width, height, { fit: 'contain', background })`: the picture scaled to fit
/// inside the panel, centred, the rest the opaque background. Returns straight RGBA.
///
/// A picture of exactly the panel size is not resampled (libvips does not either), so it is
/// bit-identical. Other sizes use [`resample_lanczos3`]; libvips reduces by an integer shrink and a
/// fixed-point kernel pass, so a resized panel differs from the TypeScript server's by rounding.
fn resize_contain(rgba: &[u8], source_width: usize, source_height: usize, width: usize, height: usize, background: [u8; 3]) -> Vec<u8> {
    let factor = (source_width as f64 / width as f64).max(source_height as f64 / height as f64);
    let fitted_width = ((source_width as f64 / factor).round() as usize).clamp(1, width);
    let fitted_height = ((source_height as f64 / factor).round() as usize).clamp(1, height);
    let fitted: Vec<u8> = if (fitted_width, fitted_height) == (source_width, source_height) {
        rgba.to_vec()
    } else {
        resample_lanczos3(rgba, source_width, source_height, fitted_width, fitted_height)
    };
    let mut panel = Vec::with_capacity(width * height * 4);
    for _ in 0..width * height {
        panel.extend_from_slice(&[background[0], background[1], background[2], 255]);
    }
    let (left, top) = ((width - fitted_width) / 2, (height - fitted_height) / 2);
    for y in 0..fitted_height {
        let to = ((top + y) * width + left) * 4;
        panel[to..to + fitted_width * 4].copy_from_slice(&fitted[y * fitted_width * 4..(y + 1) * fitted_width * 4]);
    }
    panel
}

/// The `input` of `buildWorldPreviewArtifacts` without its budget and signal.
#[derive(Clone, Copy)]
pub struct WorldPreviewInput<'a> {
    pub index: &'a MapIndex,
    pub references: &'a [WorldPreviewReference],
    pub diagnostics: &'a [Diagnostic],
    /// The caller's `ArtifactProvenance` object.
    pub provenance: &'a Value,
}

fn colour_value(color: PreviewColor) -> Value {
    json!([color[0], color[1], color[2]])
}

fn merged(base: &Value, fields: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut map = base.as_object().cloned().unwrap_or_default();
    for (key, value) in fields {
        map.insert(key.to_string(), value);
    }
    map
}

/// `buildWorldPreviewArtifacts`: the reference/terrain/political comparison per reference, the
/// terrain and political panels and the JSON summary. Empty without a province raster.
pub fn build_world_preview_artifacts(input: &WorldPreviewInput, budget: &mut RenderBudget) -> Result<Vec<ArtifactWrite>, MapError> {
    let index = input.index;
    let Some(raster) = &index.raster else { return Ok(Vec::new()) };
    let (raster_width, raster_height) = (raster.width() as usize, raster.height() as usize);
    let scale = f64::min(1.0, f64::min(768.0 / raster_width as f64, 512.0 / raster_height as f64));
    let width = (js_round(raster_width as f64 * scale) as usize).max(1);
    let height = (js_round(raster_height as f64 * scale) as usize).max(1);
    let panel_width = width.max(128);
    budget.reserve(width as u64, height as u64, "world terrain preview").map_err(store_error)?;
    budget.reserve(width as u64, height as u64, "world political preview").map_err(store_error)?;
    let mut terrain = vec![0u8; width * height * 3];
    let mut political = vec![0u8; width * height * 3];
    let mut owner_by_province: HashMap<i64, String> = HashMap::new();
    for state in &index.states {
        for &province in &state.provinces {
            owner_by_province.insert(province, state.owner.clone().unwrap_or_else(|| "unowned".to_string()));
        }
    }
    let owners: HashSet<String> = owner_by_province.values().cloned().collect();
    let palette = preview_political_palette(index, &owners);
    let graphical = preview_graphical_terrain(index)?;
    let style_evidence: Vec<(&str, Value)> = vec![
        ("politicalColors", Value::Object(palette.colors.iter().map(|(tag, color)| (tag.clone(), colour_value(*color))).collect())),
        ("politicalColorSources", Value::Object(palette.sources.iter().map(|(tag, source)| (tag.clone(), json!(source))).collect())),
        ("politicalColorFallback", json!({ "algorithm": "stable-tag-sha256", "tags": palette.fallback_tags })),
        (
            "graphicalTerrain",
            json!({
                "bitmapAvailable": graphical.terrain.is_some(),
                "cityFootprintsAvailable": graphical.cities.is_some(),
                "sourceFiles": graphical.source_files,
                "permanentSnowIndices": graphical.snow_indices.iter().collect::<Vec<_>>(),
                "missingDefinitionsFallback": "generated-world vanilla terrain slots, then province definitions",
            }),
        ),
    ];
    let heights = HeightSampler::new(index);
    let province_at = |x: usize, y: usize| raster.id_at(y * raster_width + x);
    for y in 0..height {
        for x in 0..width {
            let source_x = (raster_width - 1).min((x as f64 / scale).floor() as usize);
            let source_y = (raster_height - 1).min((y as f64 / scale).floor() as usize);
            let province = province_at(source_x, source_y);
            let definition = index.definition(i64::from(province));
            let land = definition.is_some_and(|definition| definition.kind == "land");
            let graphical_index = graphical.terrain.as_ref().map(|image| image.palette_index_at(source_x as u32, source_y as u32));
            let graphical_type = graphical_index.and_then(|palette_index| graphical.types.get(&palette_index));
            let snow = graphical_index.is_some_and(|palette_index| graphical.snow_indices.contains(&palette_index));
            let city = land && graphical.cities.as_ref().is_some_and(|image| image.palette_index_at(source_x as u32, source_y as u32) == 15);
            let key: &str = if city {
                "urban"
            } else if snow && land {
                "snow"
            } else {
                graphical_type.map(String::as_str).or_else(|| definition.map(|definition| definition.terrain.as_str())).unwrap_or("ocean")
            };
            let owner = owner_by_province.get(&i64::from(province)).map_or("unowned", String::as_str);
            let political_color: [u8; 3] = if land { palette.colors.get(&owner.to_string()).copied().unwrap_or([120, 120, 120]) } else { ocean() };
            let shade = if land {
                let here = heights.at(source_x as f64, source_y as f64);
                let behind = heights.at(source_x.saturating_sub(2) as f64, source_y.saturating_sub(2) as f64);
                (1.0 + (here - behind) * 0.035).clamp(0.72, 1.2)
            } else {
                1.0
            };
            let at = (y * width + x) * 3;
            if let Some(color) = terrain_color(key) {
                for channel in 0..3 {
                    terrain[at + channel] = js_round(f64::min(255.0, f64::from(color[channel]) * shade)) as u8;
                }
            }
            political[at..at + 3].copy_from_slice(&political_color);
            let neighbor = if source_x > 0 { province_at(source_x - 1, source_y) } else { province };
            // `ownerByProvince.get(neighbor) !== owner`: an unlisted neighbour is `undefined`.
            if land && owner_by_province.get(&i64::from(neighbor)).map(String::as_str) != Some(owner) {
                political[at..at + 3].fill(37);
            }
        }
    }
    let terrain_png = encode_png_rgb(width as u32, height as u32, &terrain);
    let political_png = encode_png_rgb(width as u32, height as u32, &political);
    let mut writes: Vec<ArtifactWrite> = Vec::new();
    let references: Vec<Option<&WorldPreviewReference>> = if input.references.is_empty() { vec![None] } else { input.references.iter().map(Some).collect() };
    let provenance_base = input.provenance;
    let base_metadata = provenance_base.get("metadata").cloned().unwrap_or_else(|| json!({}));
    let evidence = |extra: Vec<(&str, Value)>| -> Value {
        let mut fields: Vec<(&str, Value)> = style_evidence.clone();
        fields.extend(extra);
        Value::Object(merged(&base_metadata, fields))
    };
    for (reference_index, reference) in references.iter().enumerate() {
        budget.reserve(panel_width as u64, height as u64, "world reference preview").map_err(store_error)?;
        let panel: Vec<u8> = match reference {
            None => {
                let mut solid = Vec::with_capacity(panel_width * height * 4);
                for _ in 0..panel_width * height {
                    solid.extend_from_slice(&[0x18, 0x21, 0x2a, 255]);
                }
                solid
            }
            Some(reference) => {
                let (source_width, source_height, rgba) = decode_reference(&reference.bytes)?;
                resize_contain(&rgba, source_width, source_height, panel_width, height, [0x18, 0x21, 0x2a])
            }
        };
        let (gap, header, footer) = (12usize, 32usize, 28usize);
        let combined_width = panel_width * 3 + gap * 4;
        let combined_height = height + header + footer;
        budget.reserve(combined_width as u64, combined_height as u64, "world side-by-side preview").map_err(store_error)?;
        let mut combined = Rgb::solid(combined_width, combined_height, [0x10, 0x18, 0x20]);
        combined.place_rgba(&panel, panel_width, height, gap, header);
        combined.place(&terrain, width, height, panel_width + gap * 2 + (panel_width - width) / 2, header);
        combined.place(&political, width, height, panel_width * 2 + gap * 3 + (panel_width - width) / 2, header);
        combined.labels(&[
            (if reference.is_none() { "GENERATED" } else { "REFERENCE" }, gap, 9),
            ("TERRAIN", panel_width + gap * 2, 9),
            ("POLITICAL", panel_width * 2 + gap * 3, 9),
            ("OFFLINE GENERATED PREVIEW", gap, header + height + 8),
        ]);
        let png = encode_png_rgb(combined_width as u32, combined_height as u32, &combined.data);
        let operation = reference.map_or(Value::Null, |reference| json!(reference.operation_id));
        let provenance = Value::Object(merged(
            provenance_base,
            vec![
                ("kind", json!("map-world-preview")),
                ("schemaVersion", json!("map-world-preview.v1")),
                ("renderProfile", json!({ "offline": true, "panels": ["reference", "terrain", "political"], "width": width, "height": height })),
                ("metadata", evidence(vec![("operationId", operation), ("binding", json!("content-addressed offline world comparison evidence"))])),
            ],
        ));
        writes.push(ArtifactWrite {
            name: if reference_index == 0 { "map-world-preview.png".to_string() } else { format!("map-world-preview-{}.png", reference_index + 1) },
            mime_type: "image/png".to_string(),
            content: png,
            provenance,
            description: Some("Offline side-by-side reference, generated terrain and political map; not an in-game screenshot".to_string()),
        });
    }
    let provenance = Value::Object(merged(
        provenance_base,
        vec![
            ("kind", json!("map-world-preview")),
            ("schemaVersion", json!("map-world-preview.v1")),
            ("metadata", evidence(vec![("binding", json!("content-addressed offline world comparison evidence"))])),
        ],
    ));
    let mut countries: Vec<&str> = index.states.iter().filter_map(|state| state.owner.as_deref()).collect::<HashSet<_>>().into_iter().collect();
    countries.sort_by(|left, right| compare_code_units(left, right));
    let mut summary = Map::new();
    summary.insert("schemaVersion".into(), json!(1));
    summary.insert("offlineRepresentation".into(), json!(true));
    summary.insert("width".into(), json!(raster_width));
    summary.insert("height".into(), json!(raster_height));
    summary.insert("previewWidth".into(), json!(width));
    summary.insert("previewHeight".into(), json!(height));
    summary.insert("panelOrder".into(), json!(["reference", "terrain", "political"]));
    summary.insert("terrainLegend".into(), Value::Object(TERRAIN_COLORS.iter().map(|(name, color)| ((*name).to_string(), json!(color))).collect()));
    for (key, value) in &style_evidence {
        summary.insert((*key).to_string(), value.clone());
    }
    summary.insert("provinces".into(), json!(index.definitions.iter().filter(|definition| definition.id > 0).count()));
    summary.insert("states".into(), json!(index.states.len()));
    summary.insert("regions".into(), json!(index.regions.len()));
    summary.insert("countries".into(), json!(countries));
    summary.insert("referenceCount".into(), json!(input.references.len()));
    let warnings: Vec<Value> = input
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Warning)
        .map(|d| json!({ "code": d.code, "message": d.message }))
        .collect();
    summary.insert("warnings".into(), Value::Array(warnings));
    writes.push(ArtifactWrite {
        name: "map-world-terrain.png".to_string(),
        mime_type: "image/png".to_string(),
        content: terrain_png,
        provenance: provenance.clone(),
        description: None,
    });
    writes.push(ArtifactWrite {
        name: "map-world-political.png".to_string(),
        mime_type: "image/png".to_string(),
        content: political_png,
        provenance: provenance.clone(),
        description: None,
    });
    writes.push(ArtifactWrite {
        name: "map-world-preview.json".to_string(),
        mime_type: "application/json".to_string(),
        content: format!("{}\n", canonical_json(&Value::Object(summary))).into_bytes(),
        provenance,
        description: None,
    });
    Ok(writes)
}
