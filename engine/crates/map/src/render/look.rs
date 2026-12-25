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
    "camera perspective and tilt: the render looks straight down, the game tilts the camera, so its tilt fog is a fixed estimate",
    "weather, clouds, rain, snow cover, mud and seasons",
    "fog of war and its noise",
    "bloom, tone mapping, colour grading and the interface",
    "specular light, glossiness, shadows from the shadow map and the night light",
    "water waves, the reflected sky (an estimated colour) and the naval dominance effect",
    "tree models and the tree layer of trees.bmp",
    "city, building, port, rail and road models and city lights",
    "map names and labels of countries, states, provinces and seas",
    "unit, supply, victory point and other map icons",
    "the occupation stripes of the secondary colour map and map modes other than political",
    "impassable, terrain-class and front line borders",
    "run time values of the game: the sun direction, the exposure, the gradient border width and the camera height are estimated, the rest follows the game's shader math",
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
    /// `underwater_terrain_0.dds`: the sea floor.
    pub underwater: Option<String>,
    /// `snow_normal_rgb_diffuse_a.dds` and the snow noise (alpha of `citylights_rgb_snowmask_a_0.dds`).
    pub snow: Option<String>,
    pub snow_noise: Option<String>,
    /// `atlas0.dds`, `atlas1.dds`, `atlas2.dds`, from the largest.
    pub atlas: Vec<String>,
    /// `atlas_normal0.dds` to `atlas_normal2.dds`, from the largest.
    pub atlas_normal: Vec<String>,
    pub border_country: Option<String>,
    pub border_state: Option<String>,
    pub border_province: Option<String>,
    pub border_sea: Option<String>,
    pub border_sea_region: Option<String>,
}

/// Every number that shapes the look. The formulas are the game's own shader math, reimplemented
/// (pdxmap.shader, pdxwater.shader, standardfuncsgfx.fxh, constants.fxh and the graphics
/// defines). The defaults below are those shader constants, except the ones marked "estimated",
/// which the game sets at run time from the camera, the sun and the map mode.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Tune {
    /// Map pixels one atlas tile covers: the shader repeats each tile 128 times over the map height.
    pub tile_period: f32,
    /// `COLORMAP_OVERLAY_STRENGTH`.
    pub overlay: f32,
    /// Scale of the lit ground (the game's tone mapping, estimated).
    pub exposure: f32,
    /// Direction to the sun, x east, y up, z north (`LIGHT_DIRECTION`, estimated for the run time sun).
    pub sun: [f32; 3],
    pub flip_normal_z: bool,
    /// Share of the fog colour over the ground. The game fades with the camera tilt, which a
    /// straight-down render lacks, so this is estimated.
    pub fog: f32,
    /// Snow cover from 0 to 1 (the game's `SnowMudData`, which the weather sets at run time).
    pub snow: f32,
    /// `FOG_COLOR`.
    pub fog_color: [f32; 3],
    /// `WATER_HEIGHT` times ten: the heightmap value of the sea level.
    pub sea_level: f32,
    /// `WATER_COLOR_LIGHTNESS` is 0.5 in the game. 0.9 here, measured: the game blends in a colour
    /// space this render does not reproduce, and at 0.5 the shelf by the coast shows half as light
    /// against the open sea as in 1.20 captures.
    pub water_lightness: f32,
    /// The sea floor shows from this height (in tenths) and is fully visible at the other.
    pub depth_min: f32,
    pub depth_max: f32,
    /// Map pixels the whole atlas covers on the sea floor.
    pub floor_period: f32,
    /// The colour the water reflects, half of the sea colour (the sky cube map, estimated; set with
    /// `water_lightness` so the open Mediterranean matches a 1.20 capture at mid zoom, RGB 51,62,87).
    pub sea_reflect: [f32; 3],
    /// The water's darkness offset.
    pub sea_dark: f32,
    /// Map pixels the gradient border field spans (estimated).
    pub gb_width: f32,
    pub gb_strength: f32,
    pub gb_cutoff: f32,
    /// Camera height times map scale, to turn the zoom into the game's camera height. Measured: at
    /// 10 to 20 output pixels per map pixel 1.20 captures show every country filled, which the
    /// game's `GB_CAM_MIN` and `GB_CAM_MAX` give from a height of about 300 there.
    pub cam_height: f32,
    /// `BORDER_LIGHT_REMOVAL_FACTOR`.
    pub light_removal: f32,
    /// `BORDER_WIDTH`, in map pixels.
    pub border_width: f32,
    pub province_strength: f32,
    pub state_strength: f32,
    pub country_strength: f32,
    /// How strongly province lines show across the sea (the game hides most of them).
    pub sea_province_strength: f32,
    pub river_color: [f32; 3],
    pub river_strength: f32,
    /// River width in output pixels for the narrowest class, and added per width class.
    pub river_width: f32,
    pub river_width_tier: f32,
}

impl Default for Tune {
    fn default() -> Self {
        Tune {
            tile_period: 16.0,
            overlay: 0.75,
            exposure: 1.65,
            sun: [0.667, 0.667, -0.333],
            flip_normal_z: false,
            fog: 0.06,
            snow: 0.0,
            fog_color: [0.12, 0.28, 0.6],
            sea_level: 95.0,
            water_lightness: 0.9,
            depth_min: 5.3,
            depth_max: 13.0,
            floor_period: 32.0,
            sea_reflect: [0.24, 0.25, 0.29],
            sea_dark: 0.2,
            gb_width: 9.5,
            gb_strength: 0.85,
            gb_cutoff: 0.99,
            cam_height: 6000.0,
            light_removal: 0.8,
            border_width: 1.5,
            province_strength: 0.45,
            state_strength: 0.8,
            country_strength: 1.0,
            sea_province_strength: 0.25,
            river_color: [0.5, 0.62, 0.74],
            river_strength: 0.45,
            river_width: 2.2,
            river_width_tier: 0.6,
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

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-6);
    [v[0] / len, v[1] / len, v[2] / len]
}

/// `RotateVectorByVector` of the shader: the detail normal `v2` in the frame of the normal `v1`.
fn rotate_by(v1: [f32; 3], v2: [f32; 3]) -> [f32; 3] {
    let z = v1;
    let x = normalize3([z[1] * 1.0 - z[2] * 0.0, z[2] * 0.0 - z[0] * 1.0, 0.0]);
    let y = normalize3([x[1] * z[2] - x[2] * z[1], x[2] * z[0] - x[0] * z[2], x[0] * z[1] - x[1] * z[0]]);
    normalize3([x[0] * v2[0] + z[0] * v2[1] + y[0] * v2[2], x[1] * v2[0] + z[1] * v2[1] + y[1] * v2[2], x[2] * v2[0] + z[2] * v2[1] + y[2] * v2[2]])
}

/// `AmbientLight` with the `DayAmbientMap*` constants: the squared normal weighs the six faces.
fn ambient_rgb(n: [f32; 3]) -> [f32; 3] {
    let pick = |pos: [f32; 3], neg: [f32; 3], v: f32| if v < 0.0 { neg } else { pos };
    let x = pick([0.1, 0.1, 0.05], [0.15, 0.15, 0.15], n[0]);
    let y = pick([0.03, 0.03, 0.06], [0.0, 0.0, 0.0], n[1]);
    let z = pick([0.0502, 0.05023, 0.1023], [0.03, 0.033, 0.033], n[2]);
    let (sx, sy, sz) = (n[0] * n[0], n[1] * n[1], n[2] * n[2]);
    [sx * x[0] + sy * y[0] + sz * z[0], sx * x[1] + sy * y[1] + sz * z[1], sx * x[2] + sy * y[2] + sz * z[2]]
}

fn ambient_gray(n: [f32; 3]) -> f32 {
    let a = ambient_rgb(n);
    (a[0] + a[1] + a[2]) / 3.0
}

/// `GetOverlay` of the shader: an overlay blend in gamma space, mixed in by `percent`.
fn overlay_blend(color: [f32; 3], over: [f32; 3], percent: f32) -> [f32; 3] {
    let mut out = [0.0; 3];
    for k in 0..3 {
        let c = color[k].max(0.0).powf(0.45);
        let o = over[k].max(0.0).powf(0.45);
        let r = if o < 0.5 { 2.0 * o * c } else { 1.0 - 2.0 * (1.0 - o) * (1.0 - c) };
        out[k] = color[k] + (r.max(0.0).powf(2.2) - color[k]) * percent;
    }
    out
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

/// Bilinear sample of a whole texture that repeats, at texture fractions (u, v).
fn wrap_sample(img: &Image, u: f32, v: f32) -> [f32; 4] {
    let (w, h) = (img.width as f32, img.height as f32);
    let (x, y) = (u * w - 0.5, v * h - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let px = |i: f32, j: f32| -> [f32; 4] {
        let (xx, yy) = (i.rem_euclid(w) as u32, j.rem_euclid(h) as u32);
        let k = ((yy * img.width + xx) * 4) as usize;
        [f32::from(img.rgba[k]) / 255.0, f32::from(img.rgba[k + 1]) / 255.0, f32::from(img.rgba[k + 2]) / 255.0, f32::from(img.rgba[k + 3]) / 255.0]
    };
    let (a, b, c, d) = (px(x0, y0), px(x0 + 1.0, y0), px(x0, y0 + 1.0), px(x0 + 1.0, y0 + 1.0));
    let mut out = [0.0_f32; 4];
    for k in 0..4 {
        let top = a[k] + (b[k] - a[k]) * fx;
        let bottom = c[k] + (d[k] - c[k]) * fx;
        out[k] = top + (bottom - top) * fy;
    }
    out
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
    underwater: Option<Image>,
    snow_tex: Option<Image>,
    snow_noise: Option<Image>,
    atlas: Vec<Image>,
    atlas_normal: Vec<Image>,
    heights: Option<BmpImage>,
    country: Option<Profile>,
    state_line: Option<Profile>,
    province: Option<Profile>,
    sea: Option<Profile>,
    sea_region: Option<Profile>,
    inv: Vec<f32>,
    edge_dist: Vec<f32>,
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

    /// Bilinear sample of the ground atlas tile `texture` at tile fractions (u, v), wrapped
    /// inside the tile, at one mip level.
    fn tile_bilinear(img: &Image, texture: i32, u: f32, v: f32) -> [f32; 4] {
        let tile = (img.width / 4) as f32;
        let t = texture.clamp(0, 15) as u32;
        let (col, row) = (t % 4, t / 4);
        let (x, y) = (u * tile - 0.5, v * tile - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let wrap = |i: f32| (i.rem_euclid(tile)) as u32;
        let px = |i: f32, j: f32| -> [f32; 4] {
            let (xx, yy) = (col * tile as u32 + wrap(i), row * tile as u32 + wrap(j));
            let k = ((yy * img.width + xx) * 4) as usize;
            [f32::from(img.rgba[k]), f32::from(img.rgba[k + 1]), f32::from(img.rgba[k + 2]), f32::from(img.rgba[k + 3])]
        };
        let (a, b, c, d) = (px(x0, y0), px(x0 + 1.0, y0), px(x0, y0 + 1.0), px(x0 + 1.0, y0 + 1.0));
        let mut out = [0.0_f32; 4];
        for k in 0..4 {
            let top = a[k] + (b[k] - a[k]) * fx;
            let bottom = c[k] + (d[k] - c[k]) * fx;
            out[k] = (top + (bottom - top) * fy) / 255.0;
        }
        out
    }

    /// One atlas tile sampled trilinearly between mip levels.
    fn tile_sample(set: &[Image], texture: i32, u: f32, v: f32, lod: f32) -> [f32; 4] {
        let top = set.len() - 1;
        let l0 = (lod.floor().max(0.0) as usize).min(top);
        let l1 = (l0 + 1).min(top);
        let f = if l0 == l1 { 0.0 } else { (lod - lod.floor()).clamp(0.0, 1.0) };
        let a = Self::tile_bilinear(&set[l0], texture, u, v);
        if f <= 0.0 {
            return a;
        }
        let b = Self::tile_bilinear(&set[l1], texture, u, v);
        [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f, a[3] + (b[3] - a[3]) * f]
    }

    /// The ground diffuse and the detail normal (x, up, z) at a map position: the atlas texture
    /// of each of the four nearest terrain pixels, weighted bilinearly, tiled by `tile_period`.
    fn ground(&self, mx: f32, my: f32) -> ([f32; 3], [f32; 3], f32) {
        if self.atlas.is_empty() {
            return ([0.5, 0.55, 0.4], [0.0, 1.0, 0.0], 0.0);
        }
        let (x, y) = (mx - 0.5, my - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (ix, iy) = (x0 as i64, y0 as i64);
        let mut samples = [
            (self.terrain_index(ix, iy), (1.0 - fx) * (1.0 - fy), self.kind[self.grid_index(ix, iy)]),
            (self.terrain_index(ix + 1, iy), fx * (1.0 - fy), self.kind[self.grid_index(ix + 1, iy)]),
            (self.terrain_index(ix, iy + 1), (1.0 - fx) * fy, self.kind[self.grid_index(ix, iy + 1)]),
            (self.terrain_index(ix + 1, iy + 1), fx * fy, self.kind[self.grid_index(ix + 1, iy + 1)]),
        ];
        // Ground on the shore takes its texture from the land pixels only: the sea pixels'
        // terrain is a pale tile that would draw a stepped rim wherever the heightmap rises just
        // above the sea level next to the coast, which the game does not show.
        if samples.iter().any(|s| s.2 == 0) {
            for s in &mut samples {
                if s.2 != 0 {
                    s.1 = 0.0;
                }
            }
        }
        let samples = samples.map(|(index, weight, _)| (index, weight));
        let period = self.tune.tile_period.max(1.0);
        let texels_per_pixel = 512.0 / (period * self.scale);
        let lod = (texels_per_pixel.log2() - 0.5).clamp(0.0, 6.0);
        let (u, v) = ((mx / period).rem_euclid(1.0), (my / period).rem_euclid(1.0));
        let (mut diffuse, mut normal, mut spec) = ([0.0_f32; 3], [0.0_f32; 3], 0.0_f32);
        let mut total = 0.0;
        for (index, weight) in samples {
            if weight <= 0.0 {
                continue;
            }
            let texture = self.texture_for(index);
            let d = Self::tile_sample(&self.atlas, texture, u, v, lod);
            for k in 0..3 {
                diffuse[k] += d[k] * weight;
            }
            if !self.atlas_normal.is_empty() {
                let n = Self::tile_sample(&self.atlas_normal, texture, u, v, lod);
                // The shader reads the normal as (r, b, g) minus one half.
                normal[0] += (n[0] - 0.5) * weight;
                normal[1] += (n[2] - 0.5) * weight;
                normal[2] += (n[1] - 0.5) * weight;
                spec += n[3] * weight;
            } else {
                normal[1] += 0.5 * weight;
            }
            total += weight;
        }
        if total <= 0.0 {
            return ([0.5, 0.55, 0.4], [0.0, 1.0, 0.0], 0.0);
        }
        for k in 0..3 {
            diffuse[k] /= total;
            normal[k] /= total;
        }
        (diffuse, normalize3(normal), spec / total)
    }

    /// The world normal map at a map position as (x, up, z), read as the shader reads it.
    fn world_normal(&self, mx: f32, my: f32) -> [f32; 3] {
        let Some(n) = &self.normals else { return [0.0, 1.0, 0.0] };
        // The normal map is half the resolution of the province map.
        let (u, v) = (mx * n.width as f32 / self.map_width(), my * n.height as f32 / self.map_height());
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
            m[k] = (top + (bottom - top) * fy) / 255.0 - 0.5;
        }
        let z = if self.tune.flip_normal_z { -m[1] } else { m[1] };
        normalize3([m[0], m[2], z])
    }

    /// Sun and ambient light on a normal (x, up, z), the map's day light of `constants.fxh`.
    fn light(&self, n: [f32; 3]) -> f32 {
        let s = normalize3(self.tune.sun);
        let ndl = (n[0] * s[0] + n[1] * s[1] + n[2] * s[2]).max(0.0);
        ndl + ambient_gray(n)
    }

    /// Light colour of the day ambient cube of the map (`DayAmbientMap*`), per channel.
    fn light_rgb(&self, n: [f32; 3]) -> [f32; 3] {
        let l = self.light(n) - ambient_gray(n);
        let a = ambient_rgb(n);
        [l + a[0], l + a[1], l + a[2]]
    }

    /// The gradient border of the political map: the colour of the owner rises toward its
    /// border, with a dark thick edge, as `gradient_border_process_channel` computes it.
    /// `dist` is the distance to the border in map pixels. Returns the colour and the band alpha.
    fn gradient(&self, col: [f32; 3], owner: [f32; 3], dist: f32, outline_mult: f32, cutoff: f32) -> ([f32; 3], f32) {
        let t = &self.tune;
        let height = t.cam_height / self.scale;
        let cam_dist = 1.0 - ((height.clamp(100.0, 350.0) - 100.0) / 250.0).clamp(0.0, 0.8);
        let a = (1.0 - dist / t.gb_width.max(0.1)).clamp(0.0, 1.0);
        let levels = |v: f32, lo: f32, hi: f32| if hi <= lo { if v > lo { 1.0 } else { 0.0 } } else { ((v - lo) / (hi - lo)).clamp(0.0, 1.0) };
        let color_opacity = levels(a, 0.0, cutoff);
        let outline_raw = 1.0 - levels(a, cutoff, 1.0);
        let outline = outline_raw * color_opacity.floor() * outline_mult;
        let fill = 1.0 - ((1.0 - color_opacity) * ((cam_dist - 0.05) / 0.25)).clamp(0.0, 1.0);
        let fill = fill * outline_raw.floor();
        let (full, grad) = (5.25 / 255.0, 0.5 / 255.0);
        let thick = smoothstep(0.0, 1.0, levels(a, cutoff - full, cutoff - full + grad)) * outline_raw.floor();
        let band = fill.max(outline);
        let mix = band.max(thick) * t.gb_strength;
        let mut out = lerp3(col, owner, mix);
        out = lerp3(out, [out[0] * 0.5, out[1] * 0.5, out[2] * 0.5], thick);
        (out, band.max(thick))
    }

    /// The height of the sea floor or ground at a map position, 0 to 255.
    fn height_at(&self, mx: f32, my: f32) -> Option<f32> {
        let h = self.heights.as_ref()?;
        let (x, y) = (mx - 0.5, my - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let at = |ix: i64, iy: i64| -> f32 {
            let xx = ix.clamp(0, i64::from(h.width) - 1) as u32;
            let yy = iy.clamp(0, i64::from(h.height) - 1) as u32;
            f32::from(h.palette_index_at(xx, yy))
        };
        let (ix, iy) = (x0 as i64, y0 as i64);
        let top = at(ix, iy) + (at(ix + 1, iy) - at(ix, iy)) * fx;
        let bottom = at(ix, iy + 1) + (at(ix + 1, iy + 1) - at(ix, iy + 1)) * fx;
        Some(top + (bottom - top) * fy)
    }

    /// The height smoothed with the cubic B-spline over 4 by 4 pixels, for the shore line: the
    /// heightmap drops from land to sea within one pixel, and a bilinear contour of it shows each
    /// pixel as a step at close zoom, where the game's coast is smooth.
    fn height_smooth(&self, mx: f32, my: f32) -> Option<f32> {
        let h = self.heights.as_ref()?;
        let (x, y) = (mx - 0.5, my - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (wx, wy) = (spline(x - x0), spline(y - y0));
        let (ix, iy) = (x0 as i64, y0 as i64);
        let mut out = 0.0_f32;
        for j in 0..4 {
            for i in 0..4 {
                let xx = (ix + i as i64 - 1).clamp(0, i64::from(h.width) - 1) as u32;
                let yy = (iy + j as i64 - 1).clamp(0, i64::from(h.height) - 1) as u32;
                out += wx[i] * wy[j] * f32::from(h.palette_index_at(xx, yy));
            }
        }
        Some(out)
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
        // The sea is drawn over the ground where the heightmap is below the shore: fully water
        // under 91.3 and fully ground over 95.1 (`pdxwater.shader`).
        let height = self.height_at(mx, my);
        let water_alpha = match self.height_smooth(mx, my) {
            Some(h) => {
                let scale_h = h / (t.sea_level + 0.7);
                1.0 - ((scale_h - 0.954) * 25.0).clamp(0.0, 1.0)
            }
            None => smoothstep(0.35, 0.65, water),
        };
        // The owner of the ground: on the shore the sea (no owner) can win the vote, and the
        // ground there would show untinted in a stepped rim, so the land owner is taken.
        let o1 = match vo.top2() {
            (o, _, second, w) if o < 0 && second >= 0 && w > 0.0 => second,
            (o, _, _, _) => o,
        };
        let owner_color = |i: i32| -> Option<[f32; 3]> {
            self.owners.get(usize::try_from(i).ok()?).map(|c| [f32::from(c[0]) / 255.0, f32::from(c[1]) / 255.0, f32::from(c[2]) / 255.0])
        };
        let wn = self.world_normal(mx, my);

        // Land: the ground atlas under the colour map overlay, lit by the sun and the ambient
        // cube, the owner's gradient border over the albedo, and the light mostly removed
        // inside the band (`pdxmap.shader`).
        let mut land = [0.4, 0.45, 0.3];
        if water_alpha < 1.0 {
            let (mut diffuse, detail_normal, spec) = self.ground(mx, my);
            if let Some(c) = &self.colormap {
                let (u, v) = (mx * c.width as f32 / self.map_width(), my * c.height as f32 / self.map_height());
                let cm = smooth_sample(c, u, v);
                diffuse = overlay_blend(diffuse, [cm[0], cm[1], cm[2]], t.overlay);
            }
            // Snow (`ApplySnow`): the snow texture's alpha times the snow colour over the albedo,
            // where the ground is flat enough, with noise, and its normal over the ground's.
            let mut n = rotate_by(wn, detail_normal);
            let mut snow_alpha = 0.0;
            if t.snow > 0.0 {
                if let (Some(tex), Some(noise)) = (&self.snow_tex, &self.snow_noise) {
                    let is_snow = t.snow;
                    let normal_fade = ((n[1] - 0.7).clamp(0.0, 1.0) * 5.0).clamp(0.0, 1.0);
                    let st = wrap_sample(tex, mx * 0.05, my * 0.05);
                    let nz = wrap_sample(noise, mx * 0.06, my * 0.06)[3];
                    let cam = ((t.cam_height / self.scale).clamp(50.0, 300.0) - 50.0) / 250.0;
                    let opacity = 0.95 + cam * (0.2 - 0.95);
                    let h10 = height.unwrap_or(100.0) / 10.0;
                    let ridge = (h10 - 11.0).clamp(0.0, 1.0) * (((n[1] - 0.9) * 1000.0).clamp(0.0, 1.0) * is_snow);
                    let transp = (nz + ridge).clamp(0.0, 1.0);
                    let snow = (((transp - (1.0 - is_snow)).clamp(0.0, 1.0)) * 5.0).clamp(0.0, 1.0);
                    let frost = ((transp + 0.5).clamp(0.0, 1.0) - (1.0 - is_snow)).clamp(0.0, 1.0);
                    let fade = (h10 - 3.0).clamp(0.0, 1.0);
                    let alpha = ((snow + frost).clamp(0.0, 1.0) * fade * normal_fade * (is_snow * 2.25).clamp(0.0, 1.0) * opacity).clamp(0.0, 1.0);
                    let min_snow = smoothstep(0.0, 1.0, is_snow);
                    let snow_color = [0.46 * st[3], 0.48 * st[3], 0.69 * st[3]];
                    diffuse = lerp3(diffuse, snow_color, (1.0 - spec).clamp(0.0, 1.0) * (alpha + 0.4 * min_snow).clamp(0.0, 1.0));
                    let sn = normalize3([st[0] - 0.5, st[2] - 0.5, st[1] - 0.5]);
                    n = normalize3(lerp3(n, rotate_by(n, sn), alpha));
                    snow_alpha = alpha;
                }
            }
            let mut band = 0.0;
            if self.political && o1 >= 0 {
                if let Some(color) = owner_color(o1) {
                    let d_edge = self.grid_bilinear(&self.edge_dist, mx, my);
                    let (c, b) = self.gradient(diffuse, color, d_edge, 1.0, t.gb_cutoff);
                    diffuse = c;
                    band = b;
                }
            }
            let mut l = self.light_rgb(n);
            let snow_ambient = 0.07 * smoothstep(0.0, 0.1, snow_alpha);
            l = [l[0] + 0.2 * snow_ambient, l[1] + 0.7 * snow_ambient, l[2] + snow_ambient];
            let mut lit = [diffuse[0] * l[0] * t.exposure, diffuse[1] * l[1] * t.exposure, diffuse[2] * l[2] * t.exposure];
            lit = lerp3(lit, diffuse, t.light_removal * band);
            land = lit;
        }

        // Water: the sea floor (the whole atlas, tiled) lit and mixed with the water colour map
        // by depth, half reflection, darkened, lit (`pdxmap.shader` underwater pass and
        // `pdxwater.shader`).
        let mut sea = [0.1, 0.18, 0.3];
        if water_alpha > 0.0 {
            let tint = match &self.water {
                Some(w) => {
                    let (u, v) = (mx * w.width as f32 / self.map_width(), my * w.height as f32 / self.map_height());
                    let c = smooth_sample(w, u, v);
                    [c[0] * t.water_lightness, c[1] * t.water_lightness, c[2] * t.water_lightness]
                }
                None => [0.1, 0.18, 0.3],
            };
            let h_tenths = height.unwrap_or(0.0) / 10.0;
            let depth = ((h_tenths - t.depth_min) / (t.depth_max - t.depth_min)).clamp(0.0, 1.0);
            let mut under = tint;
            if depth > 0.0 {
                let period = t.floor_period.max(1.0);
                let (u, v) = ((mx / period).rem_euclid(1.0), (my / period).rem_euclid(1.0));
                let f = match (&self.underwater, self.atlas.last()) {
                    (Some(img), _) => wrap_sample(img, u, v),
                    (None, Some(img)) => wrap_sample(img, u, v),
                    _ => [0.3, 0.35, 0.4, 1.0],
                };
                let floor = [f[0], f[1], f[2]];
                let l = self.light_rgb(wn);
                let floor_lit = [floor[0] * l[0] * t.exposure, floor[1] * l[1] * t.exposure, floor[2] * l[2] * t.exposure];
                under = lerp3(tint, floor_lit, depth);
            }
            let mut refracted = lerp3(under, t.sea_reflect, 0.5);
            // Political mode draws no owner colour over the sea: in the game's captures the sea
            // stays water colour up to the coast at every zoom.
            refracted = lerp3(refracted, [0.0; 3], t.sea_dark);
            let l = self.light_rgb([0.0, 1.0, 0.0]);
            sea = [refracted[0] * l[0] * t.exposure, refracted[1] * l[1] * t.exposure, refracted[2] * l[2] * t.exposure];
        }

        let mut col = lerp3(land, sea, water_alpha);
        col = lerp3(col, t.fog_color, t.fog);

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
                let a = (p[3] * fade).clamp(0.0, 1.0);
                *col = lerp3(*col, [p[0], p[1], p[2]], a);
            }
        };
        // The border meshes are `BORDER_WIDTH` map pixels wide; the province and state lines fade out
        // with the camera height (`PROVINCE_BORDER_FADE_*`, `STATE_BORDER_FADE_*`).
        let width = t.border_width * self.scale;
        let cam = t.cam_height / self.scale;
        let province_fade = 1.0 - smoothstep(200.0, 300.0, cam);
        let state_fade = 1.0 - smoothstep(400.0, 500.0, cam);
        let (p1, wp1, p2, wp2) = vp.top2();
        if p2 != i32::MIN && p1 != p2 {
            let (k1, k2) = (kind_of(p1), kind_of(p2));
            if k1 == 0 && k2 == 0 {
                paint(line(&self.province, width, wp1 - wp2), (1.0 - water_alpha) * t.province_strength * province_fade, &mut col);
            } else if k1 != 0 && k2 != 0 {
                paint(line(&self.sea, width, wp1 - wp2), water_alpha * t.sea_province_strength, &mut col);
            }
        }
        let (r1, wr1, r2, wr2) = vr.top2();
        if r2 != i32::MIN && r1 != r2 && r1 >= 0 && r2 >= 0 {
            paint(line(&self.sea_region, width, wr1 - wr2), water_alpha, &mut col);
        }
        let (s1, ws1, s2, ws2) = vs.top2();
        if s2 != i32::MIN && s1 != s2 && s1 != -1 && s2 != -1 {
            paint(line(&self.state_line, width, ws1 - ws2), (1.0 - water_alpha) * t.state_strength * state_fade, &mut col);
        }
        let (c1, wc1, c2, wc2) = vo.top2();
        if c2 != i32::MIN && c1 != c2 && c1 != -1 && c2 != -1 {
            paint(line(&self.country, width, wc1 - wc2), (1.0 - water_alpha) * t.country_strength, &mut col);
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
    let ids_bytes = fs::read(&request.ids_file).map_err(|e| format!("cannot read {}: {e}", request.ids_file))?;
    let prov: Vec<i32> = ids_bytes.chunks_exact(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    if ids_bytes.len() != prov.len() * 4 {
        return Err(format!("the province ids hold {} bytes, not whole numbers", ids_bytes.len()));
    }
    render_ids(request, &prov)
}

/// [`render`] with the province ids already in memory; `ids_file` is not read.
pub fn render_ids(request: &LookRequest, prov: &[i32]) -> Result<(Vec<u8>, LookReport), String> {
    let r = request.region;
    if r.width == 0 || r.height == 0 || request.out_width == 0 || request.out_height == 0 {
        return Err("the look render needs a box and an output size above zero".to_string());
    }
    if u64::from(request.out_width) * u64::from(request.out_height) > 40_000_000 {
        return Err("the look render output is limited to 40 million pixels".to_string());
    }
    let margin = i64::from(request.margin);
    let (gw, gh) = (r.width as usize + 2 * margin as usize, r.height as usize + 2 * margin as usize);
    if prov.len() != gw * gh {
        return Err(format!("the province ids hold {} bytes, expected {}", prov.len() * 4, gw * gh * 4));
    }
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
    let underwater = optional("underwater", &request.files.underwater, &mut missing, load_dds);
    let snow_tex = optional("snow", &request.files.snow, &mut missing, load_dds);
    let snow_noise = optional("snow_noise", &request.files.snow_noise, &mut missing, load_dds);
    let mut atlas = Vec::new();
    for (i, path) in request.files.atlas.iter().enumerate() {
        if let Some(a) = optional(&format!("atlas{i}"), &Some(path.clone()), &mut missing, load_dds) {
            atlas.push(a);
        }
    }
    let mut atlas_normal = Vec::new();
    for (i, path) in request.files.atlas_normal.iter().enumerate() {
        if let Some(a) = optional(&format!("atlas_normal{i}"), &Some(path.clone()), &mut missing, load_dds) {
            atlas_normal.push(a);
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
    let (edge_dist, _) = chamfer(gw, gh, &edge_sources);

    let scale = request.out_width as f32 / r.width as f32;
    let ctx = Ctx {
        region: r,
        margin,
        gw,
        gh,
        prov: prov.to_vec(),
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
        underwater,
        snow_tex,
        snow_noise,
        atlas,
        atlas_normal,
        heights,
        country,
        state_line,
        province,
        sea,
        sea_region,
        inv: step_inverse(),
        edge_dist,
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
            tune: Tune { province_strength: 1.0, state_strength: 1.0, ..Tune::default() },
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
        let mut req = request(&dir);
        // A near camera, where the game draws province lines (they fade out from a height of 200).
        req.tune.cam_height = 400.0;
        let (png, report) = render(&req).expect("render");
        let image = decode(&png);
        assert_eq!((image.width, image.height), (128, 64));
        assert_eq!(report.scale, 4.0);
        assert!(report.not_drawn.iter().any(|line| line.contains("weather")));
        // Land far from every border: the orange tile (200, 100, 50) lit by the colormap grey.
        let land = at(&image, 20, 8);
        assert!(land[0] > land[1] && land[1] > land[2], "land is orange, got {land:?}");
        // Sea far from the coast: the water colour map, not land.
        let sea = at(&image, 120, 32);
        assert!(sea[2] > 70 && sea[2] > sea[0] * 3, "sea takes the water colour, got {sea:?}");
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
