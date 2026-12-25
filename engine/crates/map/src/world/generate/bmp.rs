//! Ported from `src/hoi4_agent_tools/map/bmp.ts` (`createBmp`), the writer half of the codec.
//!
//! `generateWorld` writes every bitmap through it: 8-bit indexed with a 256-entry palette, and
//! 24-bit from RGB triples or packed RGB bytes. Layout, header fields and error codes are the
//! TypeScript ones. `parse::bmp::encode_bmp` is a test helper with a different header, so it is not
//! reused here.

use serde_json::json;

use crate::model::MapError;
use crate::parse::bmp::{Rgb, check_render_dimensions};

/// The pixels of a bitmap to write.
#[derive(Clone, Copy, Debug)]
pub enum BmpPixels<'a> {
    /// 8-bit: one palette index per pixel (`indexedPixels`).
    Indexed(&'a [u8]),
    /// 24-bit: one colour per pixel (`rgbPixels`).
    Rgb(&'a [Rgb]),
    /// 24-bit: red, green and blue bytes per pixel (`rgbBytes`).
    Packed(&'a [u8]),
}

/// `CreateBmpOptions`.
#[derive(Clone, Copy, Debug)]
pub struct CreateBmp<'a> {
    pub width: usize,
    pub height: usize,
    pub bits_per_pixel: u8,
    /// The palette of an 8-bit bitmap; empty for 24-bit.
    pub palette: &'a [Rgb],
    pub pixels: BmpPixels<'a>,
    /// `colorsUsed`: the colour count field; the palette length when absent.
    pub colors_used: Option<u32>,
}

impl<'a> CreateBmp<'a> {
    /// An 8-bit bitmap.
    pub fn indexed(width: usize, height: usize, palette: &'a [Rgb], pixels: &'a [u8]) -> Self {
        Self { width, height, bits_per_pixel: 8, palette, pixels: BmpPixels::Indexed(pixels), colors_used: None }
    }

    /// A 24-bit bitmap from colours.
    pub fn rgb(width: usize, height: usize, pixels: &'a [Rgb]) -> Self {
        Self { width, height, bits_per_pixel: 24, palette: &[], pixels: BmpPixels::Rgb(pixels), colors_used: None }
    }

    /// A 24-bit bitmap from packed bytes.
    pub fn packed(width: usize, height: usize, bytes: &'a [u8]) -> Self {
        Self { width, height, bits_per_pixel: 24, palette: &[], pixels: BmpPixels::Packed(bytes), colors_used: None }
    }
}

fn row_stride(width: usize, bits: usize) -> usize {
    (width * bits).div_ceil(32) * 4
}

/// `createBmp`: an uncompressed bottom-up DIB40 bitmap.
pub fn create_bmp(options: &CreateBmp) -> Result<Vec<u8>, MapError> {
    let CreateBmp { width, height, bits_per_pixel, palette, pixels, colors_used } = *options;
    if width == 0 || height == 0 {
        return Err(MapError::new("MAP_BMP_DIMENSIONS_INVALID", "BMP dimensions must be positive integers", json!({ "width": width, "height": height })));
    }
    check_render_dimensions(width as i64, height as i64, "map BMP", None)?;
    let dib_size = 40usize;
    if bits_per_pixel == 8 && (palette.is_empty() || palette.len() > 256) {
        return Err(MapError::plain("MAP_BMP_PALETTE_INVALID", "An 8-bit BMP requires 1 to 256 palette entries"));
    }
    if bits_per_pixel == 24 && !palette.is_empty() {
        return Err(MapError::plain("MAP_BMP_PALETTE_INVALID", "A 24-bit BMP cannot contain an indexed palette"));
    }
    let pixel_count = width * height;
    if bits_per_pixel == 24 {
        let supplied = match pixels {
            BmpPixels::Packed(bytes) => bytes.len() as f64 / 3.0,
            BmpPixels::Rgb(colours) => colours.len() as f64,
            BmpPixels::Indexed(_) => 0.0,
        };
        if supplied != pixel_count as f64 {
            return Err(MapError::plain("MAP_BMP_PIXEL_COUNT_INVALID", "RGB pixel count does not match BMP dimensions"));
        }
    }
    if bits_per_pixel == 8 {
        let supplied = match pixels {
            BmpPixels::Indexed(indexed) => indexed.len(),
            _ => 0,
        };
        if supplied != pixel_count {
            return Err(MapError::plain("MAP_BMP_PIXEL_COUNT_INVALID", "Indexed pixel count does not match BMP dimensions"));
        }
    }
    let stride = row_stride(width, usize::from(bits_per_pixel));
    let pixel_offset = 14 + dib_size + palette.len() * 4;
    let file_size = pixel_offset + stride * height;
    let mut bytes = vec![0u8; file_size];
    bytes[0..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    bytes[10..14].copy_from_slice(&(pixel_offset as u32).to_le_bytes());
    bytes[14..18].copy_from_slice(&(dib_size as u32).to_le_bytes());
    bytes[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    bytes[22..26].copy_from_slice(&(height as i32).to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&u16::from(bits_per_pixel).to_le_bytes());
    bytes[30..34].copy_from_slice(&0u32.to_le_bytes());
    bytes[34..38].copy_from_slice(&((stride * height) as u32).to_le_bytes());
    if bits_per_pixel == 8 {
        bytes[46..50].copy_from_slice(&colors_used.unwrap_or(palette.len() as u32).to_le_bytes());
    }
    for (index, color) in palette.iter().enumerate() {
        let offset = 14 + dib_size + index * 4;
        bytes[offset] = color.b;
        bytes[offset + 1] = color.g;
        bytes[offset + 2] = color.r;
    }
    for y in 0..height {
        let stored_row = height - 1 - y;
        let row_offset = pixel_offset + stored_row * stride;
        for x in 0..width {
            let logical = y * width + x;
            match pixels {
                BmpPixels::Indexed(indexed) => {
                    let index = indexed[logical];
                    if usize::from(index) >= palette.len() {
                        return Err(MapError::new(
                            "MAP_BMP_PALETTE_INDEX_INVALID",
                            "Pixel refers outside the supplied palette",
                            json!({ "x": x, "y": y, "index": index }),
                        ));
                    }
                    bytes[row_offset + x] = index;
                }
                BmpPixels::Packed(packed) => {
                    let offset = row_offset + x * 3;
                    bytes[offset] = packed[logical * 3 + 2];
                    bytes[offset + 1] = packed[logical * 3 + 1];
                    bytes[offset + 2] = packed[logical * 3];
                }
                BmpPixels::Rgb(colours) => {
                    let color = colours[logical];
                    let offset = row_offset + x * 3;
                    bytes[offset] = color.b;
                    bytes[offset + 1] = color.g;
                    bytes[offset + 2] = color.r;
                }
            }
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::bmp::BmpImage;

    #[test]
    fn writes_what_the_decoder_reads() {
        let palette = [Rgb { r: 1, g: 2, b: 3 }, Rgb { r: 4, g: 5, b: 6 }];
        let bytes = create_bmp(&CreateBmp::indexed(3, 2, &palette, &[0, 1, 0, 1, 0, 1])).unwrap();
        let image = BmpImage::decode(&bytes).unwrap();
        assert_eq!((image.width, image.height), (3, 2));
        assert_eq!(image.palette_index_at(1, 0), 1);
        assert_eq!(image.palette_index_at(2, 1), 1);
        let colours = [Rgb { r: 9, g: 8, b: 7 }; 4];
        let rgb = create_bmp(&CreateBmp::rgb(2, 2, &colours)).unwrap();
        let packed = create_bmp(&CreateBmp::packed(2, 2, &[9, 8, 7].repeat(4))).unwrap();
        assert_eq!(rgb, packed);
        assert_eq!(BmpImage::decode(&rgb).unwrap().rgb_at(1, 1).unwrap(), colours[0]);
    }

    #[test]
    fn refuses_what_the_typescript_writer_refuses() {
        let palette = [Rgb { r: 0, g: 0, b: 0 }];
        assert_eq!(create_bmp(&CreateBmp::indexed(2, 2, &[], &[0; 4])).unwrap_err().code, "MAP_BMP_PALETTE_INVALID");
        assert_eq!(create_bmp(&CreateBmp::indexed(2, 2, &palette, &[0; 3])).unwrap_err().code, "MAP_BMP_PIXEL_COUNT_INVALID");
        assert_eq!(create_bmp(&CreateBmp::indexed(2, 1, &palette, &[0, 1])).unwrap_err().code, "MAP_BMP_PALETTE_INDEX_INVALID");
        assert_eq!(create_bmp(&CreateBmp::packed(2, 2, &[0; 11])).unwrap_err().code, "MAP_BMP_PIXEL_COUNT_INVALID");
        assert_eq!(create_bmp(&CreateBmp::rgb(0, 2, &[])).unwrap_err().code, "MAP_BMP_DIMENSIONS_INVALID");
    }

    #[test]
    fn header_fields_follow_the_typescript_layout() {
        let palette = [Rgb { r: 1, g: 2, b: 3 }];
        let mut options = CreateBmp::indexed(1, 1, &palette, &[0]);
        options.colors_used = Some(0);
        let bytes = create_bmp(&options).unwrap();
        let at = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        assert_eq!((at(2), at(10), at(14), at(34), at(46)), (bytes.len() as u32, 58, 40, 4, 0));
        assert_eq!(&bytes[54..58], &[3, 2, 1, 0]);
    }
}
