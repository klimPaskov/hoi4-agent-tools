//! Ported from `src/hoi4_agent_tools/map/world.ts (encodeDds, encodeTga)`.

use crate::parse::bmp::Rgb;

/// `encodeDds`: uncompressed 32-bit DDS (A8R8G8B8, one mip level), as the map colour maps use.
/// The header fields are `writeUInt32LE` of the TS numbers; sizes above `u32::MAX` throw there.
pub fn encode_dds(width: u32, height: u32, bgra: &[u8]) -> Vec<u8> {
    let mut header = [0u8; 128];
    header[0..4].copy_from_slice(b"DDS ");
    let mut put = |at: usize, value: u32| header[at..at + 4].copy_from_slice(&value.to_le_bytes());
    put(4, 124);
    put(8, 0x100f);
    put(12, height);
    put(16, width);
    put(20, width.wrapping_mul(4));
    put(24, 1);
    put(28, 1);
    put(76, 32);
    put(80, 0x41);
    put(88, 32);
    put(92, 0x00ff_0000);
    put(96, 0x0000_ff00);
    put(100, 0x0000_00ff);
    put(104, 0xff00_0000);
    put(108, 0x1000);
    let mut out = Vec::with_capacity(128 + bgra.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(bgra);
    out
}

/// `encodeTga`: uncompressed 32-bit TGA with a bottom-left origin, as country flags use. `rgba`
/// takes top-left based coordinates; alpha is always 255.
pub fn encode_tga(width: u16, height: u16, rgba: impl Fn(u32, u32) -> Rgb) -> Vec<u8> {
    let mut header = [0u8; 18];
    header[2] = 2;
    header[12..14].copy_from_slice(&width.to_le_bytes());
    header[14..16].copy_from_slice(&height.to_le_bytes());
    header[16] = 32;
    header[17] = 8;
    let (width, height) = (u32::from(width), u32::from(height));
    let mut out = Vec::with_capacity(18 + (width * height * 4) as usize);
    out.extend_from_slice(&header);
    for row in 0..height {
        for x in 0..width {
            let color = rgba(x, height - 1 - row);
            out.extend_from_slice(&[color.b, color.g, color.r, 255]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dds_header_matches_the_typescript_layout() {
        let pixels = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let dds = encode_dds(2, 1, &pixels);
        assert_eq!(dds.len(), 136);
        assert_eq!(&dds[0..4], b"DDS ");
        let at = |i: usize| u32::from_le_bytes([dds[i], dds[i + 1], dds[i + 2], dds[i + 3]]);
        assert_eq!([at(4), at(8), at(12), at(16), at(20), at(24), at(28)], [124, 0x100f, 1, 2, 8, 1, 1]);
        assert_eq!([at(76), at(80), at(88), at(92), at(96), at(100), at(104), at(108)], [32, 0x41, 32, 0xff0000, 0xff00, 0xff, 0xff000000, 0x1000]);
        assert!(dds[32..76].iter().all(|&b| b == 0));
        assert!(dds[112..128].iter().all(|&b| b == 0));
        assert_eq!(&dds[128..], &pixels);
    }

    #[test]
    fn tga_rows_run_bottom_up() {
        let tga = encode_tga(1, 2, |_, y| if y == 0 { Rgb { r: 10, g: 20, b: 30 } } else { Rgb { r: 1, g: 2, b: 3 } });
        assert_eq!(&tga[..18], &[0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 2, 0, 32, 8]);
        // The first stored row is the bottom one (y = 1).
        assert_eq!(&tga[18..], &[3, 2, 1, 255, 30, 20, 10, 255]);
    }
}
