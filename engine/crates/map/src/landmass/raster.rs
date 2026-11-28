//! In-place raster edits (packet T4, new). A bitmap keeps its headers, palette and every pixel
//! outside the island byte for byte; only the island's pixels change. A DDS colour map is decoded
//! and written back uncompressed (`encode_dds`, as `create_world` writes it).

use serde_json::json;

use super::mask::refuse;
use crate::model::MapError;
use crate::parse::bmp::BmpImage;
use crate::relief::dds::encode_dds;

/// A decoded bitmap that can be edited in place.
pub struct EditableBmp {
    pub image: BmpImage,
    pub path: String,
}

impl EditableBmp {
    pub fn decode(bytes: &[u8], path: &str, bits: u8, width: u32, height: u32) -> Result<EditableBmp, MapError> {
        let image = BmpImage::decode(bytes)?;
        if image.bits_per_pixel != bits || image.width != width || image.height != height {
            return Err(refuse(
                "MAP_LANDMASS_SOURCE_UNSAFE",
                format!(
                    "{path} is {}x{} at {} bits per pixel; add_landmass edits it only as {width}x{height} at {bits} bits",
                    image.width, image.height, image.bits_per_pixel
                ),
                json!({ "path": path, "width": image.width, "height": image.height, "bits": image.bits_per_pixel }),
            ));
        }
        Ok(EditableBmp { image, path: path.to_string() })
    }

    fn offset(&self, x: u32, y: u32) -> usize {
        let row = if self.image.top_down { y } else { self.image.height - 1 - y };
        self.image.pixel_offset + row as usize * self.image.row_stride + x as usize * (usize::from(self.image.bits_per_pixel) / 8)
    }

    pub fn index_at(&self, x: u32, y: u32) -> u8 {
        self.image.bytes[self.offset(x, y)]
    }

    pub fn set_index(&mut self, x: u32, y: u32, value: u8) {
        let at = self.offset(x, y);
        self.image.bytes[at] = value;
    }

    /// Bitmap pixels are stored blue, green, red.
    pub fn set_rgb(&mut self, x: u32, y: u32, rgb: [u8; 3]) {
        let at = self.offset(x, y);
        self.image.bytes[at] = rgb[2];
        self.image.bytes[at + 1] = rgb[1];
        self.image.bytes[at + 2] = rgb[0];
    }

    pub fn rgb_at(&self, x: u32, y: u32) -> [u8; 3] {
        let at = self.offset(x, y);
        [self.image.bytes[at + 2], self.image.bytes[at + 1], self.image.bytes[at]]
    }

    /// Whether the palette holds `index`: an 8-bit map may only use indices its palette defines.
    pub fn has_palette_index(&self, index: u8) -> bool {
        usize::from(index) < self.image.palette.len()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.image.bytes
    }
}

/// A DDS decoded to BGRA, top row first.
pub struct EditableDds {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl EditableDds {
    pub fn decode(bytes: &[u8], path: &str, width: u32, height: u32) -> Result<EditableDds, MapError> {
        let decoded = hoi4_texture::decode(bytes, "dds", u64::from(width) * u64::from(height))
            .map_err(|e| refuse("MAP_LANDMASS_SOURCE_UNSAFE", format!("{path} cannot be decoded: {e}"), json!({ "path": path })))?;
        let image = decoded.image;
        if image.width != width || image.height != height {
            return Err(refuse(
                "MAP_LANDMASS_SOURCE_UNSAFE",
                format!("{path} is {}x{}; the map needs it at {width}x{height}", image.width, image.height),
                json!({ "path": path, "width": image.width, "height": image.height }),
            ));
        }
        let mut bgra = image.rgba;
        for pixel in bgra.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        Ok(EditableDds { width, height, bgra })
    }

    pub fn encode(&self) -> Vec<u8> {
        encode_dds(self.width, self.height, &self.bgra)
    }
}
