//! SVG to PNG for the GUI renderer.
//!
//! Node rasterises the SVG with sharp (libvips and librsvg). The Rust server has no sharp, so
//! this module rasterises with `resvg`, a pure Rust SVG renderer, and writes the PNG the way
//! sharp was asked to: zlib level 9, no adaptive filtering, 8-bit RGBA. The two rasterisers
//! agree on geometry and colour but not on every anti-aliased edge pixel, so a PNG is compared
//! to Node's pixel by pixel in the parity script and never by bytes.

use resvg::{tiny_skia, usvg};

use crate::budget::{RENDER_MAX_PIXELS, RenderDimensionLimits, assert_render_dimensions};
use crate::error::GuiError;

/// Straight (not premultiplied) 8-bit RGBA, rows top to bottom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raster {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Raster {
    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn from_straight_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Raster {
        debug_assert_eq!(rgba.len(), width as usize * height as usize * 4);
        Raster { width, height, rgba }
    }

    /// Rasterise an SVG at its own width and height.
    pub fn from_svg(svg: &str) -> Result<Raster, GuiError> {
        let options = usvg::Options::default();
        let tree = usvg::Tree::from_data(svg.as_bytes(), &options)
            .map_err(|error| GuiError::new("RENDER_SVG_INVALID", format!("The GUI SVG could not be parsed: {error}")))?;
        let size = tree.size().to_int_size();
        assert_render_dimensions(
            i64::from(size.width()),
            i64::from(size.height()),
            "GUI SVG rasterization",
            RenderDimensionLimits::default(),
        )?;
        let mut pixmap = tiny_skia::Pixmap::new(size.width(), size.height())
            .ok_or_else(|| GuiError::new("RENDER_DIMENSIONS_BLOCKED", "The GUI SVG has no drawable area"))?;
        resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());
        let mut rgba = pixmap.take();
        // tiny-skia stores premultiplied pixels; the PNG wants straight ones.
        for pixel in rgba.chunks_exact_mut(4) {
            let alpha = u32::from(pixel[3]);
            if alpha != 0 && alpha != 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        Ok(Raster { width: size.width(), height: size.height(), rgba })
    }

    /// Decode an 8-bit PNG (any colour type) to straight RGBA.
    pub fn from_png(bytes: &[u8], label: &str) -> Result<Raster, GuiError> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder
            .read_info()
            .map_err(|error| GuiError::new("RENDER_PNG_INVALID", format!("{label} could not be read: {error}")))?;
        let (width, height) = (reader.info().width, reader.info().height);
        if i64::from(width) * i64::from(height) > RENDER_MAX_PIXELS {
            return Err(GuiError::new(
                "RENDER_PIXELS_BLOCKED",
                format!("{label} exceeds the fixed per-artifact pixel ceiling"),
            ));
        }
        let mut buffer = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
        let info = reader
            .next_frame(&mut buffer)
            .map_err(|error| GuiError::new("RENDER_PNG_INVALID", format!("{label} could not be decoded: {error}")))?;
        buffer.truncate(info.buffer_size());
        let rgba = match info.color_type {
            png::ColorType::Rgba => buffer,
            png::ColorType::Rgb => buffer.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::Grayscale => buffer.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::GrayscaleAlpha => buffer.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            png::ColorType::Indexed => {
                return Err(GuiError::new("RENDER_PNG_INVALID", format!("{label} is an unexpanded indexed PNG")));
            }
        };
        Ok(Raster { width, height, rgba })
    }

    /// The pixels on a larger transparent plane, the image at the top left (sharp `extend`).
    pub fn extended_straight_rgba(&self, width: u32, height: u32) -> Vec<u8> {
        let mut plane = vec![0u8; width as usize * height as usize * 4];
        for row in 0..self.height.min(height) as usize {
            let source = row * self.width as usize * 4;
            let target = row * width as usize * 4;
            let length = self.width.min(width) as usize * 4;
            plane[target..target + length].copy_from_slice(&self.rgba[source..source + length]);
        }
        plane
    }

    /// The rectangle at `left`, `top` (sharp `extract`), clamped to the picture.
    pub fn extract(&self, left: u32, top: u32, width: u32, height: u32) -> Raster {
        let width = width.min(self.width.saturating_sub(left));
        let height = height.min(self.height.saturating_sub(top));
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for row in top..top + height {
            let start = (row as usize * self.width as usize + left as usize) * 4;
            rgba.extend_from_slice(&self.rgba[start..start + width as usize * 4]);
        }
        Raster { width, height, rgba }
    }

    /// `overlay` drawn over this picture with source-over blending (sharp `composite`).
    pub fn composite_over(&self, overlay: &Raster) -> Raster {
        let mut out = self.rgba.clone();
        let width = self.width.min(overlay.width) as usize;
        let height = self.height.min(overlay.height) as usize;
        for row in 0..height {
            for column in 0..width {
                let base = (row * self.width as usize + column) * 4;
                let top = (row * overlay.width as usize + column) * 4;
                let source_alpha = f64::from(overlay.rgba[top + 3]) / 255.0;
                if source_alpha == 0.0 {
                    continue;
                }
                let destination_alpha = f64::from(out[base + 3]) / 255.0;
                let alpha = source_alpha + destination_alpha * (1.0 - source_alpha);
                for channel in 0..3 {
                    let blended = (f64::from(overlay.rgba[top + channel]) * source_alpha
                        + f64::from(out[base + channel]) * destination_alpha * (1.0 - source_alpha))
                        / alpha;
                    out[base + channel] = blended.round().clamp(0.0, 255.0) as u8;
                }
                out[base + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        Raster { width: self.width, height: self.height, rgba: out }
    }

    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

/// The PNG sharp was asked for: level 9, no filtering, no palette, 8-bit RGBA.
pub fn encode_png(raster: &Raster) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, raster.width, raster.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::High);
        encoder.set_filter(png::Filter::NoFilter);
        // Writing to a Vec cannot fail and the header matches the buffer.
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(&raster.rgba).expect("PNG data matches the header");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQUARE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="3" viewBox="0 0 4 3"><rect width="2" height="3" fill="#ff0000"/></svg>"##;

    #[test]
    fn rasterises_a_rectangle_and_round_trips_through_png() {
        let raster = Raster::from_svg(SQUARE).unwrap();
        assert_eq!((raster.width(), raster.height()), (4, 3));
        assert_eq!(&raster.rgba()[..4], &[255, 0, 0, 255]);
        assert_eq!(&raster.rgba()[8..12], &[0, 0, 0, 0]);
        let decoded = Raster::from_png(&encode_png(&raster), "test").unwrap();
        assert_eq!(decoded, raster);
    }

    #[test]
    fn extracts_and_extends() {
        let raster = Raster::from_svg(SQUARE).unwrap();
        let cut = raster.extract(1, 1, 2, 2);
        assert_eq!((cut.width(), cut.height()), (2, 2));
        assert_eq!(&cut.rgba()[..4], &[255, 0, 0, 255]);
        let plane = raster.extended_straight_rgba(5, 4);
        assert_eq!(plane.len(), 5 * 4 * 4);
        assert_eq!(&plane[16..20], &[0, 0, 0, 0]);
    }

    #[test]
    fn composites_a_half_transparent_overlay() {
        let base = Raster::from_straight_rgba(1, 1, vec![0, 0, 0, 255]);
        let overlay = Raster::from_straight_rgba(1, 1, vec![255, 255, 255, 128]);
        assert_eq!(base.composite_over(&overlay).rgba(), &[128, 128, 128, 255]);
    }
}
