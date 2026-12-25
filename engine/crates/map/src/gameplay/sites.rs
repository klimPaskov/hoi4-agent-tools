//! Where the model's sites stand among the generated provinces, ported from
//! `src/hoi4_agent_tools/map/gameplay/sites.ts`.
//!
//! A site is a point in the frame; the generated coast moves a little from the polygon, so a site
//! on a shore may fall in the sea. The province is then the nearest land province found in rings
//! of growing radius, which is deterministic.

use super::facts::LAND;
use super::geo::{ResolvedSite, SiteKind};
use super::prepare::GameplayBase;

/// `LocatedSite`.
#[derive(Debug, Clone)]
pub struct LocatedSite<'a> {
    pub site: &'a ResolvedSite,
    /// Province index (0-based) the site belongs to, or `None` when it stands in water.
    pub province: Option<usize>,
    /// True when the site had to move to the nearest land (it was not on land).
    pub moved: bool,
}

/// `landProvinceNear`: the land province at a pixel, else the nearest one within `reach` pixels.
/// Returns `(province, moved)`.
pub fn land_province_near(base: &GameplayBase, x: f64, y: f64, reach: i64) -> Option<(usize, bool)> {
    let (width, height) = (base.input.width as i64, base.input.height as i64);
    let kind = &base.input.provinces.kind;
    let pixel = &base.view.pixel;
    let px = i64::max(0, i64::min(width - 1, x.floor() as i64));
    let py = i64::max(0, i64::min(height - 1, y.floor() as i64));
    let here = pixel[(py * width + px) as usize] as usize;
    if kind[here] == LAND {
        return Some((here, false));
    }
    for radius in 1..=reach {
        for dy in -radius..=radius {
            let yy = py + dy;
            if yy < 0 || yy >= height {
                continue;
            }
            // The square ring: whole rows at the top and bottom, two cells on the rows between.
            let step = if dy.abs() == radius { 1 } else { 2 * radius };
            let mut dx = -radius;
            while dx <= radius {
                let xx = (((px + dx) % width) + width) % width;
                let candidate = pixel[(yy * width + xx) as usize] as usize;
                if kind[candidate] == LAND {
                    return Some((candidate, true));
                }
                dx += step;
            }
        }
    }
    None
}

/// `locateSites`.
pub fn locate_sites(base: &GameplayBase) -> Vec<LocatedSite<'_>> {
    let (width, height) = (base.input.width as f64, base.input.height as f64);
    let reach = f64::max(10.0, (width * 0.012 + 0.5).floor()) as i64;
    base.input
        .geography
        .sites
        .iter()
        .map(|site| {
            if site.on_water {
                return LocatedSite { site, province: None, moved: false };
            }
            let found = land_province_near(base, site.at.x * width, site.at.y * height, reach);
            LocatedSite { site, province: found.map(|f| f.0), moved: found.is_some_and(|f| f.1) }
        })
        .collect()
}

/// `VICTORY_SITE_KINDS`: sites that become victory points.
pub fn is_victory_site_kind(kind: SiteKind) -> bool {
    matches!(kind, SiteKind::Capital | SiteKind::City | SiteKind::Fortress | SiteKind::Port)
}

/// `SITE_WEIGHT`: the weight each kind gives to development.
pub fn site_weight(kind: SiteKind) -> f64 {
    match kind {
        SiteKind::Capital => 1.0,
        SiteKind::City => 0.9,
        SiteKind::Port => 0.7,
        SiteKind::Fortress => 0.6,
        SiteKind::Mine => 0.5,
        SiteKind::Temple => 0.4,
        SiteKind::Ruin => 0.2,
        SiteKind::Landmark => 0.1,
    }
}

/// `SITE_VICTORY_POINTS`: victory points of a site by importance 1 to 5.
pub const SITE_VICTORY_POINTS: [i64; 5] = [3, 5, 8, 12, 20];
