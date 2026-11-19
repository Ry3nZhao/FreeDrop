//! Conversions between Windows clipboard formats and the canonical types
//! (UTF-8 text with `\n` line ends, PNG images).

use std::io::Cursor;

use image::codecs::bmp::BmpDecoder;
use image::{DynamicImage, ImageFormat};

/// Size of a `BITMAPV5HEADER`.
const V5_HEADER_LEN: usize = 124;
/// Uncompressed pixels directly after the header. `BI_BITFIELDS` is avoided on
/// purpose: readers disagree on whether three extra mask words follow a V5
/// header in clipboard data.
const BI_RGB: u32 = 0;
/// `LCS_sRGB`.
const COLOR_SPACE_SRGB: u32 = 0x7352_4742;
/// `LCS_GM_IMAGES`.
const INTENT_IMAGES: u32 = 4;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

pub(crate) fn is_png(data: &[u8]) -> bool {
    data.starts_with(&PNG_SIGNATURE)
}

/// `CF_UNICODETEXT` (UTF-16, NUL terminated, CRLF) to canonical text.
pub(crate) fn text_from_utf16(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end]).replace("\r\n", "\n")
}

/// Canonical text to `CF_UNICODETEXT` content, including the terminator.
pub(crate) fn utf16_from_text(text: &[u8]) -> Vec<u16> {
    let text = String::from_utf8_lossy(text);
    let windows = text.replace("\r\n", "\n").replace('\n', "\r\n");
    // An embedded NUL would cut the text short for every reader.
    let mut units: Vec<u16> = windows.encode_utf16().filter(|unit| *unit != 0).collect();
    units.push(0);
    units
}

/// `CF_DIB` / `CF_DIBV5` memory (a BMP without file header) to PNG.
pub(crate) fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    let decoder = BmpDecoder::new_without_file_header(Cursor::new(dib)).ok()?;
    let image = DynamicImage::from_decoder(decoder).ok()?;
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// PNG to `CF_DIBV5` memory: a `BITMAPV5HEADER` followed by bottom-up 32 bit
/// BGRA pixels. Windows derives `CF_DIB` and `CF_BITMAP` from it on demand.
pub(crate) fn png_to_dibv5(png: &[u8]) -> Option<Vec<u8>> {
    let image = image::load_from_memory_with_format(png, ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (width, height) = image.dimensions();
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
        return None;
    }
    let mut dib = Vec::with_capacity(V5_HEADER_LEN + pixel_bytes);
    let mut field = |value: u32| dib.extend_from_slice(&value.to_le_bytes());
    field(V5_HEADER_LEN as u32); // bV5Size
    field(width); // bV5Width
    field(height); // bV5Height (positive: bottom-up)
    field(1 | (32 << 16)); // bV5Planes = 1, bV5BitCount = 32
    field(BI_RGB); // bV5Compression
    field(u32::try_from(pixel_bytes).ok()?); // bV5SizeImage
    field(2835); // bV5XPelsPerMeter (72 dpi)
    field(2835); // bV5YPelsPerMeter
    field(0); // bV5ClrUsed
    field(0); // bV5ClrImportant
    field(0x00FF_0000); // bV5RedMask
    field(0x0000_FF00); // bV5GreenMask
    field(0x0000_00FF); // bV5BlueMask
    field(0xFF00_0000); // bV5AlphaMask
    field(COLOR_SPACE_SRGB); // bV5CSType
    for _ in 0..9 {
        field(0); // bV5Endpoints (CIEXYZTRIPLE)
    }
    for _ in 0..3 {
        field(0); // bV5GammaRed/Green/Blue
    }
    field(INTENT_IMAGES); // bV5Intent
    field(0); // bV5ProfileData
    field(0); // bV5ProfileSize
    field(0); // bV5Reserved
    debug_assert_eq!(dib.len(), V5_HEADER_LEN);
    for row in image.rows().rev() {
        for pixel in row {
            let [r, g, b, a] = pixel.0;
            dib.extend_from_slice(&[b, g, r, a]);
        }
    }
    Some(dib)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([
                (x * 7 % 256) as u8,
                (y * 13 % 256) as u8,
                ((x + y) % 256) as u8,
                255,
            ])
        });
        let mut png = Vec::new();
        DynamicImage::ImageRgba8(image)
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        png
    }

    #[test]
    fn text_conversions() {
        let units = utf16_from_text("a\nb\r\nc ä 文 😀".as_bytes());
        assert_eq!(units.last(), Some(&0));
        let windows = String::from_utf16(&units[..units.len() - 1]).unwrap();
        assert_eq!(windows, "a\r\nb\r\nc ä 文 😀");
        assert_eq!(text_from_utf16(&units), "a\nb\nc ä 文 😀");
        // Data after the terminator is ignored, embedded NULs are dropped.
        assert_eq!(text_from_utf16(&[b'x' as u16, 0, b'y' as u16]), "x");
        assert_eq!(utf16_from_text(b"a\0b"), [b'a' as u16, b'b' as u16, 0]);
    }

    #[test]
    fn png_survives_the_dib_roundtrip() {
        let png = sample_png(37, 21);
        assert!(is_png(&png));
        let dib = png_to_dibv5(&png).unwrap();
        assert_eq!(dib.len(), V5_HEADER_LEN + 37 * 21 * 4);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 124);
        let back = dib_to_png(&dib).unwrap();
        let original = image::load_from_memory(&png).unwrap().to_rgba8();
        let restored = image::load_from_memory(&back).unwrap().to_rgba8();
        assert_eq!(original.dimensions(), restored.dimensions());
        assert_eq!(original.as_raw(), restored.as_raw());
    }

    #[test]
    fn plain_24_bit_dibs_are_understood() {
        // BITMAPINFOHEADER, 2x2, 24 bpp, bottom-up, rows padded to 4 bytes.
        let mut dib = Vec::new();
        for value in [40u32, 2, 2, 1 | (24 << 16), 0, 16, 0, 0, 0, 0] {
            dib.extend_from_slice(&value.to_le_bytes());
        }
        // bottom row: blue, green; top row: red, white (BGR order).
        dib.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0]);
        dib.extend_from_slice(&[0, 0, 255, 255, 255, 255, 0, 0]);
        let png = dib_to_png(&dib).unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(image.get_pixel(0, 0).0, [255, 0, 0]);
        assert_eq!(image.get_pixel(1, 0).0, [255, 255, 255]);
        assert_eq!(image.get_pixel(0, 1).0, [0, 0, 255]);
        assert_eq!(image.get_pixel(1, 1).0, [0, 255, 0]);
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(dib_to_png(&[1, 2, 3]).is_none());
        assert!(png_to_dibv5(b"not a png").is_none());
        assert!(!is_png(b"GIF89a"));
    }
}
