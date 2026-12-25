//! Process-safety ceilings for decoded rasters and render artifacts.
//!
//! Adapted from `src/hoi4_agent_tools/core/render-budget.ts` (main b55a8aad): the same constants,
//! codes, messages and detail fields, because agents read them unchanged.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::error::GuiError;

pub const RENDER_MAX_DIMENSION: i64 = 16_384;
pub const RENDER_MAX_PIXELS: i64 = 50_331_648;
pub const RENDER_MAX_DECODED_PIXELS: i64 = 16_777_216;
pub const RENDER_MAX_ENCODED_IMAGE_BYTES: i64 = 33_554_432;
pub const RENDER_MAX_AGGREGATE_PIXELS: i64 = 67_108_864;
pub const RENDER_MAX_DISTINCT_RASTER_OPERATIONS: usize = 4_096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderDimensions {
    pub width: i64,
    pub height: i64,
    pub pixels: i64,
}

/// Callers may impose a stricter ceiling, never a higher one.
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderDimensionLimits {
    pub maximum_dimension: Option<i64>,
    pub maximum_pixels: Option<i64>,
}

fn details(entries: Vec<(&str, Value)>) -> Map<String, Value> {
    entries.into_iter().map(|(key, value)| (key.to_string(), value)).collect()
}

/// A deterministic violation without allocating: `Err` carries the code, message and details.
pub fn render_dimension_violation(
    width: i64,
    height: i64,
    label: &str,
    limits: RenderDimensionLimits,
) -> Option<GuiError> {
    let maximum_dimension = RENDER_MAX_DIMENSION.min(limits.maximum_dimension.unwrap_or(RENDER_MAX_DIMENSION));
    let maximum_pixels = RENDER_MAX_PIXELS.min(limits.maximum_pixels.unwrap_or(RENDER_MAX_PIXELS));
    if width <= 0 || height <= 0 {
        return Some(GuiError::with_details(
            "RENDER_DIMENSIONS_BLOCKED",
            format!("{label} dimensions must be positive safe integers"),
            details(vec![
                ("label", json!(label)),
                ("width", json!(width)),
                ("height", json!(height)),
                ("maximumDimension", json!(maximum_dimension)),
            ]),
        ));
    }
    if width > maximum_dimension || height > maximum_dimension {
        return Some(GuiError::with_details(
            "RENDER_DIMENSIONS_BLOCKED",
            format!("{label} dimensions {width}x{height} exceed the fixed dimension ceiling"),
            details(vec![
                ("label", json!(label)),
                ("width", json!(width)),
                ("height", json!(height)),
                ("maximumDimension", json!(maximum_dimension)),
            ]),
        ));
    }
    if maximum_pixels <= 0 || height > maximum_pixels / width {
        let pixels = width * height;
        return Some(GuiError::with_details(
            "RENDER_PIXELS_BLOCKED",
            format!("{label} area {width}x{height} exceeds the fixed per-artifact pixel ceiling"),
            details(vec![
                ("label", json!(label)),
                ("width", json!(width)),
                ("height", json!(height)),
                ("pixels", json!(pixels)),
                ("maximumPixels", json!(maximum_pixels)),
            ]),
        ));
    }
    None
}

/// Validate dimensions before any pixel allocation.
pub fn assert_render_dimensions(
    width: i64,
    height: i64,
    label: &str,
    limits: RenderDimensionLimits,
) -> Result<RenderDimensions, GuiError> {
    match render_dimension_violation(width, height, label, limits) {
        Some(error) => Err(error),
        None => Ok(RenderDimensions { width, height, pixels: width * height }),
    }
}

/// Accumulates RGBA-equivalent pixel planes for one logical request.
#[derive(Debug)]
pub struct RenderBudget {
    reserved_pixels: i64,
    raster_operations: HashSet<String>,
    maximum_distinct_raster_operations: usize,
}

impl Default for RenderBudget {
    fn default() -> Self {
        Self::new(None)
    }
}

impl RenderBudget {
    pub fn new(maximum_distinct_raster_operations: Option<usize>) -> Self {
        RenderBudget {
            reserved_pixels: 0,
            raster_operations: HashSet::new(),
            maximum_distinct_raster_operations: RENDER_MAX_DISTINCT_RASTER_OPERATIONS
                .min(maximum_distinct_raster_operations.unwrap_or(RENDER_MAX_DISTINCT_RASTER_OPERATIONS)),
        }
    }

    pub fn reserved_pixels(&self) -> i64 {
        self.reserved_pixels
    }

    pub fn distinct_raster_operations(&self) -> usize {
        self.raster_operations.len()
    }

    /// Admit one distinct decoder or rasterizer payload before invoking native image code.
    pub fn reserve_raster_operation(&mut self, key: &str, label: &str) -> Result<(), GuiError> {
        if self.raster_operations.contains(key) {
            return Ok(());
        }
        if self.raster_operations.len() >= self.maximum_distinct_raster_operations {
            return Err(GuiError::with_details(
                "RENDER_RASTER_OPERATION_BUDGET_BLOCKED",
                format!("{label} exceeds the fixed distinct raster-operation ceiling for one request"),
                details(vec![
                    ("label", json!(label)),
                    ("operations", json!(self.raster_operations.len() + 1)),
                    ("maximumDistinctRasterOperations", json!(self.maximum_distinct_raster_operations)),
                ]),
            ));
        }
        self.raster_operations.insert(key.to_string());
        Ok(())
    }

    pub fn reserve(
        &mut self,
        width: i64,
        height: i64,
        label: &str,
        limits: RenderDimensionLimits,
    ) -> Result<RenderDimensions, GuiError> {
        let dimensions = assert_render_dimensions(width, height, label, limits)?;
        if dimensions.pixels > RENDER_MAX_AGGREGATE_PIXELS - self.reserved_pixels {
            let next = self.reserved_pixels + dimensions.pixels;
            return Err(GuiError::with_details(
                "RENDER_AGGREGATE_BLOCKED",
                format!("{label} exceeds the fixed aggregate render budget for one request"),
                details(vec![
                    ("label", json!(label)),
                    ("width", json!(width)),
                    ("height", json!(height)),
                    ("pixels", json!(dimensions.pixels)),
                    ("reservedPixels", json!(self.reserved_pixels)),
                    ("requestedPixels", json!(next)),
                    ("maximumAggregatePixels", json!(RENDER_MAX_AGGREGATE_PIXELS)),
                ]),
            ));
        }
        self.reserved_pixels += dimensions.pixels;
        Ok(dimensions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_dimension_over_the_ceiling() {
        let error = assert_render_dimensions(20_000, 10, "x", RenderDimensionLimits::default()).unwrap_err();
        assert_eq!(error.code, "RENDER_DIMENSIONS_BLOCKED");
        assert!(error.message.contains("exceed the fixed dimension ceiling"));
    }

    #[test]
    fn refuses_an_area_over_the_pixel_ceiling() {
        let error = assert_render_dimensions(16_000, 16_000, "x", RenderDimensionLimits::default()).unwrap_err();
        assert_eq!(error.code, "RENDER_PIXELS_BLOCKED");
    }

    #[test]
    fn the_aggregate_budget_refuses_the_request_that_overflows_it() {
        let mut budget = RenderBudget::default();
        budget.reserve(8_000, 8_000, "a", RenderDimensionLimits::default()).unwrap();
        let error = budget.reserve(4_000, 4_000, "b", RenderDimensionLimits::default()).unwrap_err();
        assert_eq!(error.code, "RENDER_AGGREGATE_BLOCKED");
        assert_eq!(budget.reserved_pixels(), 64_000_000);
    }

    #[test]
    fn counts_each_distinct_raster_operation_once() {
        let mut budget = RenderBudget::new(Some(1));
        budget.reserve_raster_operation("a", "a").unwrap();
        budget.reserve_raster_operation("a", "a").unwrap();
        let error = budget.reserve_raster_operation("b", "b").unwrap_err();
        assert_eq!(error.code, "RENDER_RASTER_OPERATION_BUDGET_BLOCKED");
    }
}
