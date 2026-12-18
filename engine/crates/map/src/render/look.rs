//! The look render: a chosen box of the map drawn the way the game draws its ground, water,
//! borders and rivers, from the map files of the mod with the base game's as fallback.
//!
//! It is an offline approximation, not a capture. The caller (`hoi4.map_inspect` with
//! `layer: "look"`) resolves the files and the province table, and the engine reads the textures,
//! blends and lights the ground, tints the water, draws the borders with the game's own border
//! profiles and writes one PNG. `NOT_DRAWN` lists the game effects this render leaves out.

// The pixel kernels index paired 4-tap weight arrays by tap number, which reads better than zips.
#![allow(clippy::needless_range_loop, clippy::collapsible_if)]

use std::fs;

use hoi4_texture::{Image, dds, pngio};
use serde::{Deserialize, Serialize};

use crate::parse::bmp::BmpImage;

pub const REQUEST_SCHEMA: &str = "hoi4-map-look-request/1";
pub const RESPONSE_SCHEMA: &str = "hoi4-map-look/1";

/// The game effects the render does not reproduce, so it is never mistaken for a capture.
pub const NOT_DRAWN: &[&str] = &[
    "camera perspective and tilt: the render looks straight down, the game tilts the camera",
    "weather, clouds, rain, snow cover and seasons",
    "fog of war and its noise",
    "bloom, tone mapping, colour grading and the interface",
    "detail normal maps of the ground atlas: only the world normal map lights the relief",
    "water waves, reflection, specular light and the naval dominance effect",
    "tree models and the tree layer of trees.bmp",
    "city, building, port, rail and road models and city lights",
    "map names and labels of countries, states, provinces and seas",
    "unit, supply, victory point and other map icons",
    "permanent snow, ice and the mud and snow textures",
    "impassable, terrain-class and front line borders",
    "the ground texture scale, the shore and political band widths, the colour tints and the border widths are estimated by comparing with captures, not read from the game",
];

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Files {
    pub terrain: Option<String>,
    /// `heightmap.bmp`: the shore is where it crosses the sea level.
    pub heights: Option<String>,
    pub rivers: Option<String>,
    pub normals: Option<String>,
    pub colormap: Option<String>,
    pub water: Option<String>,
    /// `atlas0.dds`, `atlas1.dds`, `atlas2.dds`, from the largest.
    pub atlas: Vec<String>,
    pub border_country: Option<String>,
    pub border_state: Option<String>,
    pub border_province: Option<String>,
    pub border_sea: Option<String>,
    pub border_sea_region: Option<String>,
}

/// Every number that shapes the look. The defaults were tuned against game captures.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Tune {
    /// Map pixels one atlas tile covers.
    pub tile_period: f32,
    /// Height below which the heightmap is water.
    pub sea_level: f32,
    pub colormap_mix: f32,
    pub colormap_gain: f32,
    pub ambient: f32,
    pub relief: f32,
    pub sun: [f32; 3],
    pub flip_normal_y: bool,
    pub desaturate: f32,
    /// Brightness of the land in political mode.
    pub political_gain: f32,
    /// How far the water loses its colour in political mode.
    pub water_desaturate: f32,
    pub base_tint: f32,
    pub edge_tint: f32,
    pub edge_width: f32,
    pub edge_lift: f32,
    /// How strongly an owner's colour multiplies the ground inside its borders.
    pub owner_gain: f32,
    pub glow_tint: f32,
    pub glow_width: f32,
    pub water_gain: f32,
    pub shore_width: f32,
    pub shore_light: f32,
    pub shore_color: [f32; 3],
    pub country_px: f32,
    pub state_px: f32,
    pub province_px: f32,
    pub sea_px: f32,
    pub sea_region_px: f32,
    /// How strongly province lines show across the sea (the game hides most of them).
    pub sea_province_strength: f32,
    pub line_strength: f32,
    pub river_color: [f32; 3],
    pub river_strength: f32,
    /// River width in output pixels for the narrowest class, and added per width class.
    pub river_width: f32,
    pub river_width_tier: f32,
    pub province_strength: f32,
    pub state_strength: f32,
    /// How far the glow on the sea side of a coast is lifted toward white.
    pub glow_lift: f32,
    /// Cool cast of the political ground, multiplied into the land colour.
    pub political_cast: [f32; 3],
}

impl Default for Tune {
    fn default() -> Self {
        Tune {
            tile_period: 32.0,
            sea_level: 95.0,
            colormap_mix: 0.6,
            colormap_gain: 2.2,
            ambient: 0.55,
            relief: 1.0,
            sun: [-0.45, -0.45, 0.77],
            flip_normal_y: false,
            desaturate: 0.7,
            political_gain: 1.5,
            water_desaturate: 0.35,
            base_tint: 0.4,
            edge_tint: 0.7,
            edge_width: 50.0,
            edge_lift: 0.3,
            owner_gain: 0.8,
            glow_tint: 0.7,
            glow_width: 35.0,
            water_gain: 1.0,
            shore_width: 30.0,
            shore_light: 0.0,
            shore_color: [0.43, 0.59, 0.75],
            country_px: 10.0,
            state_px: 8.0,
            province_px: 3.0,
            sea_px: 3.0,
            sea_region_px: 6.0,
            sea_province_strength: 0.25,
            line_strength: 1.0,
            river_color: [0.5, 0.62, 0.74],
            river_strength: 0.45,
            river_width: 2.2,
            river_width_tier: 0.6,
            province_strength: 0.55,
            state_strength: 1.0,
            glow_lift: 0.35,
            political_cast: [0.92, 0.97, 1.08],
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookRequest {
    pub region: Region,
    pub out_width: u32,
    pub out_height: u32,
    /// `terrain` or `political`.
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub files: Files,
    /// `[terrain.bmp index, atlas texture]` from `common/terrain`.
    #[serde(default)]
    pub terrain_textures: Vec<[i32; 2]>,
    /// `[province id, kind (0 land, 1 sea, 2 lake), state id or -1, owner index or -1, strategic
    /// region id or -1]`.
    pub provinces: Vec<[i64; 5]>,
    /// Owner colours, indexed by the owner index of `provinces`.
    #[serde(default)]
    pub owners: Vec<[u8; 3]>,
    /// Little-endian i32 province ids of the box and `margin` map pixels around it, row by row
    /// from its top-left; `-1` outside the map.
    pub ids_file: String,
    pub margin: u32,
    #[serde(default)]
    pub tune: Tune,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LookReport {
    pub schema: &'static str,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub missing: Vec<String>,
    pub not_drawn: Vec<&'static str>,
}

struct Rgb8 {
    width: u32,
    height: u32,
    px: Vec<u8>,
}

fn load_dds(path: &str) -> Result<Image, String> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    dds::decode(&bytes, 120_000_000).map(|d| d.image).map_err(|e| format!("cannot decode {path}: {}", e.message))
}

fn load_bmp(path: &str) -> Result<BmpImage, String> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    BmpImage::decode(&bytes).map_err(|e| format!("cannot decode {path}: {e:?}"))
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Smooth (cubic B-spline) sample of an RGBA image, so a coarse texture magnified many times
/// shows no square texels.
fn smooth_sample(img: &Image, u: f32, v: f32) -> [f32; 4] {
    let (w, h) = (img.width as i64, img.height as i64);
    let (x, y) = (u - 0.5, v - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (wx, wy) = (spline(x - x0), spline(y - y0));
    let (ix, iy) = (x0 as i64, y0 as i64);
    let mut out = [0.0_f32; 4];
    for j in 0..4 {
        for i in 0..4 {
            let weight = wx[i] * wy[j];
            let px = ((iy + j as i64 - 1).clamp(0, h - 1) * w + (ix + i as i64 - 1).clamp(0, w - 1)) * 4;
            for k in 0..4 {
                out[k] += weight * f32::from(img.rgba[px as usize + k]) / 255.0;
            }
        }
    }
    out
}

/// Cubic B-spline weights of the four samples around a coordinate; `f` is the fraction.
fn spline(f: f32) -> [f32; 4] {
    let f2 = f * f;
    let f3 = f2 * f;
    [(1.0 - f).powi(3) / 6.0, (3.0 * f3 - 6.0 * f2 + 4.0) / 6.0, (-3.0 * f3 + 3.0 * f2 + 3.0 * f + 1.0) / 6.0, f3 / 6.0]
}

/// The distance, in map pixels, at which a cubic B-spline smoothed step between two classes has
/// the vote difference `g`. A lookup table of 256 entries, `g` from 0 to 1.
fn step_inverse() -> Vec<f32> {
    let integral =
        |x: f32| -> f32 { if x <= 1.0 { (4.0 * x - 2.0 * x.powi(3) + 0.75 * x.powi(4)) / 6.0 } else { 0.458_333 + (1.0 - (2.0 - x).powi(4)) / 24.0 } };
    (0..=256)
        .map(|i| {
            let g = i as f32 / 256.0;
            let (mut lo, mut hi) = (0.0_f32, 2.0_f32);
            for _ in 0..24 {
                let mid = (lo + hi) / 2.0;
                if 2.0 * integral(mid) < g {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            (lo + hi) / 2.0
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Votes {
    n: usize,
    id: [i32; 16],
    w: [f32; 16],
}

impl Votes {
    fn new() -> Votes {
        Votes { n: 0, id: [0; 16], w: [0.0; 16] }
    }
    fn add(&mut self, id: i32, w: f32) {
        for i in 0..self.n {
            if self.id[i] == id {
                self.w[i] += w;
                return;
            }
        }
        if self.n < 16 {
            self.id[self.n] = id;
            self.w[self.n] = w;
            self.n += 1;
        }
    }
    /// The two strongest classes and their weights.
    fn top2(&self) -> (i32, f32, i32, f32) {
        let (mut a, mut wa, mut b, mut wb) = (i32::MIN, 0.0, i32::MIN, 0.0);
        for i in 0..self.n {
            if self.w[i] > wa {
                (b, wb) = (a, wa);
                (a, wa) = (self.id[i], self.w[i]);
            } else if self.w[i] > wb {
                (b, wb) = (self.id[i], self.w[i]);
            }
        }
        (a, wa, b, wb)
    }
}

/// Distance transform with a label: the chamfer 3-4 approximation, carrying the label of the
/// nearest source. Sources start at half a pixel, the distance from a pixel centre to the edge
/// between two pixels.
fn chamfer(width: usize, height: usize, sources: &[(f32, i32)]) -> (Vec<f32>, Vec<i32>) {
    let mut dist: Vec<f32> = sources.iter().map(|s| s.0).collect();
    let mut label: Vec<i32> = sources.iter().map(|s| s.1).collect();
    let relax = |dist: &mut Vec<f32>, label: &mut Vec<i32>, i: usize, j: usize, cost: f32| {
        let candidate = dist[j] + cost;
        if candidate < dist[i] {
            dist[i] = candidate;
            label[i] = label[j];
        }
    };
    for y in 0..height {
        for x in 0..width {
            let i = y * width + x;
            if x > 0 {
                relax(&mut dist, &mut label, i, i - 1, 1.0);
            }
            if y > 0 {
                relax(&mut dist, &mut label, i, i - width, 1.0);
                if x > 0 {
                    relax(&mut dist, &mut label, i, i - width - 1, 1.414);
                }
                if x + 1 < width {
                    relax(&mut dist, &mut label, i, i - width + 1, 1.414);
                }
            }
        }
    }
    for y in (0..height).rev() {
        for x in (0..width).rev() {
            let i = y * width + x;
            if x + 1 < width {
                relax(&mut dist, &mut label, i, i + 1, 1.0);
            }
            if y + 1 < height {
                relax(&mut dist, &mut label, i, i + width, 1.0);
                if x + 1 < width {
                    relax(&mut dist, &mut label, i, i + width + 1, 1.414);
                }
                if x > 0 {
                    relax(&mut dist, &mut label, i, i + width - 1, 1.414);
                }
            }
        }
    }
    (dist, label)
}

/// A border profile: the alpha and colour across the line, from the game's border texture.
struct Profile {
    rows: Vec<[f32; 4]>,
}

impl Profile {
    fn from_image(img: &Image) -> Profile {
        let rows = (0..img.height)
            .map(|y| {
                let mut sum = [0.0_f32; 4];
                let mut alpha_weighted = [0.0_f32; 3];
                for x in 0..img.width {
                    let i = ((y * img.width + x) * 4) as usize;
                    let a = f32::from(img.rgba[i + 3]) / 255.0;
                    for k in 0..3 {
                        alpha_weighted[k] += f32::from(img.rgba[i + k]) / 255.0 * a;
                    }
                    sum[3] += a;
                }
                let n = img.width as f32;
                let a = sum[3];
                let colour = if a > 0.0 { [alpha_weighted[0] / a, alpha_weighted[1] / a, alpha_weighted[2] / a] } else { [0.0; 3] };
                [colour[0], colour[1], colour[2], a / n]
            })
            .collect();
        Profile { rows }
    }
    /// Colour and alpha at `v` from 0 to 1 across the line.
    fn at(&self, v: f32) -> [f32; 4] {
        if self.rows.is_empty() || !(0.0..=1.0).contains(&v) {
            return [0.0; 4];
        }
        let p = v * self.rows.len() as f32 - 0.5;
        let i0 = p.floor();
        let f = p - i0;
        let at = |i: f32| self.rows[(i.max(0.0) as usize).min(self.rows.len() - 1)];
        let (a, b) = (at(i0), at(i0 + 1.0));
        [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f, a[3] + (b[3] - a[3]) * f]
    }
}

struct Ctx {
    region: Region,
    margin: i64,
    gw: usize,
    gh: usize,
    /// Province id, kind, state class, owner class of the padded grid.
    prov: Vec<i32>,
    kind: Vec<u8>,
    state: Vec<i32>,
    owner: Vec<i32>,
    sea_zone: Vec<i32>,
    owners: Vec<[u8; 3]>,
    tune: Tune,
    political: bool,
    scale: f32,
    terrain: Option<BmpImage>,
    terrain_texture: Vec<i32>,
    rivers: Option<BmpImage>,
    normals: Option<Rgb8>,
    colormap: Option<Image>,
    water: Option<Image>,
    atlas: Vec<Image>,
    country: Option<Profile>,
    state_line: Option<Profile>,
    province: Option<Profile>,
    sea: Option<Profile>,
    sea_region: Option<Profile>,
    inv: Vec<f32>,
    edge_dist: Vec<f32>,
    edge_label: Vec<i32>,
    coast_dist: Vec<f32>,
}

impl Ctx {
    fn grid_index(&self, ix: i64, iy: i64) -> usize {
        let x = (ix - (i64::from(self.region.x) - self.margin)).clamp(0, self.gw as i64 - 1) as usize;
        let y = (iy - (i64::from(self.region.y) - self.margin)).clamp(0, self.gh as i64 - 1) as usize;
        y * self.gw + x
    }

    fn grid_bilinear(&self, data: &[f32], mx: f32, my: f32) -> f32 {
        let (x, y) = (mx - 0.5, my - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (ix, iy) = (x0 as i64, y0 as i64);
        let g = |dx: i64, dy: i64| data[self.grid_index(ix + dx, iy + dy)];
        let top = g(0, 0) + (g(1, 0) - g(0, 0)) * fx;
        let bottom = g(0, 1) + (g(1, 1) - g(0, 1)) * fx;
        top + (bottom - top) * fy
    }

    fn terrain_index(&self, ix: i64, iy: i64) -> i32 {
        match &self.terrain {
            Some(t) => {
                let x = ix.clamp(0, i64::from(t.width) - 1) as u32;
                let y = iy.clamp(0, i64::from(t.height) - 1) as u32;
                i32::from(t.palette_index_at(x, y))
            }
            None => 1,
        }
    }

    fn texture_for(&self, index: i32) -> i32 {
        self.terrain_texture.get(index as usize).copied().filter(|t| *t >= 0).unwrap_or(1)
    }

    /// The ground detail at a map position: the atlas texture of each of the four nearest
    /// terrain pixels, weighted bilinearly, tiled by `tile_period`.
    fn detail(&self, mx: f32, my: f32) -> [f32; 3] {
        if self.atlas.is_empty() {
            return [0.5, 0.55, 0.4];
        }
        let (x, y) = (mx - 0.5, my - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (ix, iy) = (x0 as i64, y0 as i64);
        let samples = [
            (self.terrain_index(ix, iy), (1.0 - fx) * (1.0 - fy)),
            (self.terrain_index(ix + 1, iy), fx * (1.0 - fy)),
            (self.terrain_index(ix, iy + 1), (1.0 - fx) * fy),
            (self.terrain_index(ix + 1, iy + 1), fx * fy),
        ];
        let period = self.tune.tile_period.max(1.0);
        let texels_per_pixel = 512.0 / (period * self.scale);
        let level = if texels_per_pixel <= 1.5 || self.atlas.len() < 2 {
            0
        } else if texels_per_pixel <= 3.0 || self.atlas.len() < 3 {
            1
        } else {
            2
        };
        let atlas = &self.atlas[level];
        let tile = (atlas.width / 4) as f32;
        let (tu, tv) = ((mx / period).rem_euclid(1.0) * tile, (my / period).rem_euclid(1.0) * tile);
        let mut out = [0.0_f32; 3];
        let mut total = 0.0;
        let mut seen: [(i32, [f32; 3]); 4] = [(-1, [0.0; 3]); 4];
        for (n, (index, weight)) in samples.iter().enumerate() {
            if *weight <= 0.0 {
                continue;
            }
            let texture = self.texture_for(*index);
            let colour = match seen.iter().take(n).find(|s| s.0 == texture) {
                Some(s) => s.1,
                None => {
                    let t = texture.clamp(0, 15) as u32;
                    let (col, row) = ((t % 4) as f32, (t / 4) as f32);
                    // Wrap inside the tile, so a tile never bleeds into its neighbour.
                    let (u, v) = (tu - 0.5, tv - 0.5);
                    let (u0, v0) = (u.floor(), v.floor());
                    let (fu, fv) = (u - u0, v - v0);
                    let wrap = |i: f32| (i.rem_euclid(tile)) as u32;
                    let px = |i: f32, j: f32| -> [f32; 3] {
                        let (xx, yy) = (col as u32 * tile as u32 + wrap(i), row as u32 * tile as u32 + wrap(j));
                        let k = ((yy * atlas.width + xx) * 4) as usize;
                        [f32::from(atlas.rgba[k]), f32::from(atlas.rgba[k + 1]), f32::from(atlas.rgba[k + 2])]
                    };
                    let (a, b, c, d) = (px(u0, v0), px(u0 + 1.0, v0), px(u0, v0 + 1.0), px(u0 + 1.0, v0 + 1.0));
                    let mut mixed = [0.0; 3];
                    for k in 0..3 {
                        let top = a[k] + (b[k] - a[k]) * fu;
                        let bottom = c[k] + (d[k] - c[k]) * fu;
                        mixed[k] = (top + (bottom - top) * fv) / 255.0;
                    }
                    mixed
                }
            };
            seen[n] = (texture, colour);
            for k in 0..3 {
                out[k] += colour[k] * weight;
            }
            total += weight;
        }
        if total > 0.0 { [out[0] / total, out[1] / total, out[2] / total] } else { [0.5, 0.55, 0.4] }
    }

    fn relief_shade(&self, mx: f32, my: f32) -> f32 {
        let Some(n) = &self.normals else { return 1.0 };
        // The normal map is half the resolution of the province map.
        let (u, v) = (mx * n.width as f32 / (self.map_width()), my * n.height as f32 / (self.map_height()));
        let (x, y) = (u - 0.5, v - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |ix: i64, iy: i64| -> [f32; 3] {
            let xx = ix.clamp(0, i64::from(n.width) - 1) as usize;
            let yy = iy.clamp(0, i64::from(n.height) - 1) as usize;
            let i = (yy * n.width as usize + xx) * 3;
            [f32::from(n.px[i]), f32::from(n.px[i + 1]), f32::from(n.px[i + 2])]
        };
        let (ix, iy) = (x0 as i64, y0 as i64);
        let (a, b, c, d) = (at(ix, iy), at(ix + 1, iy), at(ix, iy + 1), at(ix + 1, iy + 1));
        let mut m = [0.0_f32; 3];
        for k in 0..3 {
            let top = a[k] + (b[k] - a[k]) * fx;
            let bottom = c[k] + (d[k] - c[k]) * fx;
            m[k] = (top + (bottom - top) * fy) / 127.5 - 1.0;
        }
        if self.tune.flip_normal_y {
            m[1] = -m[1];
        }
        let len = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt().max(1e-4);
        let s = self.tune.sun;
        let sl = (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt();
        let light = |nx: f32, ny: f32, nz: f32| (nx * s[0] + ny * s[1] + nz * s[2]) / sl;
        let lit = light(m[0] / len, m[1] / len, m[2] / len).max(0.0);
        let flat = light(0.0, 0.0, 1.0).max(0.0);
        let a = self.tune.ambient;
        let shade = (a + (1.0 - a) * lit) / (a + (1.0 - a) * flat);
        1.0 + (shade - 1.0) * self.tune.relief
    }

    fn map_width(&self) -> f32 {
        self.terrain.as_ref().map_or(5632.0, |t| t.width as f32)
    }
    fn map_height(&self) -> f32 {
        self.terrain.as_ref().map_or(2048.0, |t| t.height as f32)
    }

    fn river_value(&self, ix: i64, iy: i64) -> f32 {
        match &self.rivers {
            Some(r) if ix >= 0 && iy >= 0 && ix < i64::from(r.width) && iy < i64::from(r.height) => {
                let i = r.palette_index_at(ix as u32, iy as u32);
                if i <= 11 { 1.0 + 0.25 * f32::from(i.saturating_sub(3)) } else { 0.0 }
            }
            _ => 0.0,
        }
    }

    fn pixel(&self, ox: u32, oy: u32) -> [u8; 4] {
        let t = &self.tune;
        let r = self.region;
        let mx = r.x as f32 + (ox as f32 + 0.5) / self.scale;
        let my = r.y as f32 + (oy as f32 + 0.5) / self.scale;
        // Class votes over the 4 by 4 neighbourhood, smoothed by the cubic B-spline.
        let (x, y) = (mx - 0.5, my - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (wx, wy) = (spline(x - x0), spline(y - y0));
        let (ix, iy) = (x0 as i64, y0 as i64);
        let (mut vp, mut vs, mut vo, mut vr) = (Votes::new(), Votes::new(), Votes::new(), Votes::new());
        let mut water = 0.0_f32;
        let mut kinds_by_prov: [(i32, u8); 16] = [(0, 0); 16];
        let mut nk = 0;
        for j in 0..4 {
            for i in 0..4 {
                let w = wx[i] * wy[j];
                let g = self.grid_index(ix + i as i64 - 1, iy + j as i64 - 1);
                vp.add(self.prov[g], w);
                vs.add(self.state[g], w);
                vo.add(self.owner[g], w);
                vr.add(self.sea_zone[g], w);
                if self.kind[g] != 0 {
                    water += w;
                }
                if !kinds_by_prov[..nk].iter().any(|k| k.0 == self.prov[g]) && nk < 16 {
                    kinds_by_prov[nk] = (self.prov[g], self.kind[g]);
                    nk += 1;
                }
            }
        }
        let kind_of = |p: i32| kinds_by_prov[..nk].iter().find(|k| k.0 == p).map_or(1, |k| k.1);
        let water_alpha = smoothstep(0.35, 0.65, water);

        // Land.
        let mut land = [0.4, 0.45, 0.3];
        if water_alpha < 1.0 {
            let detail = self.detail(mx, my);
            let cm = self.colormap.as_ref().map(|c| {
                let (u, v) = (mx * c.width as f32 / self.map_width(), my * c.height as f32 / self.map_height());
                smooth_sample(c, u, v)
            });
            let base = cm.map_or([0.3, 0.35, 0.2], |c| [c[0], c[1], c[2]]);
            let k = t.colormap_mix;
            for c in 0..3 {
                let tint = (1.0 - k) + k * (base[c] * t.colormap_gain).min(1.6);
                land[c] = detail[c] * tint;
            }
            let shade = self.relief_shade(mx, my);
            for c in land.iter_mut() {
                *c = (*c * shade).clamp(0.0, 1.0);
            }
            if self.political {
                let grey = 0.3 * land[0] + 0.59 * land[1] + 0.11 * land[2];
                land = lerp3(land, [grey; 3], t.desaturate);
                for (c, cast) in land.iter_mut().zip(t.political_cast) {
                    *c = (*c * t.political_gain * cast).clamp(0.0, 1.0);
                }
            }
        }

        // Water.
        let mut sea = [0.15, 0.25, 0.4];
        if water_alpha > 0.0 {
            if let Some(w) = &self.water {
                let (u, v) = (mx * w.width as f32 / self.map_width(), my * w.height as f32 / self.map_height());
                let c = smooth_sample(w, u, v);
                sea = [c[0] * t.water_gain, c[1] * t.water_gain, c[2] * t.water_gain];
            }
            let d = self.grid_bilinear(&self.coast_dist, mx, my) * self.scale;
            let shore = (-d / t.shore_width.max(0.1)).exp() * t.shore_light;
            sea = lerp3(sea, t.shore_color, shore.clamp(0.0, 1.0));
        }

        // Political tint, glow and ownership.
        if self.political {
            let grey = 0.3 * sea[0] + 0.59 * sea[1] + 0.11 * sea[2];
            sea = lerp3(sea, [grey; 3], t.water_desaturate);
            let (o1, w1, _, _) = vo.top2();
            let _ = w1;
            // The bands keep their width on the screen, as the game's do: widths are in output pixels.
            let d_edge = self.grid_bilinear(&self.edge_dist, mx, my) * self.scale;
            if water_alpha < 1.0 && o1 >= 0 {
                if let Some(c) = self.owners.get(o1 as usize) {
                    let color = [f32::from(c[0]) / 255.0, f32::from(c[1]) / 255.0, f32::from(c[2]) / 255.0];
                    // The interior keeps the ground's own light and takes the owner's hue; a
                    // band along the owner's edge takes its colour, lifted.
                    // The owner's colour, less saturated, as bright as the ground under it.
                    let flat = 0.3 * color[0] + 0.59 * color[1] + 0.11 * color[2];
                    let owner = lerp3(color, [flat; 3], 0.45);
                    let luma = (0.3 * land[0] + 0.59 * land[1] + 0.11 * land[2]) * 2.0 * t.owner_gain;
                    let tinted = [(owner[0] * luma).min(1.0), (owner[1] * luma).min(1.0), (owner[2] * luma).min(1.0)];
                    land = lerp3(land, tinted, t.base_tint.clamp(0.0, 1.0));
                    let lifted = lerp3(color, [1.0; 3], t.edge_lift);
                    let band = t.edge_tint * (1.0 - smoothstep(0.0, t.edge_width.max(0.1), d_edge));
                    land = lerp3(land, lifted, band.clamp(0.0, 1.0));
                }
            }
            if water_alpha > 0.0 {
                let g = self.edge_label[self.grid_index(mx.floor() as i64, my.floor() as i64)];
                if g >= 0 {
                    if let Some(c) = self.owners.get(g as usize) {
                        let color = [f32::from(c[0]) / 255.0, f32::from(c[1]) / 255.0, f32::from(c[2]) / 255.0];
                        let color = lerp3(color, [1.0; 3], t.glow_lift);
                        let cov = t.glow_tint * (-d_edge / t.glow_width.max(0.1)).exp();
                        sea = lerp3(sea, color, cov.clamp(0.0, 1.0));
                    }
                }
            }
        }

        let mut col = lerp3(land, sea, water_alpha);

        // Rivers on land: a line of constant width on the screen, wider for the wider classes.
        if self.rivers.is_some() && water_alpha < 0.5 {
            let (mut mask, mut tier) = (0.0_f32, 0.0_f32);
            for j in 0..4 {
                for i in 0..4 {
                    let value = self.river_value(ix + i as i64 - 1, iy + j as i64 - 1);
                    if value > 0.0 {
                        let w = wx[i] * wy[j];
                        mask += w;
                        tier += w * (value - 1.0) * 4.0;
                    }
                }
            }
            if mask > 0.02 {
                let half = 0.5 * (t.river_width + t.river_width_tier * (tier / mask)) / self.scale;
                // Mask value of a one pixel line at the distance `half` from its centre.
                let d = half.min(1.9);
                let edge = if d < 1.0 { 2.0 / 3.0 - d * d + d * d * d / 2.0 } else { (2.0 - d).powi(3) / 6.0 };
                let cover = smoothstep(edge - 0.05, edge + 0.05, mask) * t.river_strength;
                col = lerp3(col, t.river_color, cover);
            }
        }

        // Borders, province below state below country.
        let line = |profile: &Option<Profile>, width_px: f32, g: f32| -> Option<[f32; 4]> {
            let profile = profile.as_ref()?;
            let index = ((g.clamp(0.0, 1.0) * 256.0) as usize).min(256);
            let dist_px = self.inv[index] * self.scale;
            let v = 0.5 + dist_px / width_px.max(0.5);
            let p = profile.at(v);
            (p[3] > 0.0).then_some(p)
        };
        let paint = |profile: Option<[f32; 4]>, fade: f32, col: &mut [f32; 3]| {
            if let Some(p) = profile {
                let a = (p[3] * t.line_strength * fade).clamp(0.0, 1.0);
                *col = lerp3(*col, [p[0], p[1], p[2]], a);
            }
        };
        let (p1, wp1, p2, wp2) = vp.top2();
        if p2 != i32::MIN && p1 != p2 {
            let (k1, k2) = (kind_of(p1), kind_of(p2));
            if k1 == 0 && k2 == 0 {
                paint(line(&self.province, t.province_px, wp1 - wp2), (1.0 - water_alpha) * t.province_strength, &mut col);
            } else if k1 != 0 && k2 != 0 {
                paint(line(&self.sea, t.sea_px, wp1 - wp2), water_alpha * t.sea_province_strength, &mut col);
            }
        }
        let (r1, wr1, r2, wr2) = vr.top2();
        if r2 != i32::MIN && r1 != r2 && r1 >= 0 && r2 >= 0 {
            paint(line(&self.sea_region, t.sea_region_px, wr1 - wr2), water_alpha, &mut col);
        }
        let (s1, ws1, s2, ws2) = vs.top2();
        if s2 != i32::MIN && s1 != s2 && s1 != -1 && s2 != -1 {
            paint(line(&self.state_line, t.state_px, ws1 - ws2), (1.0 - water_alpha) * t.state_strength, &mut col);
        }
        let (c1, wc1, c2, wc2) = vo.top2();
        if c2 != i32::MIN && c1 != c2 && c1 != -1 && c2 != -1 {
            paint(line(&self.country, t.country_px, wc1 - wc2), 1.0 - water_alpha, &mut col);
        }

        [
            (col[0] * 255.0).round().clamp(0.0, 255.0) as u8,
            (col[1] * 255.0).round().clamp(0.0, 255.0) as u8,
            (col[2] * 255.0).round().clamp(0.0, 255.0) as u8,
            255,
        ]
    }
}

/// Whether the heightmap puts the pixel of the padded grid under the sea level.
fn below_sea(heights: &Option<BmpImage>, sea_level: f32, gx: usize, gy: usize, region: Region, margin: i64) -> bool {
    let Some(h) = heights else { return false };
    let x = i64::from(region.x) - margin + gx as i64;
    let y = i64::from(region.y) - margin + gy as i64;
    if x < 0 || y < 0 || x >= i64::from(h.width) || y >= i64::from(h.height) {
        return false;
    }
    f32::from(h.palette_index_at(x as u32, y as u32)) < sea_level
}

fn optional<T>(label: &str, path: &Option<String>, missing: &mut Vec<String>, load: impl Fn(&str) -> Result<T, String>) -> Option<T> {
    let path = path.as_ref()?;
    match load(path) {
        Ok(v) => Some(v),
        Err(e) => {
            missing.push(format!("{label}: {e}"));
            None
        }
    }
}

/// Renders the request to a PNG.
pub fn render(request: &LookRequest) -> Result<(Vec<u8>, LookReport), String> {
    let r = request.region;
    if r.width == 0 || r.height == 0 || request.out_width == 0 || request.out_height == 0 {
        return Err("the look render needs a box and an output size above zero".to_string());
    }
    if u64::from(request.out_width) * u64::from(request.out_height) > 40_000_000 {
        return Err("the look render output is limited to 40 million pixels".to_string());
    }
    let margin = i64::from(request.margin);
    let (gw, gh) = (r.width as usize + 2 * margin as usize, r.height as usize + 2 * margin as usize);
    let ids_bytes = fs::read(&request.ids_file).map_err(|e| format!("cannot read {}: {e}", request.ids_file))?;
    if ids_bytes.len() != gw * gh * 4 {
        return Err(format!("the province ids hold {} bytes, expected {}", ids_bytes.len(), gw * gh * 4));
    }
    let prov: Vec<i32> = ids_bytes.chunks_exact(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    let max_id = request.provinces.iter().map(|p| p[0]).max().unwrap_or(0).max(0) as usize;
    let mut table: Vec<Option<[i64; 5]>> = vec![None; max_id + 1];
    for p in &request.provinces {
        if p[0] >= 0 {
            table[p[0] as usize] = Some(*p);
        }
    }
    let row = |id: i32| -> Option<[i64; 5]> { if id < 0 { None } else { table.get(id as usize).copied().flatten() } };
    let mut missing = Vec::new();
    let heights = optional("heights", &request.files.heights, &mut missing, load_bmp);
    let mut kind = vec![1_u8; gw * gh];
    let mut state = vec![-1_i32; gw * gh];
    let mut owner = vec![-1_i32; gw * gh];
    let mut region = vec![-1_i32; gw * gh];
    for (i, id) in prov.iter().enumerate() {
        match row(*id) {
            Some(p) if p[1] == 0 && !below_sea(&heights, request.tune.sea_level, i % gw, i / gw, r, margin) => {
                kind[i] = 0;
                state[i] = if p[2] >= 0 { p[2] as i32 } else { -2 };
                owner[i] = if p[3] >= 0 { p[3] as i32 } else { -2 };
            }
            Some(p) => {
                kind[i] = if p[1] == 2 { 2 } else { 1 };
                region[i] = p[4] as i32;
            }
            None => kind[i] = 1,
        }
    }

    let terrain = optional("terrain", &request.files.terrain, &mut missing, load_bmp);
    let rivers = optional("rivers", &request.files.rivers, &mut missing, load_bmp);
    let normals = optional("normals", &request.files.normals, &mut missing, |p| {
        let b = load_bmp(p)?;
        if b.bits_per_pixel != 24 {
            return Err("the world normal map is not 24-bit".to_string());
        }
        let mut px = Vec::with_capacity((b.width * b.height * 3) as usize);
        for y in 0..b.height {
            for x in 0..b.width {
                let c = b.rgb_at(x, y).map_err(|e| format!("{e:?}"))?;
                px.extend_from_slice(&[c.r, c.g, c.b]);
            }
        }
        Ok(Rgb8 { width: b.width, height: b.height, px })
    });
    let colormap = optional("colormap", &request.files.colormap, &mut missing, load_dds);
    let water = optional("water", &request.files.water, &mut missing, load_dds);
    let mut atlas = Vec::new();
    for (i, path) in request.files.atlas.iter().enumerate() {
        if let Some(a) = optional(&format!("atlas{i}"), &Some(path.clone()), &mut missing, load_dds) {
            atlas.push(a);
        }
    }
    if atlas.is_empty() {
        missing.push("atlas: no ground texture could be read, the ground is a flat colour".to_string());
    }
    let profile = |label: &str, path: &Option<String>, missing: &mut Vec<String>| optional(label, path, missing, load_dds).map(|i| Profile::from_image(&i));
    let country = profile("border_country", &request.files.border_country, &mut missing);
    let state_line = profile("border_state", &request.files.border_state, &mut missing);
    let province = profile("border_province", &request.files.border_province, &mut missing);
    let sea = profile("border_sea", &request.files.border_sea, &mut missing);
    let sea_region = profile("border_sea_region", &request.files.border_sea_region, &mut missing);

    let mut terrain_texture = vec![-1_i32; 256];
    for [index, texture] in &request.terrain_textures {
        if (0..256).contains(index) {
            terrain_texture[*index as usize] = *texture;
        }
    }

    // Distance fields over the padded grid: to the nearest owner edge (with the owner of the
    // land side as label) and to the coast.
    let at = |x: usize, y: usize| y * gw + x;
    let mut edge_sources = vec![(f32::INFINITY, -1_i32); gw * gh];
    let mut coast_sources = vec![(f32::INFINITY, -1_i32); gw * gh];
    for y in 0..gh {
        for x in 0..gw {
            let i = at(x, y);
            let mut neighbours = [usize::MAX; 4];
            if x > 0 {
                neighbours[0] = at(x - 1, y);
            }
            if x + 1 < gw {
                neighbours[1] = at(x + 1, y);
            }
            if y > 0 {
                neighbours[2] = at(x, y - 1);
            }
            if y + 1 < gh {
                neighbours[3] = at(x, y + 1);
            }
            for q in neighbours.into_iter().filter(|q| *q != usize::MAX) {
                if (kind[q] == 0) != (kind[i] == 0) {
                    coast_sources[i] = (0.5, -1);
                }
                if owner[q] != owner[i] {
                    if owner[i] >= 0 {
                        edge_sources[i] = (0.5, owner[i]);
                    } else if owner[i] == -1 && owner[q] >= 0 {
                        edge_sources[i] = (0.5, owner[q]);
                    }
                }
            }
        }
    }
    let (edge_dist, edge_label) = chamfer(gw, gh, &edge_sources);
    let (coast_dist, _) = chamfer(gw, gh, &coast_sources);

    let scale = request.out_width as f32 / r.width as f32;
    let ctx = Ctx {
        region: r,
        margin,
        gw,
        gh,
        prov,
        kind,
        state,
        owner,
        sea_zone: region,
        owners: request.owners.clone(),
        tune: request.tune.clone(),
        political: request.mode == "political",
        scale,
        terrain,
        terrain_texture,
        rivers,
        normals,
        colormap,
        water,
        atlas,
        country,
        state_line,
        province,
        sea,
        sea_region,
        inv: step_inverse(),
        edge_dist,
        edge_label,
        coast_dist,
    };

    let (w, h) = (request.out_width, request.out_height);
    let mut rgba = vec![0_u8; w as usize * h as usize * 4];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
    let rows_per = (h as usize).div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (chunk_index, chunk) in rgba.chunks_mut(rows_per * w as usize * 4).enumerate() {
            let ctx = &ctx;
            scope.spawn(move || {
                for (k, px) in chunk.chunks_exact_mut(4).enumerate() {
                    let index = chunk_index * rows_per * w as usize + k;
                    let (ox, oy) = ((index % w as usize) as u32, (index / w as usize) as u32);
                    px.copy_from_slice(&ctx.pixel(ox, oy));
                }
            });
        }
    });
    let png = pngio::encode(&Image { width: w, height: h, rgba }, false);
    Ok((png, LookReport { schema: RESPONSE_SCHEMA, width: w, height: h, scale, missing, not_drawn: NOT_DRAWN.to_vec() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An uncompressed 32-bit DDS of one colour per row of `rows` (each row `width` pixels wide).
    fn dds_rows(width: u32, rows: &[[u8; 4]]) -> Vec<u8> {
        let height = rows.len() as u32;
        let mut out = b"DDS ".to_vec();
        let mut words = vec![0_u32; 31];
        words[0] = 124;
        words[1] = 0x100f;
        words[2] = height;
        words[3] = width;
        words[4] = width * 4;
        words[18] = 32;
        words[19] = 0x41;
        words[21] = 32;
        words[22] = 0x00ff_0000;
        words[23] = 0x0000_ff00;
        words[24] = 0x0000_00ff;
        words[25] = 0xff00_0000;
        words[26] = 0x1000;
        for w in words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        for row in rows {
            for _ in 0..width {
                out.extend_from_slice(&[row[2], row[1], row[0], row[3]]);
            }
        }
        out
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hoi4-look-test-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch folder");
        dir
    }

    /// A 32 by 16 box: land provinces 1 and 3 in the left half (states 10 and 11), sea province 2 in
    /// the right half.
    fn request(dir: &std::path::Path) -> LookRequest {
        let (w, h, m) = (32_usize, 16_usize, 12_usize);
        let mut ids = Vec::new();
        for y in 0..h + 2 * m {
            for x in 0..w + 2 * m {
                let (mx, my) = (x as i64 - m as i64, y as i64 - m as i64);
                let id: i32 = if mx < 0 || my < 0 || mx >= w as i64 || my >= h as i64 {
                    -1
                } else if mx >= 16 {
                    2
                } else if my < 8 {
                    1
                } else {
                    3
                };
                ids.extend_from_slice(&id.to_le_bytes());
            }
        }
        fs::write(dir.join("ids.bin"), ids).expect("ids");
        // The atlas: 16 by 16, 4 tiles of 4 pixels a row; tile 1 is orange, the rest grey.
        let mut atlas_rows = Vec::new();
        for y in 0..16 {
            atlas_rows.push(if (4..8).contains(&(y % 16)) && y < 4 { [200, 100, 50, 255] } else { [90, 90, 90, 255] });
        }
        let mut atlas = dds_rows(16, &atlas_rows);
        // Paint tile 1 (column 1, row 0) orange: rewrite the pixels of rows 0..4, columns 4..8.
        let data_start = 4 + 124;
        for y in 0..4_usize {
            for x in 4..8_usize {
                let at = data_start + (y * 16 + x) * 4;
                atlas[at..at + 4].copy_from_slice(&[50, 100, 200, 255]);
            }
        }
        fs::write(dir.join("atlas0.dds"), atlas).expect("atlas");
        fs::write(dir.join("colormap.dds"), dds_rows(4, &[[128, 128, 128, 0]; 4])).expect("colormap");
        fs::write(dir.join("water.dds"), dds_rows(4, &[[10, 20, 200, 255]; 4])).expect("water");
        // A border profile: opaque black in the middle rows only.
        let mut line = Vec::new();
        for y in 0..8 {
            line.push(if (2..6).contains(&y) { [0, 0, 0, 255] } else { [0, 0, 0, 0] });
        }
        fs::write(dir.join("line.dds"), dds_rows(4, &line)).expect("line");
        let path = |name: &str| Some(dir.join(name).to_string_lossy().into_owned());
        LookRequest {
            region: Region { x: 0, y: 0, width: w as u32, height: h as u32 },
            out_width: 128,
            out_height: 64,
            mode: "terrain".to_string(),
            files: Files {
                colormap: path("colormap.dds"),
                water: path("water.dds"),
                atlas: vec![path("atlas0.dds").expect("atlas path")],
                border_province: path("line.dds"),
                border_state: path("line.dds"),
                ..Files::default()
            },
            terrain_textures: vec![[0, 1]],
            provinces: vec![[1, 0, 10, -1, -1], [3, 0, 11, -1, -1], [2, 1, -1, -1, -1]],
            owners: vec![],
            ids_file: dir.join("ids.bin").to_string_lossy().into_owned(),
            margin: m as u32,
            tune: Tune { line_strength: 1.0, ..Tune::default() },
        }
    }

    fn decode(png: &[u8]) -> Image {
        pngio::decode(png, 1_000_000).expect("png").image
    }

    fn at(image: &Image, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * image.width + x) * 4) as usize;
        [image.rgba[i], image.rgba[i + 1], image.rgba[i + 2]]
    }

    #[test]
    fn ground_water_and_borders_take_the_pixels_of_the_textures() {
        let dir = scratch("basic");
        let (png, report) = render(&request(&dir)).expect("render");
        let image = decode(&png);
        assert_eq!((image.width, image.height), (128, 64));
        assert_eq!(report.scale, 4.0);
        assert!(report.not_drawn.iter().any(|line| line.contains("weather")));
        // Land far from every border: the orange tile (200, 100, 50) lit by the colormap grey.
        let land = at(&image, 20, 8);
        assert!(land[0] > land[1] && land[1] > land[2], "land is orange, got {land:?}");
        // Sea far from the coast: the water colormap, not tinted by land.
        let sea = at(&image, 120, 32);
        assert!(sea[2] > 150 && sea[0] < 40, "sea is the water colour, got {sea:?}");
        // The province border between land provinces 1 and 3 darkens the row at y = 32.
        let on_line = at(&image, 20, 32);
        assert!(i32::from(on_line[0]) < i32::from(land[0]) / 2, "border is dark, got {on_line:?} against {land:?}");
        // The coast draws no line: the pixels beside it are only land or sea.
        let coast_land = at(&image, 56, 16);
        assert!(coast_land[0] > 60, "no border at the coast, got {coast_land:?}");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn a_missing_texture_is_reported_and_the_render_still_runs() {
        let dir = scratch("missing");
        let mut req = request(&dir);
        req.files.water = Some(dir.join("absent.dds").to_string_lossy().into_owned());
        let (_, report) = render(&req).expect("render");
        assert!(report.missing.iter().any(|line| line.starts_with("water:")));
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
