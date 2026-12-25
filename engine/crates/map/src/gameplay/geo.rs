//! The geography and province inputs the gameplay layer reads.
//!
//! `ResolvedGeography` in [`crate::relief::geography`] holds the relief part of the resolved
//! model. The gameplay layer also reads the straits, sites, roads and places of
//! `geography/model.ts` (`ResolvedStrait`, `ResolvedSite`, `ResolvedRoad`, `ResolvedPlace`), which
//! are defined here until `world::geography` carries them. [`GameplayGeography`] pairs the two:
//! it derefs to the relief model, so `geography.lands` and `geography.get_land(..)` work as in
//! TypeScript. `world::geography` may replace the pair with one type that has these fields.
//!
//! [`WorldProvinces`] is `WorldProvinces` of `world-provinces.ts` (the province raster and its
//! graph). All its fields are public, so `world` can fill it directly or convert its own type.

use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::relief::geography::{GeoPoint, ResolvedGeography, ResolvedPolyline};

/// `ResolvedStraitEnd`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ResolvedStraitEnd {
    #[serde(rename_all = "camelCase")]
    Point {
        x: f64,
        y: f64,
        #[serde(default)]
        land_id: Option<String>,
    },
    Land {
        id: String,
    },
}

/// `ResolvedStrait.rule` and `AdjacencyRule.access`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StraitRule {
    Open,
    ArmyClosed,
    NavyClosed,
}

impl StraitRule {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::ArmyClosed => "army-closed",
            Self::NavyClosed => "navy-closed",
        }
    }
}

/// `ResolvedStrait`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedStrait {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub between: [ResolvedStraitEnd; 2],
    /// `declared` or `derived`.
    pub ends: String,
    /// The channel centre line through the water, when the input gave one.
    #[serde(default)]
    pub path: Option<Vec<GeoPoint>>,
    pub rule: StraitRule,
    pub width: f64,
}

/// `GeographySiteKind` of the geography schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SiteKind {
    Capital,
    City,
    Fortress,
    Port,
    Mine,
    Temple,
    Ruin,
    Landmark,
}

impl SiteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Capital => "capital",
            Self::City => "city",
            Self::Fortress => "fortress",
            Self::Port => "port",
            Self::Mine => "mine",
            Self::Temple => "temple",
            Self::Ruin => "ruin",
            Self::Landmark => "landmark",
        }
    }
}

/// `ResolvedSite`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSite {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub site_kind: SiteKind,
    pub at: GeoPoint,
    pub importance: f64,
    #[serde(default)]
    pub country: Option<String>,
    /// What a `mine` site yields (`GeographyResource`).
    #[serde(default)]
    pub resource: Option<String>,
    pub on_water: bool,
    #[serde(default)]
    pub land_id: Option<String>,
    #[serde(default)]
    pub region_id: Option<String>,
    #[serde(default)]
    pub lake_id: Option<String>,
}

/// `ResolvedRoad`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRoad {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub path: ResolvedPolyline,
    pub importance: f64,
}

/// `ResolvedPlace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPlace {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    /// `GeographyPlaceKind`.
    pub place_kind: String,
    pub at: GeoPoint,
    /// `ResolvedSurface['surface']`: `land`, `lake`, `sea` or `open-water`.
    pub surface: String,
}

/// The resolved model with the feature lists only the gameplay layer reads.
#[derive(Debug, Clone, PartialEq)]
pub struct GameplayGeography {
    pub base: ResolvedGeography,
    pub straits: Vec<ResolvedStrait>,
    pub sites: Vec<ResolvedSite>,
    pub roads: Vec<ResolvedRoad>,
    pub places: Vec<ResolvedPlace>,
}

impl GameplayGeography {
    pub fn new(base: ResolvedGeography) -> Self {
        Self { base, straits: Vec::new(), sites: Vec::new(), roads: Vec::new(), places: Vec::new() }
    }
}

impl Deref for GameplayGeography {
    type Target = ResolvedGeography;
    fn deref(&self) -> &ResolvedGeography {
        &self.base
    }
}

/// The province ids a province touches, ascending. TypeScript keeps a `Set` in insertion order;
/// every consumer in the gameplay layer that depends on order sorts first, so ascending is the
/// order used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NeighborSet(Vec<i32>);

impl NeighborSet {
    pub fn from_iter_sorted(items: impl IntoIterator<Item = i32>) -> Self {
        let mut v: Vec<i32> = items.into_iter().collect();
        v.sort_unstable();
        v.dedup();
        Self(v)
    }
    pub fn has(&self, id: usize) -> bool {
        i32::try_from(id).is_ok_and(|id| self.0.binary_search(&id).is_ok())
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Ascending province indices.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().map(|&v| v as usize)
    }
}

/// `WorldProvinces` of `world-provinces.ts`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorldProvinces {
    /// Province index (0-based) of every pixel.
    pub pixel: Arc<[i32]>,
    /// 0 sea, 1 land, 2 lake.
    pub kind: Vec<u8>,
    pub size: Vec<f64>,
    pub sum_x: Vec<f64>,
    pub sum_y: Vec<f64>,
    pub neighbors: Vec<NeighborSet>,
}
