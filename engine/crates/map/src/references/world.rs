//! Bounded, offline reference-image interpretation. These are visual heuristics, not OCR.
//!
//! Ported from `src/hoi4_agent_tools/map/reference-world.ts` (`extractReferenceWorld`,
//! `referenceWorldOptionsSchema`, `REFERENCE_TERRAIN` and every helper), packet at5-map-refs.
//!
//! What replaces `sharp` (libvips):
//!
//! - **Decoding.** The `image` crate decodes PNG, JPEG, WebP, TIFF, BMP and GIF. The TypeScript
//!   `decode` refuses other formats, animated pictures (`pages !== 1`), pictures over
//!   [`REFERENCE_IMAGE_PIXEL_LIMIT`] and bytes over [`REFERENCE_IMAGE_BYTE_LIMIT`]; so does this
//!   file (GIF frames are counted by the decoder, WebP animation by the VP8X flag and TIFF pages
//!   by walking the IFD chain). Alpha is flattened onto `#245b82` with rounding division by 255
//!   (`vips_flatten` of 8-bit data). ICC profiles are not applied (libvips `toColourspace('srgb')`
//!   would convert a tagged picture), and a CMYK JPEG that the `image` crate cannot decode is
//!   refused as `MAP_REFERENCE_IMAGE_BLOCKED`.
//! - **Nearest resize.** `sharp(...).extract(crop).resize(w, h, {kernel: nearest})` uses sharp's
//!   default fit `cover`: the crop is scaled by the smaller shrink factor and the excess is
//!   cropped centred (`(excess + 1) / 2`, sharp's `CalculateCrop`). Output pixel `x` samples the
//!   source pixel `floor((x + 0.5) * shrink)`, the pixel that holds the centre of the output
//!   pixel, clamped to the picture. libvips' nearest `reduce` and nearest `affine` both choose
//!   that pixel; an exact tie (a centre on a pixel edge) takes the later pixel here, where
//!   libvips float arithmetic can differ by one pixel.
//! - **Lanczos3 resize and PNG encode** ([`resize_rgb_lanczos3`], [`encode_png_rgb`]) serve the
//!   import images and the preview. See their comments.

#![allow(
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::manual_memcpy,
    clippy::unnecessary_cast,
    clippy::collapsible_if,
    clippy::collapsible_else_if,
    clippy::manual_clamp,
    clippy::neg_cmp_op_on_partial_ord,
    clippy::needless_lifetimes,
    clippy::field_reassign_with_default
)]

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;

use image::codecs::gif::GifDecoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{AnimationDecoder, ExtendedColorType, ImageEncoder, ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::MapError;

pub const REFERENCE_WORLD_PIXEL_LIMIT: usize = 13_238_272;
pub const REFERENCE_IMAGE_PIXEL_LIMIT: usize = 32_000_000;
pub const REFERENCE_IMAGE_BYTE_LIMIT: usize = 64 * 1024 * 1024;
/// sharp's default `limitInputPixels` (16383 x 16383), for pictures this module made itself.
pub const WORKING_IMAGE_PIXEL_LIMIT: usize = 268_402_689;

/// `REFERENCE_TERRAIN`: the terrain index of each biome the reference reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceTerrain {
    Plains,
    Forest,
    Desert,
    Mountain,
    Snow,
    Volcano,
    Hills,
    Marsh,
    Jungle,
}

impl ReferenceTerrain {
    pub const ALL: [ReferenceTerrain; 9] = [
        ReferenceTerrain::Plains,
        ReferenceTerrain::Forest,
        ReferenceTerrain::Desert,
        ReferenceTerrain::Mountain,
        ReferenceTerrain::Snow,
        ReferenceTerrain::Volcano,
        ReferenceTerrain::Hills,
        ReferenceTerrain::Marsh,
        ReferenceTerrain::Jungle,
    ];

    /// The `REFERENCE_TERRAIN[name]` value.
    pub fn index(self) -> u8 {
        self as u8
    }

    pub fn name(self) -> &'static str {
        REFERENCE_TERRAIN_NAMES[self as usize]
    }
}

/// `Object.keys(REFERENCE_TERRAIN)`, in index order.
pub const REFERENCE_TERRAIN_NAMES: [&str; 9] =
    ["plains", "forest", "desert", "mountain", "snow", "volcano", "hills", "marsh", "jungle"];

const TERRAIN_ELEVATION: [f64; 9] = [0.045, 0.055, 0.035, 0.44, 0.045, 0.35, 0.18, 0.025, 0.06];
const TERRAIN_MOISTURE: [f64; 9] = [0.45, 0.8, 0.06, 0.35, 0.25, 0.05, 0.4, 0.96, 0.92];

/// `impassable_mountain` is mountain land that no army may enter (ZR-28): it reads as mountain for
/// the terrain, colour, snow and relief, and is also marked in the raster's `impassable` mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceSemantic {
    Sea,
    Land,
    Lake,
    ImpassableMountain,
    Plains,
    Forest,
    Desert,
    Mountain,
    Snow,
    Volcano,
    Hills,
    Marsh,
    Jungle,
}

/// Internal class code of `impassable_mountain`, after the terrain codes.
const IMPASSABLE_CODE: u8 = 3 + 9;

impl ReferenceSemantic {
    /// The terrain a terrain-valued semantic names.
    pub fn terrain(self) -> Option<ReferenceTerrain> {
        Some(match self {
            ReferenceSemantic::Plains => ReferenceTerrain::Plains,
            ReferenceSemantic::Forest => ReferenceTerrain::Forest,
            ReferenceSemantic::Desert => ReferenceTerrain::Desert,
            ReferenceSemantic::Mountain => ReferenceTerrain::Mountain,
            ReferenceSemantic::Snow => ReferenceTerrain::Snow,
            ReferenceSemantic::Volcano => ReferenceTerrain::Volcano,
            ReferenceSemantic::Hills => ReferenceTerrain::Hills,
            ReferenceSemantic::Marsh => ReferenceTerrain::Marsh,
            ReferenceSemantic::Jungle => ReferenceTerrain::Jungle,
            _ => return None,
        })
    }

    /// `semanticCode`: 0 sea, 2 lake, 3 land, 12 impassable mountain, terrain index + 3.
    pub fn code(self) -> u8 {
        match self {
            ReferenceSemantic::Sea => 0,
            ReferenceSemantic::Lake => 2,
            ReferenceSemantic::Land => 3,
            ReferenceSemantic::ImpassableMountain => IMPASSABLE_CODE,
            other => other.terrain().map_or(3, |terrain| terrain.index() + 3),
        }
    }
}

fn terrain_code(terrain: ReferenceTerrain) -> u8 {
    terrain.index() + 3
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencePoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceBounds {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// `RgbColor` of `bmp.ts`, with the wire shape `{r, g, b}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencePaletteEntry {
    pub kind: ReferenceSemantic,
    pub color: RgbColor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceAnnotation {
    pub kind: ReferenceSemantic,
    pub polygon: Vec<ReferencePoint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceMode {
    Auto,
    Illustrated,
    Satellite,
    Sketch,
    Political,
    Grayscale,
}

impl ReferenceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ReferenceMode::Auto => "auto",
            ReferenceMode::Illustrated => "illustrated",
            ReferenceMode::Satellite => "satellite",
            ReferenceMode::Sketch => "sketch",
            ReferenceMode::Political => "political",
            ReferenceMode::Grayscale => "grayscale",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceFit {
    Contain,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteMatch {
    Nearest,
    Exact,
}

/// `ReferenceWorldOptions` without its byte layers (those are [`ReferenceWorldLayers`]). It is the
/// `referenceWorldOptionsSchema` of the TypeScript file: [`ReferenceWorldOptions::validate`] holds
/// its limits, and `serde` refuses unknown fields as the schema's `.strict()` does.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReferenceWorldOptions {
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub seed: i64,
    pub mode: Option<ReferenceMode>,
    /// Crop in decoded source pixels. Normalized annotations remain relative to the full source.
    pub crop: Option<ReferenceBounds>,
    pub ignore_masks: Option<Vec<Vec<ReferencePoint>>>,
    pub annotations: Option<Vec<ReferenceAnnotation>>,
    pub river_annotations: Option<Vec<Vec<ReferencePoint>>>,
    pub palette: Option<Vec<ReferencePaletteEntry>>,
    /// Lower values broaden pale water-texture cleanup; the coastline remains raster-based.
    pub coast_detail: Option<f64>,
    pub fit: Option<ReferenceFit>,
    /// `exact`: every pixel must equal a palette colour, and the palette classes are trusted as
    /// drawn (no text masking, texture cleanup, biome smoothing or political inference, and thin
    /// water stays water). Any other colour fails with `MAP_REFERENCE_PALETTE_UNKNOWN_COLOR`.
    pub palette_match: Option<PaletteMatch>,
}

/// The byte fields of `ReferenceWorldOptions`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReferenceWorldLayers<'a> {
    /// Frame-sized mask: 1 where no registered sheet covers the pixel; those pixels are open sea.
    pub uncovered: Option<&'a [u8]>,
    pub political_image: Option<&'a [u8]>,
    pub terrain_image: Option<&'a [u8]>,
    pub height_image: Option<&'a [u8]>,
}

fn options_invalid() -> MapError {
    MapError::plain("MAP_REFERENCE_OPTIONS_INVALID", "Reference image options are invalid")
}

fn unit_range(value: f64) -> bool {
    (0.0..=1.0).contains(&value)
}

fn points_valid(points: &[ReferencePoint], minimum: usize, maximum: usize) -> bool {
    points.len() >= minimum
        && points.len() <= maximum
        && points.iter().all(|point| unit_range(point.x) && unit_range(point.y))
}

impl ReferenceWorldOptions {
    /// `referenceWorldOptionsSchema.safeParse`: the same limits, one error for any breach.
    pub fn validate(&self) -> Result<(), MapError> {
        let ok = self.width.is_none_or(|v| (1..=8192).contains(&v))
            && self.height.is_none_or(|v| (1..=4096).contains(&v))
            && (0..=0xffff_ffff).contains(&self.seed)
            && self.crop.is_none_or(|c| c.width > 0 && c.height > 0)
            && self.ignore_masks.as_ref().is_none_or(|masks| {
                masks.len() <= 256 && masks.iter().all(|polygon| points_valid(polygon, 3, 2048))
            })
            && self.annotations.as_ref().is_none_or(|items| {
                items.len() <= 512 && items.iter().all(|item| points_valid(&item.polygon, 3, 2048))
            })
            && self.river_annotations.as_ref().is_none_or(|rivers| {
                rivers.len() <= 512 && rivers.iter().all(|path| points_valid(path, 2, 8192))
            })
            && self.palette.as_ref().is_none_or(|palette| palette.len() <= 128)
            && self.coast_detail.is_none_or(unit_range);
        if ok { Ok(()) } else { Err(options_invalid()) }
    }

    /// Parse and validate options given as JSON (the camelCase wire shape).
    pub fn from_json(value: &Value) -> Result<Self, MapError> {
        let options: ReferenceWorldOptions =
            serde_json::from_value(value.clone()).map_err(|_| options_invalid())?;
        options.validate()?;
        Ok(options)
    }
}

/// A decoded RGB picture, three bytes per pixel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawReferenceImage {
    pub data: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

/// The `Uint8Array | RawReferenceImage` argument of `extractReferenceWorld`.
#[derive(Clone, Copy, Debug)]
pub enum ReferenceImageInput<'a> {
    Encoded(&'a [u8]),
    Raw(&'a RawReferenceImage),
}

#[derive(Clone, Debug, PartialEq)]
pub struct InferredCountry {
    pub id: u16,
    pub name: String,
    pub color: RgbColor,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReferenceWorldRaster {
    pub width: usize,
    pub height: usize,
    pub source_width: usize,
    pub source_height: usize,
    /// Target-pixel rectangle occupied by the cropped reference; the rest is sea.
    pub reference_bounds: ReferenceBounds,
    /// 0 sea, 1 land, 2 lake.
    pub kind: Vec<u8>,
    pub terrain: Vec<u8>,
    pub elevation: Vec<f32>,
    pub moisture: Vec<f32>,
    /// Paths in target pixel coordinates, ordered deterministically.
    pub rivers: Vec<Vec<ReferencePoint>>,
    /// 0 water; inferred land countries are numbered from 1.
    pub country: Vec<u16>,
    pub inferred_countries: Vec<InferredCountry>,
    /// 1 where the picture paints `impassable_mountain`; absent when it paints none.
    pub impassable: Option<Vec<u8>>,
    pub diagnostics: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Arithmetic helpers
// ---------------------------------------------------------------------------------------------

/// `Math.round`: halves go up.
pub fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

// ---------------------------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------------------------

const BLOCKED: &str = "MAP_REFERENCE_IMAGE_BLOCKED";

fn cannot_decode() -> MapError {
    MapError::plain(BLOCKED, "Reference image cannot be decoded within the raster limits")
}

fn not_single_frame() -> MapError {
    MapError::plain(BLOCKED, "Use a single-frame local raster image")
}

fn webp_animated(bytes: &[u8]) -> bool {
    bytes.len() > 20
        && &bytes[0..4] == b"RIFF"
        && &bytes[8..12] == b"WEBP"
        && &bytes[12..16] == b"VP8X"
        && bytes[20] & 0x02 != 0
}

/// True when the TIFF's first image file directory links to a second one (`pages > 1`).
fn tiff_has_second_page(bytes: &[u8]) -> bool {
    fn read(bytes: &[u8]) -> Option<bool> {
        let little = match bytes.get(0..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let u16_at = |offset: usize| -> Option<usize> {
            let s = bytes.get(offset..offset + 2)?;
            Some(usize::from(if little { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) }))
        };
        let u32_at = |offset: usize| -> Option<usize> {
            let s = bytes.get(offset..offset + 4)?;
            let raw = [s[0], s[1], s[2], s[3]];
            let value = if little { u32::from_le_bytes(raw) } else { u32::from_be_bytes(raw) };
            Some(value as usize)
        };
        if u16_at(2)? != 42 {
            return None;
        }
        let first = u32_at(4)?;
        let entries = u16_at(first)?;
        let next = u32_at(first.checked_add(2)?.checked_add(entries.checked_mul(12)?)?)?;
        Some(next != 0)
    }
    read(bytes).unwrap_or(false)
}

fn single_frame(format: ImageFormat, bytes: &[u8]) -> bool {
    match format {
        ImageFormat::Gif => match GifDecoder::new(Cursor::new(bytes)) {
            Ok(decoder) => decoder.into_frames().take(2).count() <= 1,
            // The real decode below reports the broken picture.
            Err(_) => true,
        },
        ImageFormat::WebP => !webp_animated(bytes),
        ImageFormat::Tiff => !tiff_has_second_page(bytes),
        _ => true,
    }
}

/// Decode a picture the way the TypeScript `decode` does after its byte-length check: format and
/// frame checks, the decoded-pixel limit, alpha flattened onto `#245b82`, RGB bytes out.
pub fn decode_reference_image(bytes: &[u8]) -> Result<RawReferenceImage, MapError> {
    decode_reference_image_limited(bytes, REFERENCE_IMAGE_PIXEL_LIMIT)
}

/// [`decode_reference_image`] with another decoded-pixel ceiling: the frame-sized working
/// pictures the sheet registration decodes were read with sharp's own default ceiling
/// ([`WORKING_IMAGE_PIXEL_LIMIT`]), not the reference one.
pub fn decode_reference_image_limited(bytes: &[u8], pixel_limit: usize) -> Result<RawReferenceImage, MapError> {
    let guessed = ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|_| cannot_decode())?;
    let format = guessed.format().ok_or_else(cannot_decode)?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Tiff | ImageFormat::Bmp | ImageFormat::Gif
    ) {
        return Err(not_single_frame());
    }
    let (width, height) = guessed.into_dimensions().map_err(|_| cannot_decode())?;
    if (width as usize).saturating_mul(height as usize) > pixel_limit {
        return Err(cannot_decode());
    }
    if !single_frame(format, bytes) {
        return Err(not_single_frame());
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(768 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| cannot_decode())?;
    let (width, height) = (image.width() as usize, image.height() as usize);
    let data = if image.color().has_alpha() {
        // `flatten({ background: '#245b82' })`: rounding division by 255.
        const BACKGROUND: [u32; 3] = [0x24, 0x5b, 0x82];
        let rgba = image.to_rgba8().into_raw();
        let mut data = Vec::with_capacity(width * height * 3);
        for pixel in rgba.chunks_exact(4) {
            let alpha = u32::from(pixel[3]);
            for channel in 0..3 {
                let value = (u32::from(pixel[channel]) * alpha + BACKGROUND[channel] * (255 - alpha) + 127) / 255;
                data.push(value as u8);
            }
        }
        data
    } else {
        image.to_rgb8().into_raw()
    };
    Ok(RawReferenceImage { data, width, height })
}

fn decode<'a>(input: ReferenceImageInput<'a>) -> Result<Cow<'a, RawReferenceImage>, MapError> {
    match input {
        ReferenceImageInput::Raw(raw) => {
            if raw.width < 1
                || raw.height < 1
                || raw.width.saturating_mul(raw.height) > REFERENCE_IMAGE_PIXEL_LIMIT
                || raw.data.len() != raw.width * raw.height * 3
            {
                return Err(MapError::plain(BLOCKED, "Reference image exceeds the bounded decode limit"));
            }
            Ok(Cow::Borrowed(raw))
        }
        ReferenceImageInput::Encoded(bytes) => {
            if bytes.is_empty() || bytes.len() > REFERENCE_IMAGE_BYTE_LIMIT {
                return Err(MapError::plain(BLOCKED, "Reference image bytes exceed the bounded decode limit"));
            }
            Ok(Cow::Owned(decode_reference_image(bytes)?))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Resampling and encoding (the sharp replacements)
// ---------------------------------------------------------------------------------------------

/// `sharp(raw).extract(crop).resize(width, height, { kernel: nearest }).raw()` (fit `cover`).
pub fn resize_rgb_nearest_cover(
    source: &[u8],
    source_width: usize,
    source_height: usize,
    crop: ReferenceBounds,
    width: usize,
    height: usize,
) -> Vec<u8> {
    let horizontal = crop.width as f64 / width as f64;
    let vertical = crop.height as f64 / height as f64;
    // Cover: both axes use the smaller shrink; the larger result is cropped centred.
    let shrink = horizontal.min(vertical);
    let resized_width = (js_round(crop.width as f64 / shrink) as usize).max(width);
    let resized_height = (js_round(crop.height as f64 / shrink) as usize).max(height);
    let left = (resized_width - width).div_ceil(2);
    let top = (resized_height - height).div_ceil(2);
    let columns: Vec<usize> = (0..width)
        .map(|x| (((x + left) as f64 + 0.5) * shrink).floor().min(crop.width as f64 - 1.0) as usize + crop.x)
        .collect();
    let mut out = vec![0_u8; width * height * 3];
    for y in 0..height {
        let row = ((((y + top) as f64 + 0.5) * shrink).floor().min(crop.height as f64 - 1.0)) as usize + crop.y;
        let row_base = row.min(source_height - 1) * source_width;
        for x in 0..width {
            let from = (row_base + columns[x].min(source_width - 1)) * 3;
            let to = (y * width + x) * 3;
            out[to..to + 3].copy_from_slice(&source[from..from + 3]);
        }
    }
    out
}

fn lanczos3(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else if x.abs() >= 3.0 {
        0.0
    } else {
        let px = std::f64::consts::PI * x;
        3.0 * px.sin() * (px / 3.0).sin() / (px * px)
    }
}

/// Taps of every output coordinate along one axis: first source index and normalised weights.
fn lanczos_taps(source: usize, target: usize) -> Vec<(isize, Vec<f32>)> {
    let scale = source as f64 / target as f64;
    let filter_scale = scale.max(1.0);
    let support = 3.0 * filter_scale;
    (0..target)
        .map(|out| {
            let centre = (out as f64 + 0.5) * scale;
            let first = (centre - support).floor() as isize;
            let last = (centre + support).ceil() as isize;
            let mut weights: Vec<f64> =
                (first..=last).map(|i| lanczos3(((i as f64 + 0.5) - centre) / filter_scale)).collect();
            let sum: f64 = weights.iter().sum();
            if sum != 0.0 {
                for weight in &mut weights {
                    *weight /= sum;
                }
            }
            (first, weights.into_iter().map(|w| w as f32).collect())
        })
        .collect()
}

fn to_byte(value: f32) -> u8 {
    (value + 0.5).floor().clamp(0.0, 255.0) as u8
}

/// A separable Lanczos3 resize of RGB bytes, the kernel `sharp(...).resize()` uses by default.
/// libvips shrinks with a Lanczos3 `reduce` (support scaled by the shrink factor, edge pixels
/// repeated, 8-bit result between the horizontal and the vertical pass); this follows that
/// layout in floating point, so values can differ from libvips by one grey level where libvips
/// uses its fixed-point coefficients and an integer pre-shrink. An axis whose size is unchanged
/// is copied.
pub fn resize_rgb_lanczos3(source: &[u8], source_width: usize, source_height: usize, width: usize, height: usize) -> Vec<u8> {
    let horizontal: Vec<u8> = if width == source_width {
        source.to_vec()
    } else {
        let taps = lanczos_taps(source_width, width);
        let mut out = vec![0_u8; width * source_height * 3];
        for y in 0..source_height {
            let row = &source[y * source_width * 3..(y + 1) * source_width * 3];
            for (x, (first, weights)) in taps.iter().enumerate() {
                let mut sum = [0.0_f32; 3];
                for (offset, weight) in weights.iter().enumerate() {
                    let index = (*first + offset as isize).clamp(0, source_width as isize - 1) as usize * 3;
                    for channel in 0..3 {
                        sum[channel] += f32::from(row[index + channel]) * weight;
                    }
                }
                let target = (y * width + x) * 3;
                for channel in 0..3 {
                    out[target + channel] = to_byte(sum[channel]);
                }
            }
        }
        out
    };
    if height == source_height {
        return horizontal;
    }
    let taps = lanczos_taps(source_height, height);
    let mut out = vec![0_u8; width * height * 3];
    let stride = width * 3;
    for (y, (first, weights)) in taps.iter().enumerate() {
        let mut sums = vec![0.0_f32; stride];
        for (offset, weight) in weights.iter().enumerate() {
            let row = (*first + offset as isize).clamp(0, source_height as isize - 1) as usize;
            let line = &horizontal[row * stride..(row + 1) * stride];
            for (sum, &value) in sums.iter_mut().zip(line) {
                *sum += f32::from(value) * weight;
            }
        }
        for (index, sum) in sums.iter().enumerate() {
            out[y * stride + index] = to_byte(*sum);
        }
    }
    out
}

/// A PNG of RGB bytes (`sharp(raw).png(...)`): filter none, as sharp's default (no adaptive
/// filtering). `best` is `compressionLevel: 9`, otherwise the default level. The deflate stream
/// differs from libpng's, so the bytes are not equal to sharp's, but they decode to the same
/// pixels.
pub fn encode_png_rgb(data: &[u8], width: usize, height: usize, best: bool) -> Result<Vec<u8>, MapError> {
    let mut out = Vec::new();
    let compression = if best { CompressionType::Best } else { CompressionType::Default };
    PngEncoder::new_with_quality(&mut out, compression, FilterType::NoFilter)
        .write_image(data, width as u32, height as u32, ExtendedColorType::Rgb8)
        .map_err(|error| MapError::plain("MAP_REFERENCE_IMAGE_ENCODE_FAILED", format!("PNG encoding failed: {error}")))?;
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------------------------

/// The four neighbours of a pixel in the TypeScript visiting order: left, right, up, down.
fn neighbors4(pixel: usize, width: usize, height: usize) -> ([usize; 4], usize) {
    let mut out = [0_usize; 4];
    let mut count = 0;
    let x = pixel % width;
    if x > 0 {
        out[count] = pixel - 1;
        count += 1;
    }
    if x + 1 < width {
        out[count] = pixel + 1;
        count += 1;
    }
    if pixel >= width {
        out[count] = pixel - width;
        count += 1;
    }
    if pixel + width < width * height {
        out[count] = pixel + width;
        count += 1;
    }
    (out, count)
}

fn pixel_color(data: &[u8], pixel: usize) -> RgbColor {
    RgbColor { r: data[pixel * 3], g: data[pixel * 3 + 1], b: data[pixel * 3 + 2] }
}

fn distance(a: RgbColor, b: RgbColor) -> i64 {
    let (dr, dg, db) = (i64::from(a.r) - i64::from(b.r), i64::from(a.g) - i64::from(b.g), i64::from(a.b) - i64::from(b.b));
    dr * dr + dg * dg + db * db
}

fn classify(color: RgbColor, mode: ReferenceMode, palette: &[ReferencePaletteEntry]) -> u8 {
    if !palette.is_empty() {
        let mut best = &palette[0];
        let mut nearest = distance(color, best.color);
        for entry in palette {
            let score = distance(color, entry.color);
            if score < nearest {
                nearest = score;
                best = entry;
            }
        }
        return best.kind.code();
    }
    let (r, g, b) = (i32::from(color.r), i32::from(color.g), i32::from(color.b));
    let maximum = r.max(g).max(b);
    let minimum = r.min(g).min(b);
    if mode != ReferenceMode::Political && r > g + 25 && b > g + 25 && f64::from(r - g) > f64::from(b - g) * 0.42 {
        return terrain_code(ReferenceTerrain::Forest);
    }
    if b > r + 12 && b > g - 28 && b > 70 {
        return 0;
    }
    if mode == ReferenceMode::Political {
        return 3;
    }
    // Pencil illustrations often use black dead lands, purple woods and red volcanic terrain.
    if maximum < 38 || (r > 120 && f64::from(r) > f64::from(g) * 1.8 && f64::from(r) > f64::from(b) * 1.4) {
        return terrain_code(ReferenceTerrain::Volcano);
    }
    if minimum > 211 && maximum - minimum < 30 {
        return terrain_code(ReferenceTerrain::Snow);
    }
    if g > r + 12 && g > b + 7 {
        if g < 105 && mode == ReferenceMode::Satellite {
            return terrain_code(ReferenceTerrain::Jungle);
        }
        return terrain_code(if g < 170 || r < 105 { ReferenceTerrain::Forest } else { ReferenceTerrain::Plains });
    }
    if r > 158 && g > 120 && f64::from(b) < f64::from(g) * 0.83 {
        return terrain_code(ReferenceTerrain::Desert);
    }
    if maximum - minimum < 34 && maximum < 175 {
        return terrain_code(ReferenceTerrain::Mountain);
    }
    if r > b + 20 && g < 150 {
        return terrain_code(ReferenceTerrain::Hills);
    }
    3
}

const UNKNOWN_COLOR_LIMIT: usize = 16;
const UNKNOWN_COLOR_SAMPLES: usize = 5;

/// Classify by exact palette colour; report every other colour with counts and positions.
fn exact_codes(
    data: &[u8],
    width: usize,
    height: usize,
    palette: &[ReferencePaletteEntry],
    to_source: &dyn Fn(usize, usize) -> (usize, usize),
    uncovered: Option<&[u8]>,
) -> Result<Vec<u8>, MapError> {
    let mut known: HashMap<u32, u8> = HashMap::new();
    for entry in palette {
        let key = (u32::from(entry.color.r) << 16) | (u32::from(entry.color.g) << 8) | u32::from(entry.color.b);
        let code = entry.kind.code();
        if known.get(&key).is_some_and(|&existing| existing != code) {
            return Err(MapError::new(
                "MAP_REFERENCE_PALETTE_CONFLICT",
                "One palette colour is given two different kinds",
                json!({ "color": [entry.color.r, entry.color.g, entry.color.b] }),
            ));
        }
        known.insert(key, code);
    }
    let mut codes = vec![0_u8; width * height];
    let mut unknown: HashMap<u32, (usize, Vec<(usize, usize)>)> = HashMap::new();
    let mut unknown_pixels = 0_usize;
    for pixel in 0..codes.len() {
        // Pixels outside every registered sheet are open sea whatever colour stands there.
        if uncovered.is_some_and(|mask| mask[pixel] != 0) {
            continue;
        }
        let key = (u32::from(data[pixel * 3]) << 16) | (u32::from(data[pixel * 3 + 1]) << 8) | u32::from(data[pixel * 3 + 2]);
        if let Some(&code) = known.get(&key) {
            codes[pixel] = code;
            continue;
        }
        unknown_pixels += 1;
        let entry = unknown.entry(key).or_insert_with(|| (0, Vec::new()));
        entry.0 += 1;
        if entry.1.len() < UNKNOWN_COLOR_SAMPLES {
            entry.1.push(to_source(pixel % width, pixel / width));
        }
    }
    if unknown_pixels > 0 {
        let mut entries: Vec<(&u32, &(usize, Vec<(usize, usize)>))> = unknown.iter().collect();
        entries.sort_by(|(left_key, left), (right_key, right)| right.0.cmp(&left.0).then(left_key.cmp(right_key)));
        let colors: Vec<Value> = entries
            .iter()
            .take(UNKNOWN_COLOR_LIMIT)
            .map(|(key, (count, samples))| {
                json!({
                    "color": [**key >> 16, (**key >> 8) & 255, **key & 255],
                    "count": count,
                    "samples": samples.iter().map(|(x, y)| json!({ "x": x, "y": y })).collect::<Vec<_>>(),
                })
            })
            .collect();
        return Err(MapError::new(
            "MAP_REFERENCE_PALETTE_UNKNOWN_COLOR",
            format!(
                "{unknown_pixels} reference pixels in {} colours match no palette entry; add the colours to the palette or repaint them. Samples are source pixel coordinates.",
                unknown.len()
            ),
            json!({ "unknownPixels": unknown_pixels, "unknownColors": unknown.len(), "colors": colors }),
        ));
    }
    Ok(codes)
}

fn fill_unknown(codes: &mut [u8], width: usize, height: usize) -> Result<(), MapError> {
    if !codes.contains(&255) {
        return Ok(());
    }
    let mut queue = vec![0_u32; codes.len()];
    let mut head = 0;
    let mut tail = 0;
    for pixel in 0..codes.len() {
        if codes[pixel] != 255 {
            queue[tail] = pixel as u32;
            tail += 1;
        }
    }
    if tail == 0 {
        return Err(MapError::plain("MAP_REFERENCE_EMPTY", "Reference masks exclude every usable image pixel"));
    }
    while head < tail {
        let pixel = queue[head] as usize;
        head += 1;
        let (list, count) = neighbors4(pixel, width, height);
        for &next in &list[..count] {
            if codes[next] == 255 {
                codes[next] = codes[pixel];
                queue[tail] = next as u32;
                tail += 1;
            }
        }
    }
    Ok(())
}

/// Scanline rasterization bounds work to image rows and polygon edges.
fn polygon(codes: &mut [u8], width: usize, height: usize, points: &[ReferencePoint], value: u8) {
    let min_y = points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
    let max_y = points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
    let first_row = min_y.floor().max(0.0) as i64;
    let last_row = max_y.ceil().min(height as f64 - 1.0) as i64;
    let mut y = first_row;
    while y <= last_row {
        let centre = y as f64 + 0.5;
        let mut intersections: Vec<f64> = Vec::new();
        let mut previous = points.len() - 1;
        for index in 0..points.len() {
            let a = points[index];
            let b = points[previous];
            if (a.y > centre) != (b.y > centre) {
                intersections.push(a.x + ((centre - a.y) * (b.x - a.x)) / (b.y - a.y));
            }
            previous = index;
        }
        intersections.sort_by(|a, b| a.total_cmp(b));
        let mut index = 0;
        while index + 1 < intersections.len() {
            let first = (intersections[index] - 0.5).ceil().max(0.0) as i64;
            let last = ((intersections[index + 1] - 0.5).ceil() - 1.0).min(width as f64 - 1.0) as i64;
            if first <= last {
                let base = y as usize * width;
                codes[base + first as usize..base + last as usize + 1].fill(value);
            }
            index += 2;
        }
        y += 1;
    }
}

fn mode_for(data: &[u8]) -> ReferenceMode {
    let mut colorful = 0_usize;
    let mut ink = 0_usize;
    let mut white = 0_usize;
    let mut samples = 0_usize;
    let mut histogram: HashMap<u32, usize> = HashMap::new();
    let total = data.len() / 3;
    let stride = (total / 100_000).max(1);
    let mut pixel = 0;
    while pixel < total {
        let color = pixel_color(data, pixel);
        let (r, g, b) = (u32::from(color.r), u32::from(color.g), u32::from(color.b));
        let maximum = r.max(g).max(b);
        let minimum = r.min(g).min(b);
        if maximum - minimum > 35 {
            colorful += 1;
        }
        if maximum < 80 {
            ink += 1;
        }
        if minimum > 225 {
            white += 1;
        }
        let key = ((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4);
        *histogram.entry(key).or_insert(0) += 1;
        samples += 1;
        pixel += stride;
    }
    let samples_f = samples as f64;
    if (colorful as f64) / samples_f < 0.04 {
        return if (white as f64) / samples_f > 0.65 && (ink as f64) / samples_f < 0.25 {
            ReferenceMode::Sketch
        } else {
            ReferenceMode::Grayscale
        };
    }
    let mut counts: Vec<usize> = histogram.values().copied().collect();
    counts.sort_by(|a, b| b.cmp(a));
    let largest: usize = counts.iter().take(8).sum();
    // Flat maps are the only source from which political colors can be inferred by default.
    if (largest as f64) / samples_f > 0.83 && histogram.len() > 2 {
        ReferenceMode::Political
    } else {
        ReferenceMode::Illustrated
    }
}

fn grayscale_codes(data: &[u8], width: usize, height: usize, mode: ReferenceMode) -> Vec<u8> {
    let count = width * height;
    let mut codes = vec![0_u8; count];
    if mode == ReferenceMode::Sketch {
        let mut open: Vec<u8> = (0..count).map(|pixel| u8::from(data[pixel * 3] > 115)).collect();
        let mut queue = vec![0_u32; count];
        let mut head = 0;
        let mut tail = 0;
        fn add(pixel: usize, open: &mut [u8], queue: &mut [u32], tail: &mut usize) {
            if open[pixel] == 1 {
                open[pixel] = 2;
                queue[*tail] = pixel as u32;
                *tail += 1;
            }
        }
        for x in 0..width {
            add(x, &mut open, &mut queue, &mut tail);
            add((height - 1) * width + x, &mut open, &mut queue, &mut tail);
        }
        for y in 0..height {
            add(y * width, &mut open, &mut queue, &mut tail);
            add(y * width + width - 1, &mut open, &mut queue, &mut tail);
        }
        while head < tail {
            let pixel = queue[head] as usize;
            head += 1;
            let (list, n) = neighbors4(pixel, width, height);
            for &next in &list[..n] {
                add(next, &mut open, &mut queue, &mut tail);
            }
        }
        for pixel in 0..count {
            codes[pixel] = if open[pixel] == 2 { 0 } else { 3 };
        }
        return codes;
    }
    let mut border = 0.0_f64;
    let mut border_count = 0.0_f64;
    let mut minimum = 255.0_f64;
    let mut maximum = 0.0_f64;
    for pixel in 0..count {
        let value = f64::from(data[pixel * 3]);
        minimum = minimum.min(value);
        maximum = maximum.max(value);
        let x = pixel % width;
        let y = pixel / width;
        if x == 0 || y == 0 || x == width - 1 || y == height - 1 {
            border += value;
            border_count += 1.0;
        }
    }
    let background = border / border_count;
    let threshold = f64::max(18.0, (maximum - minimum) * 0.18);
    for pixel in 0..count {
        codes[pixel] = if (f64::from(data[pixel * 3]) - background).abs() < threshold { 0 } else { 3 };
    }
    codes
}

fn lattice_noise(seed: i32, x: i32, y: i32) -> f64 {
    let mut hash = (x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263) ^ seed).wrapping_mul(0x45d9f3b);
    hash = (hash ^ ((hash as u32) >> 16) as i32).wrapping_mul(0x45d9f3b);
    f64::from((hash ^ ((hash as u32) >> 16) as i32) as u32) / 4_294_967_295.0
}

fn coherent_noise(seed: i32, x: usize, y: usize, scale: f64) -> f64 {
    let px = x as f64 / scale;
    let py = y as f64 / scale;
    let left = px.floor();
    let top = py.floor();
    let fx = px - left;
    let fy = py - top;
    let tx = fx * fx * (3.0 - 2.0 * fx);
    let ty = fy * fy * (3.0 - 2.0 * fy);
    let (left, top) = (left as i32, top as i32);
    let a = lattice_noise(seed, left, top);
    let b = lattice_noise(seed, left + 1, top);
    let c = lattice_noise(seed, left, top + 1);
    let d = lattice_noise(seed, left + 1, top + 1);
    a + (b - a) * tx + (c - a) * ty + (a - b - c + d) * tx * ty
}

// ---------------------------------------------------------------------------------------------
// extractReferenceWorld
// ---------------------------------------------------------------------------------------------

/// The returned mask remains a raster; coastlines never go through lossy polygon tracing.
pub fn extract_reference_world(
    image: ReferenceImageInput<'_>,
    input: &ReferenceWorldOptions,
    layers: &ReferenceWorldLayers<'_>,
) -> Result<ReferenceWorldRaster, MapError> {
    input.validate()?;
    let decoded = decode(image)?;
    let source: &RawReferenceImage = decoded.as_ref();
    let crop = input.crop.unwrap_or(ReferenceBounds { x: 0, y: 0, width: source.width, height: source.height });
    if crop.x + crop.width > source.width || crop.y + crop.height > source.height {
        return Err(MapError::plain("MAP_REFERENCE_CROP_INVALID", "Reference crop lies outside the image"));
    }
    let width = input.width.unwrap_or(5632) as usize;
    let height = input.height.unwrap_or(2048) as usize;
    if width * height > REFERENCE_WORLD_PIXEL_LIMIT {
        return Err(MapError::plain("MAP_REFERENCE_PIXELS_BLOCKED", "Reference output exceeds the pixel budget"));
    }
    let exact = input.palette_match == Some(PaletteMatch::Exact);
    let palette: &[ReferencePaletteEntry] = input.palette.as_deref().unwrap_or(&[]);
    if exact && palette.is_empty() {
        return Err(MapError::plain(
            "MAP_REFERENCE_PALETTE_REQUIRED",
            "Exact palette matching needs a palette that lists every colour of the picture",
        ));
    }
    let stretch = input.fit == Some(ReferenceFit::Stretch);
    let scale = if stretch { 1.0 } else { f64::min(width as f64 / crop.width as f64, height as f64 / crop.height as f64) };
    let bounds = if stretch {
        ReferenceBounds { x: 0, y: 0, width, height }
    } else {
        let scaled_width = js_round(crop.width as f64 * scale);
        let scaled_height = js_round(crop.height as f64 * scale);
        ReferenceBounds {
            x: ((width as f64 - scaled_width) / 2.0).floor().max(0.0) as usize,
            y: ((height as f64 - scaled_height) / 2.0).floor().max(0.0) as usize,
            width: scaled_width.max(1.0) as usize,
            height: scaled_height.max(1.0) as usize,
        }
    };
    let resized = resize_rgb_nearest_cover(&source.data, source.width, source.height, crop, bounds.width, bounds.height);
    let mode = if exact {
        ReferenceMode::Political
    } else {
        match input.mode {
            None | Some(ReferenceMode::Auto) => mode_for(&resized),
            Some(mode) => mode,
        }
    };
    let mut diagnostics: Vec<String> = vec![if exact {
        "Reference interpretation matches every pixel to the exact palette; no visual heuristics are applied.".to_string()
    } else {
        format!(
            "Reference interpretation uses {} visual heuristics; illustrated labels and ambiguous biomes may need semantic overrides.",
            mode.as_str()
        )
    }];
    let mut codes = vec![0_u8; width * height];
    // Unknown-colour samples name the source pixel, so the picture can be repainted there.
    let to_source = |x: usize, y: usize| -> (usize, usize) {
        (
            (source.width - 1).min(crop.x + ((2 * x + 1) * crop.width) / (2 * bounds.width)),
            (source.height - 1).min(crop.y + ((2 * y + 1) * crop.height) / (2 * bounds.height)),
        )
    };
    let local_codes: Option<Vec<u8>> = if exact {
        let covered = layers.uncovered.filter(|mask| mask.len() == bounds.width * bounds.height);
        Some(exact_codes(&resized, bounds.width, bounds.height, palette, &to_source, covered)?)
    } else if mode == ReferenceMode::Sketch || mode == ReferenceMode::Grayscale {
        Some(grayscale_codes(&resized, bounds.width, bounds.height, mode))
    } else {
        None
    };
    for y in 0..bounds.height {
        for x in 0..bounds.width {
            let local = y * bounds.width + x;
            let target = (y + bounds.y) * width + x + bounds.x;
            codes[target] = match &local_codes {
                Some(local_codes) => local_codes[local],
                None => classify(pixel_color(&resized, local), mode, palette),
            };
        }
    }
    drop(local_codes);
    if !exact && (mode == ReferenceMode::Illustrated || mode == ReferenceMode::Satellite) {
        clean_water_texture(&mut codes, &resized, width, bounds, input.coast_detail.unwrap_or(1.0), &mut diagnostics);
    }
    if !exact && mode != ReferenceMode::Sketch && mode != ReferenceMode::Grayscale {
        mask_ocean_text(&mut codes, &resized, width, bounds, &mut diagnostics);
    }
    let transform = |point: &ReferencePoint| -> ReferencePoint {
        ReferencePoint {
            x: bounds.x as f64 + ((point.x * source.width as f64 - crop.x as f64) / crop.width as f64) * bounds.width as f64,
            y: bounds.y as f64 + ((point.y * source.height as f64 - crop.y as f64) / crop.height as f64) * bounds.height as f64,
        }
    };
    let ignore_masks: &[Vec<ReferencePoint>] = input.ignore_masks.as_deref().unwrap_or(&[]);
    let annotations: &[ReferenceAnnotation] = input.annotations.as_deref().unwrap_or(&[]);
    let polygon_edges: usize = ignore_masks.iter().map(Vec::len).sum::<usize>()
        + annotations.iter().map(|annotation| annotation.polygon.len()).sum::<usize>();
    if polygon_edges * height > 50_000_000 {
        return Err(MapError::plain(
            "MAP_REFERENCE_MASK_WORK_BLOCKED",
            "Reference polygon controls exceed the bounded scanline work budget",
        ));
    }
    for mask in ignore_masks {
        let points: Vec<ReferencePoint> = mask.iter().map(&transform).collect();
        polygon(&mut codes, width, height, &points, 255);
    }
    let uncovered = layers.uncovered;
    if let Some(mask) = uncovered {
        if mask.len() != codes.len() {
            return Err(MapError::plain("MAP_REFERENCE_OPTIONS_INVALID", "The uncovered mask must have the frame size"));
        }
    }
    // Open sea outside every sheet is decided, not inferred: no mask fill, cleanup or smoothing moves it.
    if let Some(mask) = uncovered {
        for pixel in 0..codes.len() {
            if mask[pixel] != 0 {
                codes[pixel] = 0;
            }
        }
    }
    fill_unknown(&mut codes, width, height)?;
    let mut protected_features: Option<Vec<u8>> =
        if !annotations.is_empty() || uncovered.is_some() { Some(vec![0_u8; codes.len()]) } else { None };
    if let (Some(protected), Some(mask)) = (protected_features.as_mut(), uncovered) {
        for pixel in 0..codes.len() {
            if mask[pixel] != 0 {
                protected[pixel] = 1;
            }
        }
    }
    for annotation in annotations {
        let points: Vec<ReferencePoint> = annotation.polygon.iter().map(&transform).collect();
        polygon(&mut codes, width, height, &points, annotation.kind.code());
        if let Some(protected) = protected_features.as_mut() {
            polygon(protected, width, height, &points, 1);
        }
    }
    let mut kind = vec![0_u8; codes.len()];
    let mut terrain = vec![0_u8; codes.len()];
    let mut impassable: Option<Vec<u8>> = None;
    for pixel in 0..codes.len() {
        let code = codes[pixel];
        kind[pixel] = if code < 3 { code } else { 1 };
        if code == IMPASSABLE_CODE {
            terrain[pixel] = ReferenceTerrain::Mountain.index();
            impassable.get_or_insert_with(|| vec![0_u8; codes.len()])[pixel] = 1;
        } else {
            terrain[pixel] = if code < 3 { 0 } else { code - 3 };
        }
    }
    let river_annotations: &[Vec<ReferencePoint>] = input.river_annotations.as_deref().unwrap_or(&[]);
    let river_points: usize = river_annotations.iter().map(Vec::len).sum();
    if river_points > 131_072 {
        return Err(MapError::plain("MAP_REFERENCE_RIVER_COMPLEXITY", "Annotated rivers exceed the bounded point budget"));
    }
    let mut rivers: Vec<Vec<ReferencePoint>> = Vec::new();
    for points in river_annotations {
        let local: Vec<ReferencePoint> = points
            .iter()
            .map(&transform)
            .map(|point| ReferencePoint { x: point.x - bounds.x as f64, y: point.y - bounds.y as f64 })
            .collect();
        for path in clip_river(&local, bounds.width, bounds.height) {
            rivers.push(
                path.iter()
                    .map(|point| ReferencePoint { x: point.x + bounds.x as f64, y: point.y + bounds.y as f64 })
                    .collect(),
            );
        }
    }
    trace_coastal_rivers(&mut kind, width, height, &mut rivers, &mut diagnostics)?;
    normalize_water(&mut kind, width, height, &mut rivers, &mut diagnostics, !exact)?;
    clean_small_components(&mut kind, width, height, protected_features.as_deref(), &mut diagnostics);
    repair_corners(&mut kind, width, height, &mut diagnostics);
    // Corner repairs can detach an inlet from the ocean. Recheck sea fragments as well as
    // islands/lakes, otherwise a harmless subpixel correction becomes a one-pixel province.
    for _pass in 0..4 {
        if clean_small_components(&mut kind, width, height, protected_features.as_deref(), &mut diagnostics) == 0 {
            break;
        }
        repair_corners(&mut kind, width, height, &mut diagnostics);
    }
    if !exact && mode == ReferenceMode::Illustrated {
        smooth_illustrated_terrain(&mut terrain, &kind, width, height, protected_features.as_deref(), &mut diagnostics);
    }
    let mut elevation = vec![0_f32; codes.len()];
    let mut moisture = vec![0_f32; codes.len()];
    for pixel in 0..codes.len() {
        elevation[pixel] = (if kind[pixel] == 1 {
            TERRAIN_ELEVATION[usize::from(terrain[pixel])]
        } else if kind[pixel] == 2 {
            -0.02
        } else {
            -0.15
        }) as f32;
        moisture[pixel] = (if kind[pixel] == 1 { TERRAIN_MOISTURE[usize::from(terrain[pixel])] } else { 1.0 }) as f32;
    }
    let pixel_count = kind.len();
    let mut result = ReferenceWorldRaster {
        width,
        height,
        source_width: source.width,
        source_height: source.height,
        reference_bounds: bounds,
        kind,
        terrain,
        elevation,
        moisture,
        rivers,
        country: vec![0_u16; pixel_count],
        inferred_countries: Vec::new(),
        impassable,
        diagnostics,
    };
    if !exact {
        infer_countries(&mut result, &resized, mode);
    }
    apply_layers(&mut result, layers, palette, crop)?;
    normalize_elevation(&mut result, input.seed as i32, layers.height_image.is_some());
    Ok(result)
}

/// Remove isolated pencil/paper biome noise without changing any land/water cell or reviewed mask.
fn smooth_illustrated_terrain(
    terrain: &mut [u8],
    kind: &[u8],
    width: usize,
    height: usize,
    protected_features: Option<&[u8]>,
    diagnostics: &mut Vec<String>,
) {
    let mut votes = [0_u8; 9];
    let mut changed = 0_usize;
    for _pass in 0..2 {
        let before = terrain.to_vec();
        for y in 1..height.saturating_sub(1) {
            for x in 1..width.saturating_sub(1) {
                let p = y * width + x;
                if kind[p] != 1 || protected_features.is_some_and(|protected| protected[p] != 0) {
                    continue;
                }
                votes.fill(0);
                for dy in 0..3_usize {
                    for dx in 0..3_usize {
                        let q = (p + dy * width + dx) - width - 1;
                        if kind[q] == 1 {
                            votes[usize::from(before[q])] += 1;
                        }
                    }
                }
                for candidate in 0..votes.len() {
                    if votes[candidate] >= 6 && candidate != usize::from(before[p]) {
                        terrain[p] = candidate as u8;
                        changed += 1;
                        break;
                    }
                }
            }
        }
    }
    if changed > 0 {
        diagnostics.push(format!(
            "Smoothed {changed} isolated illustrated biome samples; coastlines and explicit semantic masks were preserved."
        ));
    }
}

/// Discard unannotated speckles smaller than a playable province at the target resolution.
fn clean_small_components(
    kind: &mut [u8],
    width: usize,
    height: usize,
    protected_features: Option<&[u8]>,
    diagnostics: &mut Vec<String>,
) -> usize {
    let short = width.min(height) as f64;
    let minimum = f64::max(1.0, js_round(32.0 * (short / 2048.0).powi(2))) as usize;
    if minimum <= 1 {
        return 0;
    }
    let mut visited = vec![0_u8; kind.len()];
    let mut queue = vec![0_u32; kind.len()];
    let mut islands = 0_usize;
    let mut lakes = 0_usize;
    let mut changed = 0_usize;
    for start in 0..kind.len() {
        let value = kind[start];
        if visited[start] != 0 {
            continue;
        }
        let mut head = 0;
        let mut tail = 0;
        let mut protected_component = false;
        queue[tail] = start as u32;
        tail += 1;
        visited[start] = 1;
        while head < tail {
            let pixel = queue[head] as usize;
            head += 1;
            if protected_features.is_some_and(|protected| protected[pixel] != 0) {
                protected_component = true;
            }
            let (list, count) = neighbors4(pixel, width, height);
            for &next in &list[..count] {
                if kind[next] == value && visited[next] == 0 {
                    visited[next] = 1;
                    queue[tail] = next as u32;
                    tail += 1;
                }
            }
        }
        if tail >= minimum || protected_component {
            continue;
        }
        let mut boundary = [0_usize; 3];
        for index in 0..tail {
            let (list, count) = neighbors4(queue[index] as usize, width, height);
            for &next in &list[..count] {
                if kind[next] != value {
                    boundary[usize::from(kind[next])] += 1;
                }
            }
        }
        let largest = boundary.iter().copied().max().unwrap_or(0);
        let replacement = boundary.iter().position(|&count| count == largest).unwrap_or(0) as u8;
        for index in 0..tail {
            kind[queue[index] as usize] = replacement;
        }
        changed += tail;
        if value == 1 {
            islands += 1;
        } else {
            lakes += 1;
        }
    }
    if changed > 0 {
        diagnostics.push(format!(
            "Removed {islands} unannotated land speckles and filled {lakes} enclosed water speckles below {minimum} target pixels ({changed} pixels total); explicit semantic features are retained."
        ));
    }
    changed
}

struct TextCandidate {
    pixels: Vec<u32>,
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
}

/// Conservative lettering heuristic: aligned hollow dark components surrounded by ocean.
fn mask_ocean_text(codes: &mut [u8], data: &[u8], width: usize, bounds: ReferenceBounds, diagnostics: &mut Vec<String>) {
    let total = bounds.width * bounds.height;
    let mut visited = vec![0_u8; total];
    let mut queue = vec![0_u32; total];
    let mut candidates: Vec<TextCandidate> = Vec::new();
    let dark = |pixel: usize| -> bool {
        let (r, g, b) = (i32::from(data[pixel * 3]), i32::from(data[pixel * 3 + 1]), i32::from(data[pixel * 3 + 2]));
        let maximum = r.max(g).max(b);
        maximum < 85 || (maximum < 150 && maximum - r.min(g).min(b) < 35)
    };
    for start in 0..total {
        if visited[start] != 0 || !dark(start) {
            continue;
        }
        let mut head = 0;
        let mut tail = 0;
        queue[tail] = start as u32;
        tail += 1;
        visited[start] = 1;
        let mut min_x = bounds.width;
        let mut min_y = bounds.height;
        let mut max_x = 0_usize;
        let mut max_y = 0_usize;
        while head < tail {
            let pixel = queue[head] as usize;
            head += 1;
            let x = pixel % bounds.width;
            let y = pixel / bounds.width;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            let (list, count) = neighbors4(pixel, bounds.width, bounds.height);
            for &next in &list[..count] {
                if visited[next] == 0 && dark(next) {
                    visited[next] = 1;
                    queue[tail] = next as u32;
                    tail += 1;
                }
            }
        }
        let height = max_y - min_y + 1;
        let box_area = (max_x - min_x + 1) * height;
        if tail < 5
            || (tail as f64) > f64::max(256.0, total as f64 * 0.005)
            || (tail as f64) / (box_area as f64) > 0.72
            || height < 4
        {
            continue;
        }
        let padding = ((js_round(height as f64 / 5.0)) as i64).max(1);
        let mut sea = 0_usize;
        let mut samples = 0_usize;
        let step = ((height / 8) as i64).max(1);
        let mut y = (min_y as i64 - padding).max(0);
        let y_end = (bounds.height as i64 - 1).min(max_y as i64 + padding);
        while y <= y_end {
            for x in [min_x as i64 - padding, max_x as i64 + padding] {
                if x < 0 || x >= bounds.width as i64 {
                    continue;
                }
                samples += 1;
                if codes[(y as usize + bounds.y) * width + x as usize + bounds.x] == 0 {
                    sea += 1;
                }
            }
            y += step;
        }
        if samples > 0 && (sea as f64) / (samples as f64) >= 0.9 {
            candidates.push(TextCandidate { pixels: queue[..tail].to_vec(), min_x, min_y, max_x, max_y });
        }
        if candidates.len() > 1024 {
            break;
        }
    }
    let mut removed = 0_usize;
    let mut to_mask: Vec<usize> = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let height = (candidate.max_y - candidate.min_y + 1) as f64;
        let center = (candidate.min_y + candidate.max_y) as f64 / 2.0;
        let aligned = candidates
            .iter()
            .filter(|other| {
                let other_height = (other.max_y - other.min_y + 1) as f64;
                let gap = f64::max(
                    0.0,
                    f64::max(candidate.min_x as f64 - other.max_x as f64, other.min_x as f64 - candidate.max_x as f64),
                );
                ((other.min_y + other.max_y) as f64 / 2.0 - center).abs() <= height * 0.3
                    && other_height >= height * 0.6
                    && other_height <= height * 1.6
                    && gap <= height * 4.0
            })
            .count();
        if aligned < 3 {
            continue;
        }
        to_mask.push(index);
        removed += 1;
    }
    for index in to_mask {
        for &pixel in &candidates[index].pixels {
            let pixel = pixel as usize;
            codes[(pixel / bounds.width + bounds.y) * width + (pixel % bounds.width) + bounds.x] = 255;
        }
    }
    if removed > 0 {
        diagnostics.push(format!(
            "Masked {removed} aligned dark lettering-like components surrounded by ocean; isolated dark islands are retained."
        ));
    }
}

/// Smooth inferred relief at world scale, then join each shoreline at the land/sea thresholds.
fn normalize_elevation(result: &mut ReferenceWorldRaster, seed: i32, explicit: bool) {
    let width = result.width;
    let height = result.height;
    let short_side = width.min(height) as f64;
    if !explicit {
        let scale = f64::max(16.0, short_side / 6.0);
        for y in 0..height {
            for x in 0..width {
                let pixel = y * width + x;
                if result.kind[pixel] != 1 {
                    continue;
                }
                let noise = coherent_noise(seed, x, y, scale);
                let base = TERRAIN_ELEVATION[usize::from(result.terrain[pixel])];
                result.elevation[pixel] = (base * (0.82 + noise * 0.18) + noise * 0.009) as f32;
            }
        }
        let mut temporary = vec![0_f32; result.elevation.len()];
        let radius = f64::max(2.0, js_round(short_side / 180.0)) as usize;
        for _pass in 0..3 {
            blur_elevation(&result.elevation, &mut temporary, &result.kind, width, height, radius, false);
            blur_elevation(&temporary, &mut result.elevation, &result.kind, width, height, radius, true);
        }
    }
    let count = result.kind.len();
    let mut distance_to_coast = vec![65535_u16; count];
    let mut queue = vec![0_u32; count];
    let mut head = 0;
    let mut tail = 0;
    let kind = &result.kind;
    for pixel in 0..count {
        let land = kind[pixel] == 1;
        let x = pixel % width;
        let coastal = (x > 0 && (kind[pixel - 1] == 1) != land)
            || (x + 1 < width && (kind[pixel + 1] == 1) != land)
            || (pixel >= width && (kind[pixel - width] == 1) != land)
            || (pixel + width < count && (kind[pixel + width] == 1) != land);
        if coastal {
            distance_to_coast[pixel] = 0;
            queue[tail] = pixel as u32;
            tail += 1;
        }
    }
    while head < tail {
        let pixel = queue[head] as usize;
        head += 1;
        let land = kind[pixel] == 1;
        let (list, n) = neighbors4(pixel, width, height);
        for &next in &list[..n] {
            if distance_to_coast[next] == 65535 && (kind[next] == 1) == land {
                distance_to_coast[next] = distance_to_coast[pixel] + 1;
                queue[tail] = next as u32;
                tail += 1;
            }
        }
    }
    let ramp_width = f64::max(4.0, js_round(short_side / 120.0));
    let mut normalized = 0_usize;
    for pixel in 0..count {
        let t = f64::min(1.0, f64::from(distance_to_coast[pixel]) / ramp_width);
        let factor = t * t * (3.0 - 2.0 * t);
        if result.kind[pixel] == 1 {
            if explicit && factor < 1.0 && result.elevation[pixel] != 0.0 {
                normalized += 1;
            }
            result.elevation[pixel] = (f64::from(result.elevation[pixel]).clamp(0.0, 1.0) * factor) as f32;
        } else if result.kind[pixel] == 0 {
            result.elevation[pixel] = (-0.15 * factor) as f32;
        } else {
            // Explicit lakes retain their fixed below-land surface rather than becoming relief noise.
            result.elevation[pixel] = -0.02;
        }
    }
    if explicit && normalized > 0 {
        result.diagnostics.push(format!(
            "Normalized {normalized} explicit height-layer shoreline pixels through a {ramp_width}-pixel coastal ramp; interior heights are preserved."
        ));
    }
}

/// Sliding-window, land-only separable blur: water cannot darken adjacent terrestrial relief.
fn blur_elevation(
    source: &[f32],
    target: &mut [f32],
    kind: &[u8],
    width: usize,
    height: usize,
    radius: usize,
    vertical: bool,
) {
    let lines = if vertical { width } else { height };
    let length = if vertical { height } else { width };
    let stride = if vertical { width } else { 1 };
    for line in 0..lines {
        let start = if vertical { line } else { line * width };
        let mut sum = 0.0_f64;
        let mut count = 0_i64;
        for coordinate in 0..=radius.min(length - 1) {
            let pixel = start + coordinate * stride;
            if kind[pixel] == 1 {
                sum += f64::from(source[pixel]);
                count += 1;
            }
        }
        for coordinate in 0..length {
            let pixel = start + coordinate * stride;
            target[pixel] = if kind[pixel] == 1 && count > 0 { (sum / count as f64) as f32 } else { source[pixel] };
            if coordinate >= radius {
                let previous = start + (coordinate - radius) * stride;
                if kind[previous] == 1 {
                    sum -= f64::from(source[previous]);
                    count -= 1;
                }
            }
            let add = coordinate + radius + 1;
            if add < length {
                let next = start + add * stride;
                if kind[next] == 1 {
                    sum += f64::from(source[next]);
                    count += 1;
                }
            }
        }
    }
}

/// Clip annotation segments so cropped-away coordinates never reach the world generator.
fn clip_river(points: &[ReferencePoint], width: usize, height: usize) -> Vec<Vec<ReferencePoint>> {
    let mut paths: Vec<Vec<ReferencePoint>> = Vec::new();
    let mut current: Vec<ReferencePoint> = Vec::new();
    for index in 1..points.len() {
        let a = points[index - 1];
        let b = points[index];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let mut minimum = 0.0_f64;
        let mut maximum = 1.0_f64;
        let mut visible = true;
        for (p, q) in [(-dx, a.x), (dx, width as f64 - 1.0 - a.x), (-dy, a.y), (dy, height as f64 - 1.0 - a.y)] {
            if p == 0.0 {
                if q < 0.0 {
                    visible = false;
                }
                continue;
            }
            let ratio = q / p;
            if p < 0.0 {
                minimum = minimum.max(ratio);
            } else {
                maximum = maximum.min(ratio);
            }
        }
        if !visible || minimum > maximum {
            if current.len() >= 2 {
                paths.push(std::mem::take(&mut current));
            }
            current = Vec::new();
            continue;
        }
        let start = ReferencePoint { x: a.x + minimum * dx, y: a.y + minimum * dy };
        let end = ReferencePoint { x: a.x + maximum * dx, y: a.y + maximum * dy };
        if let Some(previous) = current.last() {
            if previous.x != start.x || previous.y != start.y {
                if current.len() >= 2 {
                    paths.push(std::mem::take(&mut current));
                }
                current = Vec::new();
            }
        }
        if current.is_empty() {
            current.push(start);
        }
        current.push(end);
    }
    if current.len() >= 2 {
        paths.push(current);
    }
    paths
}

/// Remove light paper hatching surrounded by blue water; broad white snow remains land.
fn clean_water_texture(
    codes: &mut [u8],
    data: &[u8],
    width: usize,
    bounds: ReferenceBounds,
    detail: f64,
    diagnostics: &mut Vec<String>,
) {
    let mut cleaned = 0_usize;
    let radius = f64::max(
        2.0,
        f64::min(24.0, js_round((bounds.width.min(bounds.height) as f64 / 240.0) * (2.0 - detail))),
    ) as i64;
    let mut replacements: Vec<usize> = Vec::new();
    let offsets: [(i64, i64); 8] = [
        (-radius, 0),
        (radius, 0),
        (0, -radius),
        (0, radius),
        (-radius, -radius),
        (radius, -radius),
        (-radius, radius),
        (radius, radius),
    ];
    for y in 0..bounds.height {
        for x in 0..bounds.width {
            let pixel = (y + bounds.y) * width + x + bounds.x;
            if codes[pixel] == 0 {
                continue;
            }
            let color = pixel_color(data, y * bounds.width + x);
            let minimum = color.r.min(color.g).min(color.b);
            let maximum = color.r.max(color.g).max(color.b);
            if minimum < 160 || i32::from(maximum) - i32::from(minimum) > 65 {
                continue;
            }
            let mut surrounding = 0_usize;
            let mut samples = 0_usize;
            for (dx, dy) in offsets {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || nx >= bounds.width as i64 || ny < 0 || ny >= bounds.height as i64 {
                    continue;
                }
                samples += 1;
                if codes[(pixel as i64 + dy * width as i64 + dx) as usize] == 0 {
                    surrounding += 1;
                }
            }
            if samples >= 3 && surrounding >= (samples as f64 * 0.75).ceil() as usize {
                replacements.push(pixel);
            }
        }
    }
    for pixel in replacements {
        codes[pixel] = 0;
        cleaned += 1;
    }
    if cleaned > 0 {
        diagnostics.push(format!("Normalized {cleaned} pale water-texture or paper-seam pixels surrounded by ocean color."));
    }
}

/// Water farther from any broad water interior than its own stroke width is a river candidate.
fn trace_coastal_rivers(
    kind: &mut [u8],
    width: usize,
    height: usize,
    rivers: &mut Vec<Vec<ReferencePoint>>,
    diagnostics: &mut Vec<String>,
) -> Result<(), MapError> {
    let count = kind.len();
    let mut distance_to_land = vec![65535_u16; count];
    let mut queue = vec![0_u32; count];
    let mut head = 0;
    let mut tail = 0;
    for pixel in 0..count {
        if kind[pixel] == 1 {
            distance_to_land[pixel] = 0;
            queue[tail] = pixel as u32;
            tail += 1;
        }
    }
    if tail == 0 {
        return Ok(());
    }
    while head < tail {
        let pixel = queue[head] as usize;
        head += 1;
        let (list, n) = neighbors4(pixel, width, height);
        for &next in &list[..n] {
            if distance_to_land[next] == 65535 {
                distance_to_land[next] = distance_to_land[pixel] + 1;
                queue[tail] = next as u32;
                tail += 1;
            }
        }
    }
    let stroke = f64::max(1.0, f64::min(6.0, js_round(width.min(height) as f64 / 450.0))) as usize;
    let mut core_distance = vec![65535_u16; count];
    head = 0;
    tail = 0;
    for pixel in 0..count {
        if kind[pixel] == 0 && usize::from(distance_to_land[pixel]) > stroke {
            core_distance[pixel] = 0;
            queue[tail] = pixel as u32;
            tail += 1;
        }
    }
    while head < tail {
        let pixel = queue[head] as usize;
        head += 1;
        let (list, n) = neighbors4(pixel, width, height);
        for &next in &list[..n] {
            if kind[next] == 0 && core_distance[next] == 65535 {
                core_distance[next] = core_distance[pixel] + 1;
                queue[tail] = next as u32;
                tail += 1;
            }
        }
    }
    let mut candidates = vec![0_u8; count];
    for pixel in 0..count {
        if kind[pixel] == 0
            && core_distance[pixel] != 65535
            && usize::from(core_distance[pixel]) > stroke * 3
            && usize::from(distance_to_land[pixel]) <= stroke
        {
            candidates[pixel] = 1;
        }
    }
    let mut traced = 0_usize;
    for start in 0..count {
        if candidates[start] != 1 {
            continue;
        }
        head = 0;
        tail = 0;
        queue[tail] = start as u32;
        tail += 1;
        candidates[start] = 2;
        while head < tail {
            let pixel = queue[head] as usize;
            head += 1;
            let (list, n) = neighbors4(pixel, width, height);
            for &next in &list[..n] {
                if candidates[next] == 1 {
                    candidates[next] = 2;
                    queue[tail] = next as u32;
                    tail += 1;
                }
            }
        }
        if tail < usize::max(12, stroke * 8) {
            continue;
        }
        // A passage with water at both ends is a strait. Only terminal thin channels are rivers.
        let mut terminal = false;
        for index in 0..tail {
            let (list, n) = neighbors4(queue[index] as usize, width, height);
            let water_neighbors = list[..n].iter().filter(|&&next| kind[next] == 0).count();
            if water_neighbors <= 1 {
                terminal = true;
                break;
            }
        }
        if !terminal {
            continue;
        }
        if rivers.len() < 512 {
            let path = connected_path(&queue[..tail], width, height)?;
            if path.len() >= 2 {
                rivers.push(path);
                traced += 1;
            }
        }
        for index in 0..tail {
            kind[queue[index] as usize] = 1;
        }
    }
    if traced > 0 {
        diagnostics.push(format!("Traced {traced} narrow visible river channels adjoining broad water."));
    }
    Ok(())
}

/// Geodesic ordering follows bends rather than sorting river pixels by a coordinate.
fn connected_path(pixels: &[u32], width: usize, height: usize) -> Result<Vec<ReferencePoint>, MapError> {
    if pixels.len() > 262_144 {
        return Err(MapError::plain(
            "MAP_REFERENCE_RIVER_COMPLEXITY",
            "Visible river component exceeds the bounded trace budget",
        ));
    }
    let available: HashSet<u32> = pixels.iter().copied().collect();
    let mut parents: HashMap<u32, i64> = HashMap::new();
    let mut farthest = pixels[0];
    for _pass in 0..2 {
        parents.clear();
        parents.insert(farthest, -1);
        let mut queue: Vec<u32> = vec![farthest];
        let mut head = 0;
        while head < queue.len() {
            let pixel = queue[head];
            head += 1;
            farthest = pixel;
            let (list, n) = neighbors4(pixel as usize, width, height);
            for &next in &list[..n] {
                let next = next as u32;
                if available.contains(&next) && !parents.contains_key(&next) {
                    parents.insert(next, i64::from(pixel));
                    queue.push(next);
                }
            }
        }
    }
    let mut path: Vec<ReferencePoint> = Vec::new();
    let mut pixel = i64::from(farthest);
    while pixel != -1 {
        path.push(ReferencePoint { x: (pixel as usize % width) as f64, y: (pixel as usize / width) as f64 });
        pixel = parents.get(&(pixel as u32)).copied().unwrap_or(-1);
    }
    if path.len() > 16_384 {
        return Err(MapError::plain(
            "MAP_REFERENCE_RIVER_COMPLEXITY",
            "Visible river path exceeds the bounded trace length; use a smaller reference output",
        ));
    }
    Ok(path)
}

fn normalize_water(
    kind: &mut [u8],
    width: usize,
    height: usize,
    rivers: &mut Vec<Vec<ReferencePoint>>,
    diagnostics: &mut Vec<String>,
    thin_water_to_rivers: bool,
) -> Result<(), MapError> {
    let count = kind.len();
    let mut visited = vec![0_u8; count];
    let mut queue = vec![0_u32; count];
    let mut lake_count = 0_usize;
    for start in 0..count {
        if kind[start] != 0 || visited[start] != 0 {
            continue;
        }
        let mut head = 0;
        let mut tail = 0;
        let mut border = false;
        let mut min_x = width;
        let mut max_x = 0_usize;
        let mut min_y = height;
        let mut max_y = 0_usize;
        queue[tail] = start as u32;
        tail += 1;
        visited[start] = 1;
        while head < tail {
            let pixel = queue[head] as usize;
            head += 1;
            let x = pixel % width;
            let y = pixel / width;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            if x == 0 || x == width - 1 || y == 0 || y == height - 1 {
                border = true;
            }
            let (list, n) = neighbors4(pixel, width, height);
            for &next in &list[..n] {
                if kind[next] == 0 && visited[next] == 0 {
                    visited[next] = 1;
                    queue[tail] = next as u32;
                    tail += 1;
                }
            }
        }
        if border {
            continue;
        }
        let span_x = max_x - min_x + 1;
        let span_y = max_y - min_y + 1;
        let short = width.min(height) as f64;
        let thin = (tail as f64) / (span_x.max(span_y) as f64) <= f64::max(2.0, short / 350.0);
        if thin_water_to_rivers && thin && (span_x.max(span_y) as f64) >= f64::max(5.0, short / 100.0) {
            let points = connected_path(&queue[..tail], width, height)?;
            for index in 0..tail {
                kind[queue[index] as usize] = 1;
            }
            if rivers.len() < 512 {
                rivers.push(points);
            }
        } else {
            for index in 0..tail {
                kind[queue[index] as usize] = 2;
            }
            lake_count += 1;
        }
    }
    diagnostics.push(format!(
        "Detected {lake_count} enclosed water bodies and {} visible or annotated river paths.",
        rivers.len()
    ));
    Ok(())
}

fn repair_corners(kind: &mut [u8], width: usize, height: usize, diagnostics: &mut Vec<String>) {
    let mut repaired = 0_usize;
    for _pass in 0..4 {
        let mut changed = 0_usize;
        for y in 0..height.saturating_sub(1) {
            for x in 0..width {
                let a = y * width + x;
                let b = y * width + ((x + 1) % width);
                let c = a + width;
                let d = b + width;
                if kind[a] != kind[b] && kind[a] != kind[c] && kind[d] != kind[b] && kind[d] != kind[c] {
                    kind[d] = kind[c];
                    changed += 1;
                }
            }
        }
        repaired += changed;
        if changed == 0 {
            break;
        }
    }
    if repaired > 0 {
        diagnostics.push(format!("Repaired {repaired} subpixel diagonal water/land crossings for connected province geometry."));
    }
}

fn infer_countries(result: &mut ReferenceWorldRaster, data: &[u8], mode: ReferenceMode) {
    let bounds = result.reference_bounds;
    let width = result.width;
    let mut bins: HashMap<u32, (RgbColor, usize)> = HashMap::new();
    let mut land = 0_usize;
    if mode == ReferenceMode::Political {
        for y in 0..bounds.height {
            for x in 0..bounds.width {
                if result.kind[(y + bounds.y) * width + x + bounds.x] != 1 {
                    continue;
                }
                let color = pixel_color(data, y * bounds.width + x);
                if color.r.max(color.g).max(color.b) < 65 {
                    continue;
                }
                let key = ((u32::from(color.r) >> 4) << 8) | ((u32::from(color.g) >> 4) << 4) | (u32::from(color.b) >> 4);
                bins.entry(key).and_modify(|entry| entry.1 += 1).or_insert((color, 1));
                land += 1;
            }
        }
    }
    let mut entries: Vec<(u32, (RgbColor, usize))> = bins.into_iter().collect();
    entries.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(a.0.cmp(&b.0)));
    let threshold = f64::max(4.0, land as f64 * 0.015);
    let colors: Vec<RgbColor> =
        entries.into_iter().filter(|entry| (entry.1.1 as f64) >= threshold).map(|entry| entry.1.0).collect();
    let mut distinct: Vec<RgbColor> = Vec::new();
    for color in colors {
        if distinct.iter().all(|known| distance(color, *known) > 40 * 40) && distinct.len() < 32 {
            distinct.push(color);
        }
    }
    if distinct.len() < 2 {
        distinct = vec![RgbColor { r: 90, g: 145, b: 95 }];
        result.diagnostics.push("Political borders could not be inferred confidently; land uses one provisional country.".to_string());
    } else {
        result.diagnostics.push(format!(
            "Inferred {} provisional countries from flat political colors; names require labels or supplied countries.",
            distinct.len()
        ));
    }
    result.inferred_countries = distinct
        .iter()
        .enumerate()
        .map(|(index, color)| InferredCountry {
            id: (index + 1) as u16,
            name: format!("Reference country {}", index + 1),
            color: *color,
        })
        .collect();
    for y in 0..result.height {
        for x in 0..width {
            let pixel = y * width + x;
            if result.kind[pixel] != 1 {
                continue;
            }
            let mut best = 0_usize;
            if distinct.len() > 1 && x >= bounds.x && y >= bounds.y && x < bounds.x + bounds.width && y < bounds.y + bounds.height {
                let color = pixel_color(data, (y - bounds.y) * bounds.width + x - bounds.x);
                let mut nearest = i64::MAX;
                for (index, entry) in distinct.iter().enumerate() {
                    let score = distance(color, *entry);
                    if score < nearest {
                        nearest = score;
                        best = index;
                    }
                }
            }
            result.country[pixel] = (best + 1) as u16;
        }
    }
}

fn apply_layers(
    result: &mut ReferenceWorldRaster,
    layers: &ReferenceWorldLayers<'_>,
    palette: &[ReferencePaletteEntry],
    crop: ReferenceBounds,
) -> Result<(), MapError> {
    #[derive(PartialEq)]
    enum Layer {
        Terrain,
        Height,
        Political,
    }
    for (layer, bytes) in [
        (Layer::Terrain, layers.terrain_image),
        (Layer::Height, layers.height_image),
        (Layer::Political, layers.political_image),
    ] {
        let Some(bytes) = bytes else { continue };
        let source = decode(ReferenceImageInput::Encoded(bytes))?;
        if source.width != result.source_width || source.height != result.source_height {
            return Err(MapError::plain(
                "MAP_REFERENCE_LAYER_ALIGNMENT",
                "Reference layers must have the same decoded dimensions",
            ));
        }
        let bounds = result.reference_bounds;
        let data = resize_rgb_nearest_cover(&source.data, source.width, source.height, crop, bounds.width, bounds.height);
        if layer == Layer::Political {
            infer_countries(result, &data, ReferenceMode::Political);
            continue;
        }
        for y in 0..bounds.height {
            for x in 0..bounds.width {
                let pixel = (y + bounds.y) * result.width + x + bounds.x;
                if result.kind[pixel] != 1 {
                    continue;
                }
                let color = pixel_color(&data, y * bounds.width + x);
                if layer == Layer::Height {
                    result.elevation[pixel] =
                        ((u32::from(color.r) + u32::from(color.g) + u32::from(color.b)) as f64 / 765.0) as f32;
                } else {
                    let code = classify(color, ReferenceMode::Illustrated, palette);
                    if code >= 3 {
                        let index = usize::from(code - 3);
                        result.terrain[pixel] = code - 3;
                        result.elevation[pixel] = TERRAIN_ELEVATION[index] as f32;
                        result.moisture[pixel] = TERRAIN_MOISTURE[index] as f32;
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type Color = [u8; 3];
    const SEA: Color = [55, 115, 205];
    const LAND: Color = [180, 210, 145];

    fn raster(width: usize, height: usize, color: impl Fn(usize, usize) -> Color) -> Vec<u8> {
        let mut data = vec![0_u8; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                data[(y * width + x) * 3..(y * width + x) * 3 + 3].copy_from_slice(&color(x, y));
            }
        }
        encode_png_rgb(&data, width, height, false).unwrap()
    }

    fn options() -> ReferenceWorldOptions {
        ReferenceWorldOptions {
            width: Some(40),
            height: Some(32),
            seed: 19,
            fit: Some(ReferenceFit::Stretch),
            mode: Some(ReferenceMode::Illustrated),
            ..Default::default()
        }
    }

    fn at(x: usize, y: usize) -> usize {
        y * 40 + x
    }

    fn extract(bytes: &[u8], options: &ReferenceWorldOptions) -> Result<ReferenceWorldRaster, MapError> {
        extract_reference_world(ReferenceImageInput::Encoded(bytes), options, &ReferenceWorldLayers::default())
    }

    fn extract_with(
        bytes: &[u8],
        options: &ReferenceWorldOptions,
        layers: &ReferenceWorldLayers<'_>,
    ) -> Result<ReferenceWorldRaster, MapError> {
        extract_reference_world(ReferenceImageInput::Encoded(bytes), options, layers)
    }

    fn rectangle(points: [(f64, f64); 4]) -> Vec<ReferencePoint> {
        points.iter().map(|&(x, y)| ReferencePoint { x, y }).collect()
    }

    fn joined(raster: &ReferenceWorldRaster) -> String {
        raster.diagnostics.join(" ")
    }

    #[test]
    fn cleans_water_flecks_detached_by_diagonal_coast_repairs_without_changing_broad_water() {
        let image = raster(1024, 1024, |x, y| {
            if x < 150 || x > 850 || y < 150 || y > 850 {
                return SEA;
            }
            if (x == 500 && y == 500) || (x == 501 && y == 501) {
                return SEA;
            }
            if x > 600 && x < 640 && y > 600 && y < 640 && !(x == 620 && y == 620) {
                return SEA;
            }
            LAND
        });
        let result = extract(
            &image,
            &ReferenceWorldOptions {
                width: Some(1024),
                height: Some(1024),
                seed: 1,
                mode: Some(ReferenceMode::Illustrated),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.kind[500 * 1024 + 500], 1);
        assert_eq!(result.kind[501 * 1024 + 501], 1);
        assert_eq!(result.kind[100 * 1024 + 100], 0);
        // Removing a speck within a lake must restore lake pixels, not create an ocean pocket.
        assert_eq!(result.kind[620 * 1024 + 620], 2);
    }

    #[test]
    fn masks_aligned_gray_pencil_lettering_over_water_but_retains_a_filled_gray_island() {
        let image = raster(160, 80, |x, y| {
            if (100..=125).contains(&x) && (20..=40).contains(&y) {
                return [110, 110, 110];
            }
            for left in [10, 27, 44] {
                if x >= left && x <= left + 10 && (20..=34).contains(&y) && (x <= left + 1 || x >= left + 9 || y >= 33) {
                    return [110, 110, 110];
                }
            }
            SEA
        });
        let result = extract(
            &image,
            &ReferenceWorldOptions {
                width: Some(160),
                height: Some(80),
                seed: 1,
                fit: Some(ReferenceFit::Stretch),
                mode: Some(ReferenceMode::Illustrated),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.kind[25 * 160 + 10], 0);
        assert_eq!(result.kind[25 * 160 + 27], 0);
        assert_eq!(result.kind[25 * 160 + 44], 0);
        assert_eq!(result.kind[25 * 160 + 110], 1);
    }

    #[test]
    fn removes_isolated_paper_speckles_from_illustrated_biomes_without_changing_coastlines_or_explicit_terrain() {
        let image = raster(40, 32, |x, y| {
            if x < 5 || x > 34 || y < 5 || y > 26 {
                return SEA;
            }
            if (x == 15 || x == 25) && y == 15 { [250, 250, 250] } else { [40, 115, 50] }
        });
        let result = extract(
            &image,
            &ReferenceWorldOptions {
                annotations: Some(vec![ReferenceAnnotation {
                    kind: ReferenceSemantic::Snow,
                    polygon: rectangle([(24.0 / 40.0, 14.0 / 32.0), (26.0 / 40.0, 14.0 / 32.0), (26.0 / 40.0, 16.0 / 32.0), (24.0 / 40.0, 16.0 / 32.0)]),
                }]),
                ..options()
            },
        )
        .unwrap();
        assert_eq!(result.terrain[at(15, 15)], ReferenceTerrain::Forest.index());
        assert_eq!(result.terrain[at(25, 15)], ReferenceTerrain::Snow.index());
        assert_eq!(result.kind[at(4, 15)], 0);
        assert_eq!(result.kind[at(5, 15)], 1);
        assert!(result.diagnostics.iter().any(|m| m.contains("coastlines and explicit semantic masks were preserved")));
    }

    #[test]
    fn treats_transparent_png_borders_as_ocean_and_preserves_opaque_snow_land() {
        let mut data = vec![255_u8; 40 * 32 * 4];
        for y in 0..32 {
            for x in 0..40 {
                if x < 8 || x > 31 || y < 7 || y > 24 {
                    data[(y * 40 + x) * 4 + 3] = 0;
                }
            }
        }
        let mut image = Vec::new();
        PngEncoder::new(&mut image).write_image(&data, 40, 32, ExtendedColorType::Rgba8).unwrap();
        let result = extract(&image, &options()).unwrap();
        assert_eq!(result.kind[at(0, 0)], 0);
        assert_eq!(result.kind[at(5, 16)], 0);
        assert_eq!(result.kind[at(20, 16)], 1);
        assert_eq!(result.terrain[at(20, 16)], ReferenceTerrain::Snow.index());
        assert_eq!(result.country[at(0, 0)], 0);
    }

    #[test]
    fn extracts_biome_semantics_and_enclosed_lakes_without_polygonizing_the_coast() {
        let colors: [Color; 8] = [
            [180, 210, 145],
            [40, 115, 50],
            [225, 190, 80],
            [120, 125, 125],
            [245, 245, 245],
            [20, 20, 20],
            [140, 95, 65],
            [25, 70, 35],
        ];
        let image = raster(40, 32, |x, y| {
            if x < 3 || x > 36 || y < 3 || y > 28 {
                return SEA;
            }
            if (28..=31).contains(&x) && (22..=25).contains(&y) {
                return SEA;
            }
            if y > 17 {
                return LAND;
            }
            colors[usize::min(7, (x - 3) / 4)]
        });
        let result = extract(&image, &ReferenceWorldOptions { mode: Some(ReferenceMode::Satellite), ..options() }).unwrap();
        assert_eq!(result.kind[at(0, 0)], 0);
        assert_eq!(result.kind[at(30, 24)], 2);
        assert_eq!(result.terrain[at(5, 10)], ReferenceTerrain::Plains.index());
        assert_eq!(result.terrain[at(8, 10)], ReferenceTerrain::Forest.index());
        assert_eq!(result.terrain[at(12, 10)], ReferenceTerrain::Desert.index());
        assert_eq!(result.terrain[at(16, 10)], ReferenceTerrain::Mountain.index());
        assert_eq!(result.terrain[at(20, 10)], ReferenceTerrain::Snow.index());
        assert_eq!(result.terrain[at(24, 10)], ReferenceTerrain::Volcano.index());
        assert_eq!(result.terrain[at(28, 10)], ReferenceTerrain::Hills.index());
        assert_eq!(result.terrain[at(32, 10)], ReferenceTerrain::Jungle.index());
        assert!(result.elevation[at(16, 10)] > result.elevation[at(5, 10)]);
        assert!(result.elevation[at(0, 0)] < 0.0);
        assert!(joined(&result).contains("heuristics"));
    }

    #[test]
    fn infers_provisional_political_countries_from_one_flat_color_image() {
        let image = raster(40, 32, |x, y| {
            if x < 3 || x > 36 || y < 3 || y > 28 {
                SEA
            } else if x < 20 {
                [230, 155, 70]
            } else {
                [170, 75, 175]
            }
        });
        let result = extract(&image, &ReferenceWorldOptions { mode: Some(ReferenceMode::Auto), ..options() }).unwrap();
        assert_eq!(result.inferred_countries.len(), 2);
        assert_ne!(result.country[at(10, 10)], result.country[at(25, 10)]);
        assert_eq!(result.country[at(0, 0)], 0);
        assert!(joined(&result).contains("provisional"));
    }

    #[test]
    fn floods_the_paper_outside_an_enclosed_sketch_coast_and_warns_about_visual_inference() {
        let image = raster(40, 32, |x, y| {
            if ((x == 8 || x == 31) && (7..=24).contains(&y)) || ((y == 7 || y == 24) && (8..=31).contains(&x)) {
                [0, 0, 0]
            } else {
                [255, 255, 255]
            }
        });
        let result = extract(&image, &ReferenceWorldOptions { mode: Some(ReferenceMode::Auto), ..options() }).unwrap();
        assert_eq!(result.kind[at(1, 1)], 0);
        assert_eq!(result.kind[at(18, 16)], 1);
        assert!(result.diagnostics[0].contains("sketch"));
    }

    #[test]
    fn uses_boundary_grayscale_as_the_ocean_without_assuming_a_fixed_luminance_polarity() {
        for background in [40_u8, 175] {
            let image = raster(40, 32, |x, y| {
                let value = if x > 6 && x < 33 && y > 5 && y < 26 { 240 - background } else { background };
                [value, value, value]
            });
            let result = extract(&image, &ReferenceWorldOptions { mode: Some(ReferenceMode::Auto), ..options() }).unwrap();
            assert_eq!(result.kind[at(0, 0)], 0);
            assert_eq!(result.kind[at(18, 16)], 1);
            assert!(result.diagnostics[0].contains("grayscale"));
        }
    }

    #[test]
    fn traces_a_visible_winding_river_that_joins_the_sea_while_preserving_a_narrow_strait() {
        let image = raster(40, 32, |x, y| {
            if x < 4 || x > 35 || y < 3 || y > 28 {
                return SEA;
            }
            if (y == 12 && (4..=20).contains(&x)) || (x == 20 && (12..=21).contains(&y)) {
                return SEA;
            }
            if y == 25 {
                return SEA;
            }
            LAND
        });
        let result = extract(&image, &options()).unwrap();
        assert!(!result.rivers.is_empty());
        assert_eq!(result.kind[at(15, 12)], 1);
        assert_eq!(result.kind[at(20, 18)], 1);
        assert_eq!(result.kind[at(19, 25)], 0);
        let path = &result.rivers[0];
        for index in 1..path.len() {
            assert_eq!((path[index].x - path[index - 1].x).abs() + (path[index].y - path[index - 1].y).abs(), 1.0);
        }
    }

    #[test]
    fn normalizes_pale_pencil_hatching_surrounded_by_ocean_and_preserves_broad_snow() {
        let image = raster(40, 32, |x, y| {
            if x > 22 && x < 35 && y > 7 && y < 24 {
                return [245, 245, 245];
            }
            if x == 10 {
                return [225, 230, 230];
            }
            SEA
        });
        let result = extract(&image, &options()).unwrap();
        assert_eq!(result.kind[at(10, 15)], 0);
        assert_eq!(result.kind[at(29, 15)], 1);
        assert_eq!(result.terrain[at(29, 15)], ReferenceTerrain::Snow.index());
        assert!(joined(&result).contains("paper-seam"));
    }

    #[test]
    fn retains_a_small_island_and_inlet_repairs_only_diagonal_crossings_and_is_deterministic() {
        let image = raster(40, 32, |x, y| {
            if ((10..=25).contains(&x) && (7..=25).contains(&y) && !(x == 15 && y <= 14)) || (x == 5 && y == 12) { LAND } else { SEA }
        });
        let first = extract(&image, &options()).unwrap();
        let second = extract(&image, &options()).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.kind[at(5, 12)], 1);
        assert_eq!(first.kind[at(15, 10)], 0);
        assert_eq!(first.kind[at(16, 10)], 1);
    }

    #[test]
    fn fits_without_distortion_and_maps_controls_from_full_source_coordinates_through_a_crop() {
        let image = raster(40, 32, |_, _| LAND);
        let result = extract(
            &image,
            &ReferenceWorldOptions {
                width: Some(40),
                height: Some(32),
                seed: 1,
                crop: Some(ReferenceBounds { x: 10, y: 0, width: 20, height: 32 }),
                annotations: Some(vec![ReferenceAnnotation {
                    kind: ReferenceSemantic::Marsh,
                    polygon: rectangle([(0.3, 0.2), (0.5, 0.2), (0.5, 0.6), (0.3, 0.6)]),
                }]),
                river_annotations: Some(vec![vec![ReferencePoint { x: 0.4, y: 0.3 }, ReferencePoint { x: 0.4, y: 0.5 }]]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.reference_bounds, ReferenceBounds { x: 10, y: 0, width: 20, height: 32 });
        assert_eq!(result.kind[at(0, 15)], 0);
        assert_eq!(result.terrain[at(16, 12)], ReferenceTerrain::Marsh.index());
        assert_eq!(result.rivers[0][0].x, 16.0);
    }

    #[test]
    fn fills_explicit_annotation_masks_deterministically_and_respects_semantic_palette_controls() {
        let image = raster(40, 32, |x, y| if x == 15 && y == 15 { [0, 0, 0] } else { SEA });
        let result = extract(
            &image,
            &ReferenceWorldOptions {
                palette: Some(vec![
                    ReferencePaletteEntry { kind: ReferenceSemantic::Sea, color: RgbColor { r: 55, g: 115, b: 205 } },
                    ReferencePaletteEntry { kind: ReferenceSemantic::Volcano, color: RgbColor { r: 0, g: 0, b: 0 } },
                ]),
                ignore_masks: Some(vec![rectangle([(0.35, 0.4), (0.45, 0.4), (0.45, 0.6), (0.35, 0.6)])]),
                ..options()
            },
        )
        .unwrap();
        assert_eq!(result.kind[at(15, 15)], 0);
    }

    #[test]
    fn clips_supplied_rivers_to_a_crop_and_repairs_diagonal_crossings_including_the_wrapping_seam() {
        let image = raster(40, 32, |x, y| if (x + y) % 2 == 0 { LAND } else { SEA });
        let river = vec![vec![ReferencePoint { x: 0.0, y: 0.5 }, ReferencePoint { x: 1.0, y: 0.5 }]];
        let result = extract(&image, &ReferenceWorldOptions { river_annotations: Some(river.clone()), ..options() }).unwrap();
        assert_eq!(result.rivers[0][0].x, 0.0);
        assert_eq!(result.rivers[0].last().unwrap().x, 39.0);
        for y in 0..31 {
            for x in 0..40 {
                let a = result.kind[at(x, y)];
                let b = result.kind[at((x + 1) % 40, y)];
                let c = result.kind[at(x, y + 1)];
                let d = result.kind[at((x + 1) % 40, y + 1)];
                assert!(a == b || a == c || d == b || d == c);
            }
        }
        assert!(joined(&result).contains("diagonal"));
        let cropped = extract(
            &image,
            &ReferenceWorldOptions {
                crop: Some(ReferenceBounds { x: 10, y: 0, width: 20, height: 32 }),
                river_annotations: Some(river),
                ..options()
            },
        )
        .unwrap();
        assert_eq!(cropped.rivers[0][0].x, 0.0);
        assert_eq!(cropped.rivers[0].last().unwrap().x, 39.0);
    }

    #[test]
    fn applies_aligned_terrain_height_and_political_layers_and_refuses_misalignment() {
        let image = raster(40, 32, |_, _| LAND);
        let terrain = raster(40, 32, |_, _| [225, 190, 80]);
        let heights = raster(40, 32, |_, _| [128, 128, 128]);
        let political = raster(40, 32, |x, _| if x < 20 { [230, 155, 70] } else { [170, 75, 175] });
        let layers = ReferenceWorldLayers {
            terrain_image: Some(&terrain),
            height_image: Some(&heights),
            political_image: Some(&political),
            ..Default::default()
        };
        let result = extract_with(&image, &options(), &layers).unwrap();
        assert_eq!(result.terrain[at(10, 10)], ReferenceTerrain::Desert.index());
        assert!((f64::from(result.elevation[at(10, 10)]) - 128.0 / 255.0).abs() < 0.005);
        assert_eq!(result.inferred_countries.len(), 2);
        let wrong = raster(8, 8, |_, _| LAND);
        let failure = extract_with(&image, &options(), &ReferenceWorldLayers { terrain_image: Some(&wrong), ..Default::default() }).unwrap_err();
        assert_eq!(failure.code, "MAP_REFERENCE_LAYER_ALIGNMENT");
    }

    #[test]
    fn creates_coherent_subtle_relief_low_snow_plains_and_continuous_land_sea_coastal_gradients() {
        let (width, height) = (128_usize, 96_usize);
        let image = raster(width, height, |x, y| {
            if x < 10 || x > 117 || y < 10 || y > 85 {
                return SEA;
            }
            if (50..=78).contains(&x) && (28..=70).contains(&y) {
                return [120, 125, 125];
            }
            [245, 245, 245]
        });
        let result = extract(
            &image,
            &ReferenceWorldOptions {
                width: Some(width as i64),
                height: Some(height as i64),
                seed: 13,
                fit: Some(ReferenceFit::Stretch),
                mode: Some(ReferenceMode::Illustrated),
                ..Default::default()
            },
        )
        .unwrap();
        let pixel = |x: usize, y: usize| y * width + x;
        assert!(result.elevation[pixel(24, 40)] < 0.06);
        assert!(result.elevation[pixel(64, 48)] > 0.3);
        assert_eq!(result.elevation[pixel(10, 40)], 0.0);
        assert!(result.elevation[pixel(9, 40)].abs() < 1e-5);
        for x in 11..16 {
            assert!(result.elevation[pixel(x, 40)] >= result.elevation[pixel(x - 1, 40)]);
        }
        let mut largest = 0.0_f32;
        for y in 15..80 {
            for x in 15..112 {
                largest = largest
                    .max((result.elevation[pixel(x + 1, y)] - result.elevation[pixel(x, y)]).abs())
                    .max((result.elevation[pixel(x, y + 1)] - result.elevation[pixel(x, y)]).abs());
            }
        }
        assert!(largest < 0.065);
        // Broad low plains have no alternating per-pixel height jitter.
        let slopes: Vec<f32> =
            (0..12).map(|index| result.elevation[pixel(24 + index, 40)] - result.elevation[pixel(23 + index, 40)]).collect();
        let maximum = slopes.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let minimum = slopes.iter().copied().fold(f32::INFINITY, f32::min);
        assert!(maximum - minimum < 0.001);
    }

    #[test]
    fn distinguishes_magenta_woodland_from_blue_violet_ocean_before_water_classification() {
        let image = raster(40, 32, |x, y| if (10..=29).contains(&x) && (7..=24).contains(&y) { [190, 85, 220] } else { [120, 90, 190] });
        let result = extract(&image, &options()).unwrap();
        assert_eq!(result.kind[at(20, 16)], 1);
        assert_eq!(result.terrain[at(20, 16)], ReferenceTerrain::Forest.index());
        assert_eq!(result.kind[at(0, 0)], 0);
    }

    #[test]
    fn removes_sub_province_water_and_land_speckles_while_retaining_explicit_lake_annotations() {
        let (width, height) = (2048_usize, 512_usize);
        let image = raster(width, height, |x, y| {
            if x == 100 && y == 100 {
                return LAND;
            }
            if x == 1000 && y == 200 {
                return SEA;
            }
            if (800..=1200).contains(&x) && (100..=400).contains(&y) { LAND } else { SEA }
        });
        let controls = ReferenceWorldOptions {
            width: Some(width as i64),
            height: Some(height as i64),
            seed: 1,
            fit: Some(ReferenceFit::Stretch),
            mode: Some(ReferenceMode::Illustrated),
            ..Default::default()
        };
        let cleaned = extract(&image, &controls).unwrap();
        assert_eq!(cleaned.kind[100 * width + 100], 0);
        assert_eq!(cleaned.kind[200 * width + 1000], 1);
        assert!(joined(&cleaned).contains("speckles below 2 target pixels"));
        let (w, h) = (width as f64, height as f64);
        let explicit = extract(
            &image,
            &ReferenceWorldOptions {
                annotations: Some(vec![ReferenceAnnotation {
                    kind: ReferenceSemantic::Lake,
                    polygon: rectangle([(1000.0 / w, 200.0 / h), (1001.0 / w, 200.0 / h), (1001.0 / w, 201.0 / h), (1000.0 / w, 201.0 / h)]),
                }]),
                ..controls
            },
        )
        .unwrap();
        assert_eq!(explicit.kind[200 * width + 1000], 2);
    }

    #[test]
    fn preserves_explicit_interior_heights_and_reports_shoreline_only_normalization() {
        let (width, height) = (80_usize, 64_usize);
        let image = raster(width, height, |x, y| if x < 6 || x > 73 || y < 6 || y > 57 { SEA } else { LAND });
        let height_layer = raster(width, height, |_, _| [192, 192, 192]);
        let result = extract_with(
            &image,
            &ReferenceWorldOptions {
                width: Some(width as i64),
                height: Some(height as i64),
                seed: 1,
                fit: Some(ReferenceFit::Stretch),
                mode: Some(ReferenceMode::Illustrated),
                ..Default::default()
            },
            &ReferenceWorldLayers { height_image: Some(&height_layer), ..Default::default() },
        )
        .unwrap();
        assert!((f64::from(result.elevation[32 * width + 40]) - 192.0 / 255.0).abs() < 0.005);
        assert_eq!(result.elevation[32 * width + 6], 0.0);
        assert!(joined(&result).contains("interior heights are preserved"));
        assert_eq!(result.kind[32 * width + 6], 1);
    }

    #[test]
    fn suppresses_aligned_hollow_ocean_lettering_and_explicit_text_masks_while_retaining_a_solid_dark_island() {
        let (width, height) = (100_usize, 48_usize);
        let image = raster(width, height, |x, y| {
            if (78..=88).contains(&x) && (28..=37).contains(&y) {
                return [15, 15, 15];
            }
            for left in [12, 27, 42, 57] {
                if x >= left && x <= left + 8 && (14..=25).contains(&y) && (x <= left + 1 || x >= left + 7 || y <= 15 || y >= 24) {
                    return [15, 15, 15];
                }
            }
            SEA
        });
        let result = extract(
            &image,
            &ReferenceWorldOptions {
                width: Some(width as i64),
                height: Some(height as i64),
                seed: 1,
                fit: Some(ReferenceFit::Stretch),
                mode: Some(ReferenceMode::Illustrated),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.kind[14 * width + 12], 0);
        assert_eq!(result.kind[30 * width + 82], 1);
        assert!(joined(&result).contains("lettering-like"));
        let block = raster(40, 32, |x, y| if (10..=20).contains(&x) && (10..=15).contains(&y) { [0, 0, 0] } else { SEA });
        let masked = extract(
            &block,
            &ReferenceWorldOptions {
                ignore_masks: Some(vec![rectangle([(0.2, 0.25), (0.6, 0.25), (0.6, 0.6), (0.2, 0.6)])]),
                ..options()
            },
        )
        .unwrap();
        assert_eq!(masked.kind[at(15, 12)], 0);
    }

    #[test]
    fn refuses_malformed_input_unsafe_controls_empty_masks_excessive_bytes_and_decoded_dimensions() {
        let image = raster(40, 32, |_, _| LAND);
        assert_eq!(extract(b"<svg/>", &options()).unwrap_err().code, "MAP_REFERENCE_IMAGE_BLOCKED");
        assert_eq!(
            extract(&image, &ReferenceWorldOptions { width: Some(8192), height: Some(4096), ..options() }).unwrap_err().code,
            "MAP_REFERENCE_PIXELS_BLOCKED"
        );
        assert_eq!(extract(&image, &ReferenceWorldOptions { seed: -1, ..options() }).unwrap_err().code, "MAP_REFERENCE_OPTIONS_INVALID");
        assert_eq!(
            extract(&image, &ReferenceWorldOptions { crop: Some(ReferenceBounds { x: 35, y: 0, width: 10, height: 8 }), ..options() })
                .unwrap_err()
                .code,
            "MAP_REFERENCE_CROP_INVALID"
        );
        assert_eq!(
            extract(
                &image,
                &ReferenceWorldOptions {
                    ignore_masks: Some(vec![rectangle([(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)])]),
                    ..options()
                }
            )
            .unwrap_err()
            .code,
            "MAP_REFERENCE_EMPTY"
        );
        assert_eq!(extract(&vec![0_u8; 64 * 1024 * 1024 + 1], &options()).unwrap_err().code, "MAP_REFERENCE_IMAGE_BLOCKED");
        let mut oversized = image.clone();
        oversized[16..20].copy_from_slice(&100_000_u32.to_be_bytes());
        oversized[20..24].copy_from_slice(&100_000_u32.to_be_bytes());
        assert_eq!(extract(&oversized, &options()).unwrap_err().code, "MAP_REFERENCE_IMAGE_BLOCKED");
    }

    // ---- map-reference-exact.test.ts ----

    const EXACT_SEA: Color = [20, 60, 200];
    const PLAINS: Color = [130, 205, 60];
    const FOREST: Color = [20, 120, 40];
    const LAKE: Color = [40, 170, 240];

    fn entry(kind: ReferenceSemantic, c: Color) -> ReferencePaletteEntry {
        ReferencePaletteEntry { kind, color: RgbColor { r: c[0], g: c[1], b: c[2] } }
    }

    fn exact_palette() -> Vec<ReferencePaletteEntry> {
        vec![
            entry(ReferenceSemantic::Sea, EXACT_SEA),
            entry(ReferenceSemantic::Plains, PLAINS),
            entry(ReferenceSemantic::Forest, FOREST),
            entry(ReferenceSemantic::Lake, LAKE),
        ]
    }

    /// A continent of plains and forest with a lake and a one-pixel sea channel, in a 2:1 frame.
    fn layout(width: usize) -> impl Fn(usize, usize) -> Color {
        let unit = width as f64 / 64.0;
        move |x, y| {
            let u = x as f64 / unit;
            let v = y as f64 / unit;
            if u < 8.0 || u >= 56.0 || v < 4.0 || v >= 28.0 {
                return EXACT_SEA;
            }
            if x as f64 >= 32.0 * unit && (x as f64) < 32.0 * unit + 2.0 && v >= 6.0 && v < 22.0 {
                return EXACT_SEA;
            }
            if u >= 20.0 && u < 26.0 && v >= 10.0 && v < 16.0 {
                return LAKE;
            }
            if u < 32.0 { PLAINS } else { FOREST }
        }
    }

    fn exact_options(width: usize, height: usize) -> ReferenceWorldOptions {
        ReferenceWorldOptions {
            width: Some(width as i64),
            height: Some(height as i64),
            seed: 1,
            fit: Some(ReferenceFit::Stretch),
            palette: Some(exact_palette()),
            palette_match: Some(PaletteMatch::Exact),
            ..Default::default()
        }
    }

    #[test]
    fn exact_keeps_every_class_as_painted_and_keeps_thin_painted_water_as_water() {
        let (width, height) = (128_usize, 64_usize);
        let result = extract(&raster(width, height, layout(width)), &exact_options(width, height)).unwrap();
        let at = |x: usize, y: usize| y * width + x;
        assert_eq!(result.kind[at(2, 2)], 0);
        assert_eq!(result.kind[at(30, 40)], 1);
        assert_eq!(result.terrain[at(30, 40)], ReferenceTerrain::Plains.index());
        assert_eq!(result.terrain[at(90, 40)], ReferenceTerrain::Forest.index());
        assert_eq!(result.kind[at(46, 26)], 2);
        // The enclosed two-pixel channel is painted water: it stays water (a lake), never a river.
        assert_ne!(result.kind[at(64, 20)], 1);
        assert!(result.inferred_countries.is_empty());
        assert!(result.diagnostics[0].contains("exact palette"));
    }

    #[test]
    fn exact_names_every_colour_outside_the_palette_with_its_count_and_source_pixels() {
        let (width, height) = (128_usize, 64_usize);
        let base = layout(width);
        let bytes = raster(width, height, |x, y| {
            if (40..43).contains(&x) && (30..32).contains(&y) {
                [255, 0, 255]
            } else if x == 100 && y == 50 {
                [1, 2, 3]
            } else {
                base(x, y)
            }
        });
        let failure = extract(&bytes, &exact_options(width, height)).unwrap_err();
        assert_eq!(failure.code, "MAP_REFERENCE_PALETTE_UNKNOWN_COLOR");
        assert_eq!(failure.details["unknownPixels"], json!(7));
        assert_eq!(failure.details["unknownColors"], json!(2));
        let colors = failure.details["colors"].as_array().unwrap();
        assert_eq!(colors[0]["color"], json!([255, 0, 255]));
        assert_eq!(colors[0]["count"], json!(6));
        assert!(colors[0]["samples"].as_array().unwrap().contains(&json!({ "x": 40, "y": 30 })));
        assert_eq!(colors[1]["color"], json!([1, 2, 3]));
        assert_eq!(colors[1]["count"], json!(1));
        assert_eq!(colors[1]["samples"], json!([{ "x": 100, "y": 50 }]));
    }

    #[test]
    fn exact_refuses_a_match_without_a_palette_or_with_a_colour_given_two_kinds() {
        let bytes = raster(16, 8, |_, _| EXACT_SEA);
        let bare = ReferenceWorldOptions {
            width: Some(16),
            height: Some(8),
            seed: 1,
            palette_match: Some(PaletteMatch::Exact),
            ..Default::default()
        };
        assert_eq!(extract(&bytes, &bare).unwrap_err().code, "MAP_REFERENCE_PALETTE_REQUIRED");
        let conflicting = ReferenceWorldOptions {
            palette: Some(vec![exact_palette()[0], entry(ReferenceSemantic::Lake, EXACT_SEA)]),
            ..bare
        };
        assert_eq!(extract(&bytes, &conflicting).unwrap_err().code, "MAP_REFERENCE_PALETTE_CONFLICT");
    }

    #[test]
    fn exact_leaves_nearest_matching_unchanged_when_palette_match_is_omitted() {
        let (width, height) = (128_usize, 64_usize);
        let base = layout(width);
        let bytes = raster(width, height, |x, y| if x == 100 && y == 50 { [22, 118, 44] } else { base(x, y) });
        let options = ReferenceWorldOptions { palette_match: None, ..exact_options(width, height) };
        let nearest = extract(&bytes, &options).unwrap();
        let explicit = extract(&bytes, &ReferenceWorldOptions { palette_match: Some(PaletteMatch::Nearest), ..options }).unwrap();
        assert_eq!(explicit.kind, nearest.kind);
        assert_eq!(explicit.terrain, nearest.terrain);
    }

    // ---- map-impassable-painted.test.ts (the picture-reading tests) ----

    #[test]
    fn reads_impassable_mountain_as_mountain_land_with_an_impassable_mask() {
        let (width, height) = (64_usize, 32_usize);
        let bytes = raster(width, height, |x, _| {
            if x < 8 {
                [20, 60, 200]
            } else if (30..40).contains(&x) {
                [90, 90, 90]
            } else {
                [130, 205, 60]
            }
        });
        let result = extract(
            &bytes,
            &ReferenceWorldOptions {
                width: Some(width as i64),
                height: Some(height as i64),
                seed: 1,
                fit: Some(ReferenceFit::Stretch),
                palette_match: Some(PaletteMatch::Exact),
                palette: Some(vec![
                    entry(ReferenceSemantic::Sea, [20, 60, 200]),
                    entry(ReferenceSemantic::Plains, [130, 205, 60]),
                    entry(ReferenceSemantic::ImpassableMountain, [90, 90, 90]),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        let at = |x: usize, y: usize| y * width + x;
        assert_eq!(result.kind[at(35, 10)], 1);
        assert_eq!(result.terrain[at(35, 10)], ReferenceTerrain::Mountain.index());
        assert_eq!(result.impassable.as_ref().unwrap()[at(35, 10)], 1);
        assert_eq!(result.impassable.as_ref().unwrap()[at(20, 10)], 0);
        assert_eq!(result.terrain[at(20, 10)], ReferenceTerrain::Plains.index());
    }

    #[test]
    fn adds_no_impassable_mask_when_nothing_is_painted_impassable() {
        let bytes = raster(8, 4, |_, _| [200, 200, 200]);
        let result = extract(
            &bytes,
            &ReferenceWorldOptions {
                width: Some(8),
                height: Some(4),
                seed: 1,
                fit: Some(ReferenceFit::Stretch),
                palette_match: Some(PaletteMatch::Exact),
                palette: Some(vec![entry(ReferenceSemantic::Plains, [200, 200, 200])]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(result.impassable.is_none());
        let parse = |kind: &str| {
            ReferenceWorldOptions::from_json(&json!({
                "seed": 1,
                "paletteMatch": "exact",
                "palette": [{ "kind": kind, "color": { "r": 1, "g": 2, "b": 3 } }],
            }))
            .is_ok()
        };
        assert!(parse("impassable_mountain"));
        assert!(!parse("impassable_swamp"));
    }

    // ---- helpers of this port ----

    #[test]
    fn options_schema_limits_and_unknown_fields_are_refused() {
        assert!(ReferenceWorldOptions::from_json(&json!({ "seed": 4294967295_u64 })).is_ok());
        assert!(ReferenceWorldOptions::from_json(&json!({ "seed": 4294967296_u64 })).is_err());
        assert!(ReferenceWorldOptions::from_json(&json!({ "seed": 1, "width": 0 })).is_err());
        assert!(ReferenceWorldOptions::from_json(&json!({ "seed": 1, "height": 4097 })).is_err());
        assert!(ReferenceWorldOptions::from_json(&json!({ "seed": 1, "coastDetail": 1.5 })).is_err());
        assert!(ReferenceWorldOptions::from_json(&json!({ "seed": 1, "extra": true })).is_err());
        assert!(ReferenceWorldOptions::from_json(&json!({ "seed": 1, "ignoreMasks": [[{ "x": 0, "y": 0 }, { "x": 1, "y": 0 }]] })).is_err());
        assert_eq!(
            ReferenceWorldOptions::from_json(&json!({ "seed": 1, "width": 0 })).unwrap_err().message,
            "Reference image options are invalid"
        );
    }

    #[test]
    fn nearest_resize_picks_the_pixel_holding_the_output_pixel_centre() {
        // 4 x 2 picture whose rows are [0, 1, 2, 3], reduced to 2 x 1: the centres 0.5 * 2 and
        // 1.5 * 2 lie in pixels 1 and 3.
        let source: Vec<u8> = (0..2).flat_map(|_| (0..4).flat_map(|v| [v, v, v])).collect();
        let reduced = resize_rgb_nearest_cover(&source, 4, 2, ReferenceBounds { x: 0, y: 0, width: 4, height: 2 }, 2, 1);
        assert_eq!(reduced, vec![1, 1, 1, 3, 3, 3]);
        // Enlarged 2 x 1 to 4 x 2: pixels 0, 0, 1, 1 on both rows.
        let source = vec![10, 10, 10, 20, 20, 20];
        let enlarged = resize_rgb_nearest_cover(&source, 2, 1, ReferenceBounds { x: 0, y: 0, width: 2, height: 1 }, 4, 2);
        let row = [10, 10, 10, 10, 10, 10, 20, 20, 20, 20, 20, 20];
        assert_eq!(enlarged, [row, row].concat());
        // Cover: a 4 x 1 picture reduced to 2 x 1 keeps the scale of the longer axis and crops the
        // centre, as sharp's default fit does.
        let source: Vec<u8> = (0..4).flat_map(|v| [v, v, v]).collect();
        let covered = resize_rgb_nearest_cover(&source, 4, 1, ReferenceBounds { x: 0, y: 0, width: 4, height: 1 }, 2, 1);
        assert_eq!(covered, vec![1, 1, 1, 2, 2, 2]);
    }

    #[test]
    fn lanczos_resize_keeps_flat_colour_and_copies_an_unchanged_axis() {
        let source = vec![77_u8; 8 * 6 * 3];
        let reduced = resize_rgb_lanczos3(&source, 8, 6, 4, 3);
        assert_eq!(reduced.len(), 4 * 3 * 3);
        assert!(reduced.iter().all(|&v| v == 77));
        assert_eq!(resize_rgb_lanczos3(&source, 8, 6, 8, 6), source);
    }

    #[test]
    fn png_round_trip_and_frame_checks() {
        let data: Vec<u8> = (0..3 * 5 * 3).map(|v| (v * 7) as u8).collect();
        let png = encode_png_rgb(&data, 5, 3, true).unwrap();
        let decoded = decode_reference_image(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (5, 3));
        assert_eq!(decoded.data, data);
        assert!(!webp_animated(&png));
        assert!(!tiff_has_second_page(&png));
    }
}
